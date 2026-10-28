//! HTTP adapter for the rmcp OAuth state machine.
//!
//! The SDK drives discovery, dynamic client registration and token exchange.
//! Sparrow supplies the transport so every OAuth request keeps the connection's
//! network policy (no redirects, no proxies), so the registration request can
//! carry the `client_uri`/`logo_uri` fields the SDK does not model, and so a
//! dynamically registered client secret reaches Sparrow's private credential
//! store instead of living only inside the SDK's in-memory client.
//!
//! The adapter never formats requests or responses: both can carry credentials.

use futures_util::StreamExt;
use oauth2::http::{Method, Request, Response, header::CONTENT_LENGTH};
use rmcp::transport::auth::{
    ClientRegistrationResponse, OAuthHttpClient, OAuthHttpClientError, OAuthHttpClientFuture,
    OAuthHttpRequest,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, MutexGuard};

/// Bound for an OAuth response body. Discovery documents and registration
/// responses are small, and a hostile server must not grow Sparrow's heap.
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Client credentials issued by dynamic client registration.
///
/// Deliberately not `Debug`: the client secret must never be formatted.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ClientRegistration {
    pub(super) client_id: String,
    #[serde(default)]
    pub(super) client_secret: Option<String>,
    #[serde(default)]
    pub(super) client_secret_expires_at: Option<u64>,
    #[serde(default)]
    pub(super) redirect_uris: Vec<String>,
    /// Bound by the caller to the issuer that issued these credentials.
    #[serde(default)]
    pub(super) issuer: Option<String>,
}

#[derive(Default)]
struct CaptureState {
    client_uri: Option<String>,
    logo_uri: Option<String>,
    endpoint: Option<String>,
    registration: Option<ClientRegistration>,
}

/// Per-flow capture of the registration response.
///
/// Cloned handles share one state. Locks are only taken in synchronous helpers,
/// so no guard is ever held across an await.
#[derive(Clone)]
pub(super) struct RegistrationCapture {
    state: Arc<Mutex<CaptureState>>,
}

impl RegistrationCapture {
    pub(super) fn new(client_uri: Option<String>, logo_uri: Option<String>) -> Self {
        Self {
            state: Arc::new(Mutex::new(CaptureState {
                client_uri,
                logo_uri,
                ..CaptureState::default()
            })),
        }
    }

    /// Record the discovered registration endpoint. Only a `POST` to exactly
    /// this URL is treated as a registration.
    pub(super) fn set_endpoint(&self, endpoint: Option<String>) {
        self.lock().endpoint = endpoint;
    }

    /// The credentials the SDK registered for this flow, if any.
    pub(super) fn get(&self) -> Option<ClientRegistration> {
        self.lock().registration.clone()
    }

    fn lock(&self) -> MutexGuard<'_, CaptureState> {
        // The state only holds owned values, so a poisoned lock is still sound.
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Capture an SDK `ClientRegistrationResponse`; malformed bodies capture nothing.
    fn capture_response(&self, body: &[u8]) {
        let Ok(response) = serde_json::from_slice::<ClientRegistrationResponse>(body) else {
            return;
        };
        // An empty secret means a public client, matching the SDK's own reading.
        let client_secret = response.client_secret.filter(|secret| !secret.is_empty());
        if let Some(secret) = client_secret.as_deref() {
            // The SDK keeps this secret in memory only. Register it before
            // anything can log the response, so it is always redacted.
            crate::logging::register_secret(secret);
        }
        let registration = ClientRegistration {
            client_id: response.client_id,
            client_secret,
            client_secret_expires_at: response
                .additional_fields
                .get("client_secret_expires_at")
                .and_then(serde_json::Value::as_u64),
            redirect_uris: response.redirect_uris,
            issuer: None,
        };
        self.lock().registration = Some(registration);
    }
}

/// Executes the SDK's OAuth requests through Sparrow's HTTP client.
pub(super) struct OAuthHttp {
    client: reqwest::Client,
    capture: RegistrationCapture,
}

impl OAuthHttp {
    pub(super) fn new(client: reqwest::Client, capture: RegistrationCapture) -> Self {
        Self { client, capture }
    }

    /// Adds the metadata document fields to the exact registration request.
    /// Returns whether the response belongs to a registration.
    fn prepare(&self, request: Request<Vec<u8>>) -> (Request<Vec<u8>>, bool) {
        let uri = request.uri().to_string();
        let state = self.capture.lock();
        let endpoint = state.endpoint.as_deref();
        if request.method() != Method::POST || endpoint != Some(uri.as_str()) {
            return (request, false);
        }
        let client_uri = state.client_uri.clone();
        let logo_uri = state.logo_uri.clone();
        drop(state);
        (add_client_metadata(request, client_uri, logo_uri), true)
    }
}

/// Adds `client_uri`/`logo_uri` to a JSON registration document.
///
/// Every other request reaches the network byte-identical: grant types, scopes
/// and state are never rewritten.
fn add_client_metadata(
    mut request: Request<Vec<u8>>,
    client_uri: Option<String>,
    logo_uri: Option<String>,
) -> Request<Vec<u8>> {
    if client_uri.is_none() && logo_uri.is_none() {
        return request;
    }
    let Ok(mut document) = serde_json::from_slice::<serde_json::Value>(request.body()) else {
        return request;
    };
    let Some(fields) = document.as_object_mut() else {
        return request;
    };
    if let Some(client_uri) = client_uri {
        fields.insert("client_uri".into(), serde_json::Value::String(client_uri));
    }
    if let Some(logo_uri) = logo_uri {
        fields.insert("logo_uri".into(), serde_json::Value::String(logo_uri));
    }
    let Ok(body) = serde_json::to_vec(&document) else {
        return request;
    };
    *request.body_mut() = body;
    // The previous length no longer describes the body; reqwest recomputes it.
    request.headers_mut().remove(CONTENT_LENGTH);
    request
}

#[derive(Debug)]
struct BodyTooLarge;

impl std::fmt::Display for BodyTooLarge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "OAuth response body exceeds {MAX_RESPONSE_BYTES} bytes"
        )
    }
}

impl std::error::Error for BodyTooLarge {}

fn failure(error: impl std::error::Error + Send + Sync + 'static) -> OAuthHttpClientError {
    Box::new(error)
}

impl OAuthHttpClient for OAuthHttp {
    fn execute(&self, request: OAuthHttpRequest) -> OAuthHttpClientFuture<'_> {
        Box::pin(async move {
            // The SDK may ask for redirect following, but Sparrow's client is
            // built with Policy::none: no OAuth request follows a redirect.
            // The client's own timeout policy is retained as well.
            let (request, is_registration) = self.prepare(request.request);
            let request = reqwest::Request::try_from(request).map_err(failure)?;
            let response = self.client.execute(request).await.map_err(failure)?;
            let status = response.status();
            let version = response.version();
            let headers = response.headers().clone();
            let mut body = Vec::new();
            let mut chunks = response.bytes_stream();
            while let Some(chunk) = chunks.next().await {
                let chunk = chunk.map_err(failure)?;
                if chunk.len() > MAX_RESPONSE_BYTES.saturating_sub(body.len()) {
                    return Err(failure(BodyTooLarge));
                }
                body.extend_from_slice(&chunk);
            }
            if is_registration && status.is_success() {
                self.capture.capture_response(&body);
            }
            // Return the raw response; the SDK decides what the status means.
            let mut builder = Response::builder().status(status).version(version);
            for (name, value) in headers.iter() {
                builder = builder.header(name, value);
            }
            builder.body(body).map_err(failure)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        body::{Body, to_bytes},
        extract::State,
        http::{StatusCode, header},
        response::IntoResponse,
    };
    use rmcp::transport::auth::{
        AuthError, AuthorizationManager, AuthorizationMetadata, OAuthClientConfig,
    };
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The one `client_secret_expires_at` the mock server ever returns.
    const EXPIRES_AT: u64 = 1_800_000_000;

    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    fn request(
        method: Method,
        uri: &str,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> Request<Vec<u8>> {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(content_type) = content_type {
            builder = builder.header(header::CONTENT_TYPE, content_type);
        }
        builder.body(body).unwrap()
    }

    #[derive(Clone, Copy)]
    enum Reply {
        Registered,
        Redirect,
        Oversized,
    }

    #[derive(Clone)]
    struct Mock {
        base: String,
        reply: Reply,
        requests: Arc<Mutex<Vec<Recorded>>>,
        elsewhere: Arc<AtomicUsize>,
    }

    struct Recorded {
        method: String,
        path: String,
        content_type: Option<String>,
        body: Vec<u8>,
    }

    impl Mock {
        async fn start(reply: Reply) -> Self {
            let address = (std::net::Ipv4Addr::LOCALHOST, 0);
            let listener = tokio::net::TcpListener::bind(address).await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let mock = Self {
                base: format!("http://127.0.0.1:{port}"),
                reply,
                requests: Arc::new(Mutex::new(Vec::new())),
                elsewhere: Arc::new(AtomicUsize::new(0)),
            };
            let app = Router::new().fallback(handle).with_state(mock.clone());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            mock
        }

        fn requests(&self) -> Vec<Recorded> {
            std::mem::take(&mut *self.requests.lock().unwrap())
        }
    }

    async fn handle(
        State(mock): State<Mock>,
        request: axum::extract::Request,
    ) -> axum::response::Response {
        let (parts, body) = request.into_parts();
        let body = to_bytes(body, MAX_RESPONSE_BYTES).await.unwrap_or_default();
        let path = parts.uri.path().to_owned();
        let content_type = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        mock.requests.lock().unwrap().push(Recorded {
            method: parts.method.to_string(),
            path: path.clone(),
            content_type,
            body: body.to_vec(),
        });
        if path != "/register" {
            mock.elsewhere.fetch_add(1, Ordering::SeqCst);
            return StatusCode::OK.into_response();
        }
        match mock.reply {
            Reply::Registered => Json(json!({
                "client_id": "dcr-client",
                "client_secret": "dcr-secret",
                "client_secret_expires_at": EXPIRES_AT,
                "redirect_uris": ["https://example.test/callback"],
            }))
            .into_response(),
            Reply::Redirect => {
                let mut response = StatusCode::TEMPORARY_REDIRECT.into_response();
                let location = header::HeaderValue::from_static("/elsewhere");
                response.headers_mut().insert(header::LOCATION, location);
                response
            }
            Reply::Oversized => {
                axum::response::Response::new(Body::from(vec![b'x'; MAX_RESPONSE_BYTES + 1]))
            }
        }
    }

    fn registration_capture(mock: &Mock) -> RegistrationCapture {
        let capture = RegistrationCapture::new(
            Some("https://sparrow.example/client.json".into()),
            Some("https://sparrow.example/logo.png".into()),
        );
        capture.set_endpoint(Some(format!("{}/register", mock.base)));
        capture
    }

    /// Register through the SDK so the adapter sees a real `OAuthHttpRequest`.
    async fn register(
        mock: &Mock,
        capture: RegistrationCapture,
    ) -> Result<OAuthClientConfig, AuthError> {
        let http = OAuthHttp::new(client(), capture);
        let pending =
            AuthorizationManager::new_with_oauth_http_client(mock.base.as_str(), Arc::new(http));
        let mut manager = pending.await.expect("OAuth manager");
        // `AuthorizationMetadata` is non-exhaustive; build it from its wire form.
        let metadata = json!({
            "authorization_endpoint": format!("{}/authorize", mock.base),
            "token_endpoint": format!("{}/token", mock.base),
            "registration_endpoint": format!("{}/register", mock.base),
        });
        let metadata: AuthorizationMetadata = serde_json::from_value(metadata).unwrap();
        manager.set_metadata(metadata);
        manager
            .register_client("Sparrow", "http://127.0.0.1:9/callback", &["mcp:tools"])
            .await
    }

    #[test]
    fn only_the_exact_registration_request_is_edited() {
        let capture = RegistrationCapture::new(
            Some("https://sparrow.example/client.json".into()),
            Some("https://sparrow.example/logo.png".into()),
        );
        let http = OAuthHttp::new(client(), capture.clone());
        let body = serde_json::to_vec(&json!({
            "client_name": "Sparrow",
            "grant_types": ["authorization_code", "refresh_token"],
            "scope": "mcp:tools",
        }))
        .unwrap();

        // Without a discovered endpoint nothing is treated as registration.
        let (forwarded, is_registration) = http.prepare(request(
            Method::POST,
            "https://sparrow.example/register",
            Some("application/json"),
            body.clone(),
        ));
        assert!(!is_registration);
        assert_eq!(forwarded.body().as_slice(), body.as_slice());

        capture.set_endpoint(Some("https://sparrow.example/register".into()));

        // Token and grant requests keep their exact bytes.
        let form = b"grant_type=authorization_code&code=authorization-code".to_vec();
        let (forwarded, is_registration) = http.prepare(request(
            Method::POST,
            "https://sparrow.example/token",
            Some("application/x-www-form-urlencoded"),
            form.clone(),
        ));
        assert!(!is_registration);
        assert_eq!(forwarded.body().as_slice(), form.as_slice());

        // A neighbouring path is not the registration endpoint.
        let (forwarded, is_registration) = http.prepare(request(
            Method::POST,
            "https://sparrow.example/register/other",
            Some("application/json"),
            body.clone(),
        ));
        assert!(!is_registration);
        assert_eq!(forwarded.body().as_slice(), body.as_slice());

        // Only POST registers a client.
        let (forwarded, is_registration) = http.prepare(request(
            Method::GET,
            "https://sparrow.example/register",
            None,
            Vec::new(),
        ));
        assert!(!is_registration);
        assert!(forwarded.body().is_empty());

        // The exact registration request gains the metadata document fields.
        let (edited, is_registration) = http.prepare(request(
            Method::POST,
            "https://sparrow.example/register",
            Some("application/json"),
            body.clone(),
        ));
        assert!(is_registration);
        let document: Value = serde_json::from_slice(edited.body()).unwrap();
        assert_eq!(
            document["client_uri"],
            "https://sparrow.example/client.json"
        );
        assert_eq!(document["logo_uri"], "https://sparrow.example/logo.png");
        assert_eq!(document["client_name"], "Sparrow");
        assert_eq!(document["scope"], "mcp:tools");
        assert_eq!(
            document["grant_types"],
            json!(["authorization_code", "refresh_token"])
        );
        assert_eq!(edited.method().as_str(), "POST");
        assert_eq!(edited.uri().to_string(), "https://sparrow.example/register");
        assert!(edited.headers().get(CONTENT_LENGTH).is_none());
        let content_type = edited.headers().get(header::CONTENT_TYPE).unwrap();
        assert_eq!(content_type.to_str().unwrap(), "application/json");

        // A body that is not JSON is forwarded untouched.
        let untouched = request(
            Method::POST,
            "https://sparrow.example/register",
            Some("application/json"),
            b"not json".to_vec(),
        );
        let (forwarded, is_registration) = http.prepare(untouched);
        assert!(is_registration);
        assert_eq!(forwarded.body().as_slice(), b"not json".as_slice());

        // Without metadata document fields the registration body is untouched.
        let capture = RegistrationCapture::new(None, None);
        capture.set_endpoint(Some("https://sparrow.example/register".into()));
        let http = OAuthHttp::new(client(), capture);
        let (forwarded, is_registration) = http.prepare(request(
            Method::POST,
            "https://sparrow.example/register",
            Some("application/json"),
            body.clone(),
        ));
        assert!(is_registration);
        assert_eq!(forwarded.body().as_slice(), body.as_slice());
    }

    #[test]
    fn only_complete_registration_responses_are_captured() {
        let capture = RegistrationCapture::new(None, None);
        assert!(capture.get().is_none());

        let response = serde_json::to_vec(&json!({
            "client_id": "dcr-client",
            "client_secret": "dcr-secret",
            "client_secret_expires_at": EXPIRES_AT,
            "redirect_uris": ["https://example.test/callback"],
        }))
        .unwrap();
        capture.capture_response(&response);
        let registration = capture.get().expect("captured registration");
        assert_eq!(registration.client_id, "dcr-client");
        assert_eq!(registration.client_secret.as_deref(), Some("dcr-secret"));
        assert_eq!(registration.client_secret_expires_at, Some(EXPIRES_AT));
        assert_eq!(
            registration.redirect_uris,
            ["https://example.test/callback"]
        );
        assert_eq!(registration.issuer, None);

        // The captured document round-trips through the private cache format.
        let document = serde_json::to_value(&registration).unwrap();
        let restored: ClientRegistration = serde_json::from_value(document).unwrap();
        assert_eq!(restored.client_id, "dcr-client");
        assert_eq!(restored.client_secret.as_deref(), Some("dcr-secret"));

        // Optional fields stay optional in stored documents.
        let minimal = json!({"client_id": "only"});
        let minimal = serde_json::from_value::<ClientRegistration>(minimal).unwrap();
        assert!(minimal.client_secret.is_none());
        assert!(minimal.client_secret_expires_at.is_none());
        assert!(minimal.redirect_uris.is_empty());
        assert!(minimal.issuer.is_none());

        // An empty secret means a public client.
        let capture = RegistrationCapture::new(None, None);
        let public = br#"{"client_id":"public","client_secret":"","redirect_uris":[]}"#;
        capture.capture_response(public);
        let registration = capture.get().expect("captured registration");
        assert!(registration.client_secret.is_none());

        // A non-numeric expiration is not a Unix timestamp.
        let capture = RegistrationCapture::new(None, None);
        let later = br#"{"client_id":"i","redirect_uris":[],"client_secret_expires_at":"x"}"#;
        capture.capture_response(later);
        let registration = capture.get().expect("captured registration");
        assert_eq!(registration.client_secret_expires_at, None);

        // Unparsable or incomplete documents capture nothing.
        for body in [
            br#"{"client_secret":"dcr-secret"}"#.as_slice(),
            br#"{"client_id":7,"redirect_uris":[]}"#.as_slice(),
            b"not json".as_slice(),
        ] {
            let capture = RegistrationCapture::new(None, None);
            capture.capture_response(body);
            assert!(capture.get().is_none());
        }
    }

    #[tokio::test]
    async fn registration_adds_client_metadata_and_captures_the_secret() {
        let mock = Mock::start(Reply::Registered).await;
        let capture = registration_capture(&mock);
        let config = register(&mock, capture.clone()).await;
        let Ok(config) = config else {
            panic!("registration failed");
        };
        assert_eq!(config.client_id, "dcr-client");
        assert_eq!(config.client_secret.as_deref(), Some("dcr-secret"));

        let requests = mock.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/register");
        assert_eq!(
            requests[0].content_type.as_deref(),
            Some("application/json")
        );
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        let fields = body.as_object().expect("registration document");
        // The SDK's own registration fields plus exactly the two Sparrow adds.
        assert_eq!(fields.len(), 9);
        assert_eq!(body["client_uri"], "https://sparrow.example/client.json");
        assert_eq!(body["logo_uri"], "https://sparrow.example/logo.png");
        assert_eq!(body["client_name"], "Sparrow");
        assert_eq!(body["response_types"], json!(["code"]));
        assert_eq!(body["token_endpoint_auth_method"], "none");
        assert_eq!(body["scope"], "mcp:tools");
        assert_eq!(body["application_type"], "native");
        assert_eq!(
            body["redirect_uris"],
            json!(["http://127.0.0.1:9/callback"])
        );
        assert_eq!(
            body["grant_types"],
            json!(["authorization_code", "refresh_token"])
        );

        let registration = capture.get().expect("captured registration");
        assert_eq!(registration.client_id, "dcr-client");
        assert_eq!(registration.client_secret.as_deref(), Some("dcr-secret"));
        assert_eq!(registration.client_secret_expires_at, Some(EXPIRES_AT));
        assert_eq!(
            registration.redirect_uris,
            ["https://example.test/callback"]
        );
        assert_eq!(registration.issuer, None);
    }

    #[tokio::test]
    async fn redirects_and_oversized_bodies_stop_without_capture() {
        let mock = Mock::start(Reply::Redirect).await;
        let capture = registration_capture(&mock);
        let config = register(&mock, capture.clone()).await;
        let Err(error) = config else {
            panic!("redirected registration unexpectedly succeeded");
        };
        assert!(matches!(error, AuthError::RegistrationFailed(_)));
        assert_eq!(mock.elsewhere.load(Ordering::SeqCst), 0);
        assert!(capture.get().is_none());
        assert_eq!(mock.requests().len(), 1);

        let mock = Mock::start(Reply::Oversized).await;
        let capture = registration_capture(&mock);
        let config = register(&mock, capture.clone()).await;
        let Err(error) = config else {
            panic!("oversized registration unexpectedly succeeded");
        };
        assert!(matches!(error, AuthError::RegistrationFailed(_)));
        assert!(capture.get().is_none());
        assert_eq!(mock.requests().len(), 1);
    }
}
