use super::*;
use axum::{
    Json, Router,
    extract::{Form, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use oauth2::TokenResponse;
use rmcp::transport::auth::{AuthError, OAuthTokenResponse, StoredCredentials};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::task::JoinHandle;

type Params = HashMap<String, String>;

const RESOURCE_PATH: &str = "/mcp";
const RESOURCE_METADATA_PATH: &str = "/.well-known/oauth-protected-resource";
const SERVER_METADATA_PATH: &str = "/.well-known/oauth-authorization-server";

/// Mock protected resource plus authorization server. Every listener binds
/// `127.0.0.1:0`, so tests never use environment variables or fixed ports.
struct Mock {
    base: String,
    registration_enabled: AtomicBool,
    auth_method: AtomicU8,
    rotate_refresh: AtomicBool,
    secret_expires_at: AtomicU64,
    token_authorizations: Mutex<Vec<String>>,
    expires_in: AtomicU64,
    registrations: Mutex<Vec<Value>>,
    token_requests: Mutex<Vec<Params>>,
    mcp_authorizations: Mutex<Vec<String>>,
}

impl Mock {
    fn new(base: String) -> Self {
        Self {
            base,
            registration_enabled: AtomicBool::new(true),
            auth_method: AtomicU8::new(0),
            rotate_refresh: AtomicBool::new(false),
            secret_expires_at: AtomicU64::new(0),
            token_authorizations: Mutex::new(Vec::new()),
            expires_in: AtomicU64::new(3600),
            registrations: Mutex::new(Vec::new()),
            token_requests: Mutex::new(Vec::new()),
            mcp_authorizations: Mutex::new(Vec::new()),
        }
    }

    /// The resource identifier the server publishes and expects back.
    fn resource(&self) -> String {
        format!("{}{RESOURCE_PATH}", self.base)
    }

    fn registrations(&self) -> Vec<Value> {
        self.registrations.lock().unwrap().clone()
    }

    fn token_requests(&self) -> Vec<Params> {
        self.token_requests.lock().unwrap().clone()
    }
}

fn routes(mock: Arc<Mock>) -> Router {
    Router::new()
        .route(RESOURCE_PATH, get(resource_challenge).post(mcp_request))
        .route(RESOURCE_METADATA_PATH, get(protected_resource_metadata))
        .route(SERVER_METADATA_PATH, get(authorization_server_metadata))
        .route("/register", post(register_client))
        .route("/token", post(token))
        .with_state(mock)
}

/// RFC 9728: the resource points at its protected resource metadata document.
async fn resource_challenge(State(mock): State<Arc<Mock>>) -> Response {
    let base = &mock.base;
    let document = format!("{base}{RESOURCE_METADATA_PATH}");
    let value = format!("Bearer resource_metadata=\"{document}\"");
    let header_value = HeaderValue::try_from(value).unwrap();
    let mut response = StatusCode::UNAUTHORIZED.into_response();
    let headers = response.headers_mut();
    headers.insert(header::WWW_AUTHENTICATE, header_value);
    response
}

async fn mcp_request(
    State(mock): State<Arc<Mock>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    mock.mcp_authorizations
        .lock()
        .unwrap()
        .push(authorization.clone());
    if authorization != "Bearer access-refreshed" {
        return resource_challenge(State(mock)).await;
    }
    let result = match request["method"].as_str() {
        Some("initialize") => {
            json!({"protocolVersion":request["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"oauth-test","version":"1"}})
        }
        Some("tools/list") => json!({"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}),
        Some("tools/call") => json!({"content":[{"type":"text","text":"authorized"}]}),
        _ => return StatusCode::NO_CONTENT.into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
}

async fn protected_resource_metadata(State(mock): State<Arc<Mock>>) -> Json<Value> {
    Json(json!({
        "resource": mock.resource(),
        "authorization_servers": [mock.base.as_str()],
        "scopes_supported": ["mcp:tools"],
        "bearer_methods_supported": ["header"],
    }))
}

async fn authorization_server_metadata(State(mock): State<Arc<Mock>>) -> Json<Value> {
    let base = mock.base.as_str();
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "registration_endpoint": format!("{base}/register"),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": [match mock.auth_method.load(Ordering::SeqCst) {
            1 => "client_secret_basic", 2 => "client_secret_post", _ => "none",
        }],
        "scopes_supported": ["mcp:tools"],
    }))
}

async fn register_client(State(mock): State<Arc<Mock>>, Json(body): Json<Value>) -> Response {
    mock.registrations.lock().unwrap().push(body.clone());
    if !mock.registration_enabled.load(Ordering::SeqCst) {
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }
    let redirect_uris = body.get("redirect_uris").cloned().unwrap_or_default();
    let mut registration = json!({
        "client_id": "dcr-client",
        "client_name": "Sparrow",
        "redirect_uris": redirect_uris,
    });
    if mock.auth_method.load(Ordering::SeqCst) != 0 {
        registration["client_secret"] = json!("dynamic-secret");
        registration["client_secret_expires_at"] =
            json!(mock.secret_expires_at.load(Ordering::SeqCst));
    }
    Json(registration).into_response()
}

async fn token(
    State(mock): State<Arc<Mock>>,
    headers: axum::http::HeaderMap,
    Form(form): Form<Params>,
) -> Response {
    mock.token_requests.lock().unwrap().push(form.clone());
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    mock.token_authorizations
        .lock()
        .unwrap()
        .push(authorization.clone());
    let valid_secret = match mock.auth_method.load(Ordering::SeqCst) {
        1 => {
            use base64::Engine;
            let decoded = authorization
                .strip_prefix("Basic ")
                .and_then(|value| base64::engine::general_purpose::STANDARD.decode(value).ok());
            decoded.as_deref().is_some_and(|bytes| {
                bytes == b"dcr-client:dynamic-secret"
                    || bytes == b"registered-client:dynamic-secret"
            })
        }
        2 => form
            .get("client_secret")
            .is_some_and(|value| value == "dynamic-secret"),
        _ => true,
    };
    if !valid_secret {
        return oauth_error("invalid_client");
    }
    let resource = mock.resource();
    let resource_matches = form.get("resource") == Some(&resource);
    let grant = form.get("grant_type").map(String::as_str);
    match grant {
        Some("authorization_code") => {
            let code = form.get("code").map(String::as_str) == Some("auth-code");
            let verifier = form.get("code_verifier").map(String::as_str);
            let pkce = verifier.is_some_and(|value| value.len() == 43);
            if !(code && pkce && resource_matches) {
                return oauth_error("invalid_grant");
            }
            let expires_in = mock.expires_in.load(Ordering::SeqCst);
            let response = json!({
                "access_token": "access-code",
                "token_type": "Bearer",
                "expires_in": expires_in,
                "refresh_token": "refresh-code",
                "scope": "mcp:tools",
            });
            Json(response).into_response()
        }
        Some("refresh_token") => {
            let refresh = form.get("refresh_token").map(String::as_str);
            if !matches!(refresh, Some("refresh-code" | "refresh-rotated")) || !resource_matches {
                return oauth_error("invalid_grant");
            }
            // RFC 6749 section 6: a refresh response may omit the refresh token.
            let mut response = json!({
                "access_token": "access-refreshed",
                "token_type": "Bearer",
                "expires_in": 3600,
                "scope": "mcp:tools",
            });
            if mock.rotate_refresh.load(Ordering::SeqCst) {
                response["refresh_token"] = json!("refresh-rotated");
            }
            Json(response).into_response()
        }
        _ => oauth_error("unsupported_grant_type"),
    }
}

fn oauth_error(error: &str) -> Response {
    let body = json!({ "error": error });
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

struct MockServer {
    base: String,
    mock: Arc<Mock>,
    handle: Option<JoinHandle<()>>,
}

impl MockServer {
    async fn start() -> Self {
        let address = (std::net::Ipv4Addr::LOCALHOST, 0);
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let mock = Arc::new(Mock::new(base.clone()));
        let app = routes(mock.clone());
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base,
            mock,
            handle: Some(handle),
        }
    }

    async fn stop(mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
            let _ = handle.await;
        }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        if let Some(handle) = &self.handle {
            handle.abort();
        }
    }
}

#[derive(Clone, Copy)]
enum Plan {
    /// Straight through: matching state and a valid code.
    Valid,
    /// One rejected wrong-state callback before the valid one.
    WrongStateThenValid,
    /// Matching state, but the resource owner denies the request.
    Denied,
    /// Matching state and code, but the response came from a different issuer.
    WrongIssuer,
    /// Record the authorization URL and never touch the loopback callback.
    Silent,
}

/// Browser substitute driven from `login`'s notify callback. Every user-agent
/// step is plain HTTP against the loopback callback, so no browser is opened.
#[derive(Clone)]
struct Browser {
    plan: Plan,
    tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
    urls: Arc<Mutex<Vec<String>>>,
}

impl Browser {
    fn new(plan: Plan) -> Self {
        Self {
            plan,
            tasks: Arc::new(Mutex::new(Vec::new())),
            urls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn notifier(&self) -> impl Fn(&str) + Send + 'static {
        let browser = self.clone();
        move |url| browser.start(url)
    }

    fn start(&self, url: &str) {
        self.urls.lock().unwrap().push(url.to_owned());
        if matches!(self.plan, Plan::Silent) {
            return;
        }
        let url = url.to_owned();
        let plan = self.plan;
        let task = tokio::spawn(drive(plan, url));
        self.tasks.lock().unwrap().push(task);
    }

    fn urls(&self) -> Vec<String> {
        self.urls.lock().unwrap().clone()
    }

    async fn finish(&self) {
        let tasks: Vec<_> = self.tasks.lock().unwrap().drain(..).collect();
        for task in tasks {
            let waited = tokio::time::timeout(Duration::from_secs(10), task);
            let joined = waited.await.expect("callback task timed out");
            joined.expect("callback task failed");
        }
    }
}

async fn drive(plan: Plan, url: String) {
    let params = authorization_params(&url);
    let state = param(&params, "state").to_owned();
    let redirect = param(&params, "redirect_uri").to_owned();
    let client = browser_client();
    if matches!(plan, Plan::WrongStateThenValid) {
        let forged = callback_url(&redirect, "wrong-state", Some("auth-code"));
        let response = client.get(forged).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        let rejection = response.text().await.unwrap();
        assert_eq!(rejection, "Invalid callback");
    }
    let mut callback = callback_url(&redirect, &state, callback_code(plan));
    if matches!(plan, Plan::WrongIssuer) {
        callback
            .query_pairs_mut()
            .append_pair("iss", "https://wrong-issuer.example");
    }
    let response = client.get(callback).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.text().await.unwrap();
    assert_eq!(body, expected_page(plan));
}

fn callback_code(plan: Plan) -> Option<&'static str> {
    match plan {
        Plan::Denied => None,
        _ => Some("auth-code"),
    }
}

fn expected_page(plan: Plan) -> &'static str {
    match plan {
        Plan::Denied | Plan::WrongIssuer => "Sparrow MCP login failed. Return to your terminal.",
        _ => "Sparrow MCP login complete. You may close this window.",
    }
}

fn browser_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn callback_url(redirect: &str, state: &str, code: Option<&str>) -> reqwest::Url {
    let mut url = reqwest::Url::parse(redirect).unwrap();
    {
        let mut query = url.query_pairs_mut();
        if let Some(code) = code {
            query.append_pair("code", code);
        } else {
            query.append_pair("error", "access_denied");
        }
        query.append_pair("state", state);
    }
    url
}

fn authorization_params(url: &str) -> Params {
    let parsed = reqwest::Url::parse(url).unwrap();
    let mut params = Params::new();
    for (key, value) in parsed.query_pairs() {
        params.insert(key.into_owned(), value.into_owned());
    }
    params
}

fn param<'a>(params: &'a Params, name: &str) -> &'a str {
    let value = params.get(name).map(String::as_str);
    value.unwrap_or_else(|| panic!("missing authorization parameter {name}"))
}

async fn run_login(home: &Path, definition: &Definition, browser: &Browser) -> Result<()> {
    let pending = login(home, "demo", definition, browser.notifier());
    let waited = tokio::time::timeout(Duration::from_secs(20), pending);
    let result = waited.await.expect("MCP login timed out");
    browser.finish().await;
    result
}

fn connection(url: Option<&str>, oauth: Option<OAuthConfig>) -> Definition {
    Definition {
        url: url.map(str::to_owned),
        oauth,
        ..Default::default()
    }
}

fn mock_definition(server: &MockServer, client_id: Option<&str>) -> Definition {
    let url = server.mock.resource();
    let oauth = OAuthConfig {
        client_id: client_id.map(str::to_owned),
        scopes: vec!["mcp:tools".into()],
        ..Default::default()
    };
    connection(Some(url.as_str()), Some(oauth))
}

fn default_oauth() -> Option<OAuthConfig> {
    Some(OAuthConfig::default())
}

fn scoped_oauth() -> Option<OAuthConfig> {
    Some(OAuthConfig {
        scopes: vec!["mcp:tools".into()],
        ..Default::default()
    })
}

fn client_oauth(id: &str) -> Option<OAuthConfig> {
    Some(OAuthConfig {
        client_id: Some(id.into()),
        ..Default::default()
    })
}

fn port_oauth(port: u16) -> Option<OAuthConfig> {
    Some(OAuthConfig {
        callback_port: port,
        ..Default::default()
    })
}

fn metadata_oauth(url: &str) -> Option<OAuthConfig> {
    Some(OAuthConfig {
        client_metadata_url: Some(url.into()),
        ..Default::default()
    })
}

/// Assert that the silent path refuses to run without stored credentials.
fn assert_login_required(result: Result<Option<AuthorizationManager>>) {
    match result {
        Ok(_) => panic!("missing credentials must require an explicit login"),
        Err(error) => {
            let message = error.to_string();
            assert!(message.contains("MCP OAuth login required"), "{message}");
        }
    }
}

fn store_path(home: &Path, server: &str, definition: &Definition) -> PathBuf {
    Store::new(home, server, definition).path
}

/// Credentials built through serde, the same document shape `Store` persists.
fn cached_credentials(access: &str) -> StoredCredentials {
    let fixture = json!({
        "access_token": access,
        "token_type": "Bearer",
        "expires_in": 3600,
        "refresh_token": "refresh-code",
        "scope": "mcp:tools",
    });
    let token: OAuthTokenResponse = serde_json::from_value(fixture).unwrap();
    let scopes = vec!["mcp:tools".into()];
    let stored = StoredCredentials::new("client-1".into(), Some(token), scopes, Some(1));
    stored.with_issuer(Some("http://127.0.0.1:9/".into()))
}

async fn cached_manager(home: &Path, definition: &Definition) -> AuthorizationManager {
    cached(home, "demo", definition)
        .await
        .unwrap()
        .expect("manager")
}

async fn access_token(manager: &AuthorizationManager) -> String {
    let pending = manager.get_access_token();
    let waited = tokio::time::timeout(Duration::from_secs(10), pending);
    let token = waited.await.expect("access token timed out");
    token.unwrap()
}

fn assert_redacted(error: AuthError, expected: &str) {
    let message = auth_error(error).to_string();
    assert!(message.contains(expected), "{message}");
    assert!(message.starts_with("MCP OAuth: "), "{message}");
    assert!(!message.contains("access-code"), "{message}");
}

#[test]
fn auth_errors_expose_a_class_but_never_provider_bodies() {
    let store = AuthError::CredentialStoreError("token=access-code".into());
    assert_redacted(store, "cannot access private credential cache");
    let exchange = AuthError::TokenExchangeFailed("access-code".into());
    assert_redacted(exchange, "token exchange failed");
    let refresh = AuthError::TokenRefreshRejected("access-code".into());
    assert_redacted(refresh, "run sparrow mcp login <server>");
    let registration = AuthError::RegistrationFailed("access-code".into());
    assert_redacted(registration, "client registration failed");
    assert_redacted(AuthError::PkceUnsupported, "PKCE S256");
}

#[test]
fn registration_diagnostics_show_status_and_safe_protocol_errors() {
    let endpoint = Some("https://user:password@example.com/register?api_key=private#fragment");
    let error = AuthError::RegistrationFailed(
        "Dynamic registration failed: Registration failed: HTTP 403 Forbidden: Forbidden".into(),
    );
    let message = registration_error(error, endpoint).to_string();
    assert!(
        message.contains("endpoint: POST https://example.com/register"),
        "{message}"
    );
    assert!(message.contains("HTTP status: 403 Forbidden"), "{message}");
    assert!(message.contains("server response: Forbidden"), "{message}");
    assert!(message.contains("client-access policy"), "{message}");
    for secret in ["password", "user:", "api_key", "private", "fragment"] {
        assert!(!message.contains(secret), "{message}");
    }
    let body = json!({"error":"invalid_redirect_uri", "error_description":"client_secret=never-print-this", "access_token":"never-print-this"});
    let error = AuthError::RegistrationFailed(format!("HTTP 400 Bad Request: {body}"));
    let message = registration_error(error, endpoint).to_string();
    assert!(
        message.contains("HTTP status: 400 Bad Request"),
        "{message}"
    );
    assert!(
        message.contains("OAuth error invalid_redirect_uri"),
        "{message}"
    );
    assert!(!message.contains("never-print-this"), "{message}");
    for body in [
        "Bearer never-print-this",
        "<html>never-print-this</html>",
        r#"{"error":"never-print-this"}"#,
    ] {
        let error =
            AuthError::RegistrationFailed(format!("HTTP 500 Internal Server Error: {body}"));
        let message = registration_error(error, endpoint).to_string();
        assert!(
            message.contains("HTTP status: 500 Internal Server Error"),
            "{message}"
        );
        assert!(message.contains("body omitted"), "{message}");
        assert!(!message.contains("never-print-this"), "{message}");
    }
    let message = registration_error(
        AuthError::RegistrationFailed("Dynamic client registration not supported".into()),
        None,
    )
    .to_string();
    assert!(message.contains("no registration_endpoint"), "{message}");
    assert!(
        message.contains("pre-registered oauth.clientId"),
        "{message}"
    );
    let message = registration_error(AuthError::PkceUnsupported, endpoint).to_string();
    assert!(message.contains("PKCE S256"), "{message}");
    assert!(!message.contains("client registration failed"), "{message}");
}

#[tokio::test]
async fn failed_registration_reports_endpoint_status_and_response_without_opening_browser() {
    let server = MockServer::start().await;
    server
        .mock
        .registration_enabled
        .store(false, Ordering::SeqCst);
    let home = tempfile::tempdir().unwrap();
    let definition = mock_definition(&server, None);
    let error = tokio::time::timeout(
        Duration::from_secs(10),
        login(home.path(), "demo", &definition, |_| {
            panic!("registration failed before browser authorization")
        }),
    )
    .await
    .unwrap()
    .unwrap_err()
    .to_string();
    assert!(
        error.contains(&format!("endpoint: POST {}/register", server.base)),
        "{error}"
    );
    assert!(error.contains("HTTP status: 403 Forbidden"), "{error}");
    assert!(error.contains("server response: Forbidden"), "{error}");
    assert!(!error.contains("configure oauth.clientId"), "{error}");
    assert!(server.mock.token_requests().is_empty());
    assert!(
        Store::new(home.path(), "demo", &definition)
            .load()
            .await
            .unwrap()
            .is_none()
    );

    let error = browser_client()
        .get(format!(
            "{}/missing?access_token=never-print-this",
            server.base
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap_err();
    let message = http_error(&error).to_string();
    assert!(message.contains("HTTP status: 404 Not Found"), "{message}");
    assert!(
        message.contains(&format!("endpoint: {}/missing", server.base)),
        "{message}"
    );
    assert!(!message.contains("never-print-this"), "{message}");
    server.stop().await;
}

#[test]
fn oauth_configuration_validation_rejects_conflicts_and_insecure_metadata() {
    let valid = connection(Some("https://example.com/mcp"), None);
    assert!(validate(&valid).is_ok());

    let mut oauth = valid.clone();
    oauth.oauth = Some(OAuthConfig::default());
    assert!(validate(&oauth).is_ok());

    let mut missing_url = oauth.clone();
    missing_url.url = None;
    let error = validate(&missing_url).unwrap_err().to_string();
    assert!(error.contains("HTTP transport"), "{error}");

    for url in [
        "http://example.com/mcp",
        "https://user:password@example.com/mcp",
        "https://example.com/mcp#fragment",
    ] {
        assert!(validate(&connection(Some(url), default_oauth())).is_err());
    }
    for url in [
        "http://127.0.0.1/mcp",
        "http://localhost/mcp",
        "http://[::1]/mcp",
    ] {
        assert!(validate(&connection(Some(url), default_oauth())).is_ok());
    }

    let mut authorized = oauth.clone();
    let bearer = "Bearer token".to_owned();
    authorized.headers.insert("Authorization".into(), bearer);
    let error = validate(&authorized).unwrap_err().to_string();
    assert!(error.contains("conflicts"), "{error}");

    let mut empty_client = oauth.clone();
    empty_client.oauth = client_oauth(" ");
    let error = validate(&empty_client).unwrap_err().to_string();
    assert!(error.contains("clientId"), "{error}");

    let mut insecure = oauth.clone();
    insecure.oauth = metadata_oauth("http://example.com/client.json");
    let error = validate(&insecure).unwrap_err().to_string();
    assert!(error.contains("HTTPS"), "{error}");

    let mut root = oauth.clone();
    root.oauth = metadata_oauth("https://example.com/");
    let error = validate(&root).unwrap_err().to_string();
    assert!(error.contains("metadata document URL"), "{error}");

    let mut document = oauth;
    document.oauth = metadata_oauth("https://example.com/client.json");
    assert!(validate(&document).is_ok());
}

#[test]
fn cache_identity_is_bound_to_resource_headers_and_oauth_configuration() {
    let home = tempfile::tempdir().unwrap();
    let base = connection(Some("http://127.0.0.1:1/mcp"), None);
    let identity = store_path(home.path(), "demo", &base);
    let directory = home.path().join(".config/sparrow/mcp-auth");
    assert_eq!(identity.parent(), Some(directory.as_path()));
    assert_eq!(identity.extension().unwrap(), "json");
    let name = identity.file_stem().unwrap().to_string_lossy();
    assert_eq!(name.len(), 64);
    assert!(name.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(store_path(home.path(), "demo", &base), identity);

    let mut url = base.clone();
    url.url = Some("http://127.0.0.1:2/mcp".into());
    let mut headers = base.clone();
    headers.headers.insert("X-Server".into(), "other".into());
    let mut oauth = base.clone();
    oauth.oauth = default_oauth();
    let mut scopes = base.clone();
    scopes.oauth = scoped_oauth();
    let mut client = base.clone();
    client.oauth = client_oauth("client-1");
    let mut port = base.clone();
    port.oauth = port_oauth(4321);
    let mut metadata = base.clone();
    metadata.oauth = metadata_oauth("https://example.com/c.json");

    let other = store_path(home.path(), "demo", &url);
    assert_ne!(other, identity, "endpoint must isolate credentials");
    let other = store_path(home.path(), "demo", &headers);
    assert_ne!(other, identity, "headers must isolate credentials");
    let other = store_path(home.path(), "demo", &oauth);
    assert_ne!(other, identity, "OAuth must isolate credentials");
    let other = store_path(home.path(), "demo", &scopes);
    assert_ne!(other, identity, "scopes must isolate credentials");
    let other = store_path(home.path(), "demo", &client);
    assert_ne!(other, identity, "client must isolate credentials");
    let other = store_path(home.path(), "demo", &port);
    assert_ne!(other, identity, "port must isolate credentials");
    let other = store_path(home.path(), "demo", &metadata);
    assert_ne!(other, identity, "metadata must isolate credentials");
    let other = store_path(home.path(), "other", &base);
    assert_ne!(other, identity, "server must isolate credentials");

    // Settings that cannot change credential identity reuse the same cache.
    let mut described = base;
    described.description = Some("not part of credential identity".into());
    let same = store_path(home.path(), "demo", &described);
    assert_eq!(same, identity);
}

#[tokio::test]
async fn store_round_trips_private_credentials_and_missing_cache_stays_silent() {
    let home = tempfile::tempdir().unwrap();
    let definition = connection(Some("http://127.0.0.1:1/mcp"), None);
    let store = Store::new(home.path(), "demo", &definition);
    let _guard = store.lock().await.unwrap();

    store.save(cached_credentials("access-code")).await.unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = std::fs::metadata(&store.path).unwrap();
        assert_eq!(file.permissions().mode() & 0o777, 0o600);
        let parent = store.path.parent().unwrap();
        let directory = std::fs::metadata(parent).unwrap();
        assert_eq!(directory.permissions().mode() & 0o077, 0);
    }

    let stored = store.load().await.unwrap().unwrap();
    assert_eq!(stored.client_id, "client-1");
    assert_eq!(stored.granted_scopes.len(), 1);
    assert_eq!(stored.granted_scopes[0], "mcp:tools");
    let token = stored.token_response.as_ref().unwrap();
    assert_eq!(token.access_token().secret(), "access-code");
    assert_eq!(token.refresh_token().unwrap().secret(), "refresh-code");

    store.clear().await.unwrap();
    assert!(store.load().await.unwrap().is_none());
    // Clearing is idempotent.
    store.clear().await.unwrap();

    // Without credentials the silent path must not touch the network: the
    // configured URL is unreachable, so any discovery attempt would fail.
    let plain = connection(Some("http://127.0.0.1:1/mcp"), None);
    let silent = cached(home.path(), "plain", &plain).await;
    assert!(silent.unwrap().is_none());
    let oauth = connection(Some("http://127.0.0.1:1/mcp"), default_oauth());
    let result = cached(home.path(), "oauth", &oauth).await;
    assert_login_required(result);
}

#[cfg(unix)]
#[tokio::test]
async fn load_rejects_credential_cache_files_that_are_not_private() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let definition = connection(Some("http://127.0.0.1:1/mcp"), None);
    let store = Store::new(home.path(), "demo", &definition);
    let _guard = store.lock().await.unwrap();
    store.save(cached_credentials("access-code")).await.unwrap();

    let public = std::fs::Permissions::from_mode(0o644);
    std::fs::set_permissions(&store.path, public).unwrap();
    let error = store.load().await.unwrap_err();
    assert!(matches!(error, AuthError::CredentialStoreError(_)));
    assert!(!error.to_string().contains("access-code"));

    // A symlink is rejected even when it points at a valid cache document.
    std::fs::remove_file(&store.path).unwrap();
    let target = home.path().join("outside.json");
    let document = cached_credentials("outside");
    let bytes = serde_json::to_vec(&document).unwrap();
    std::fs::write(&target, bytes).unwrap();
    std::os::unix::fs::symlink(&target, &store.path).unwrap();
    let error = store.load().await.unwrap_err();
    assert!(matches!(error, AuthError::CredentialStoreError(_)));
}

#[tokio::test]
async fn login_uses_pkce_resource_registration_then_refreshes_cached_credentials() {
    let server = MockServer::start().await;
    server.mock.expires_in.store(1, Ordering::SeqCst);
    let home = tempfile::tempdir().unwrap();
    let definition = mock_definition(&server, None);

    let browser = Browser::new(Plan::WrongStateThenValid);
    let result = run_login(home.path(), &definition, &browser).await;
    result.unwrap();

    let urls = browser.urls();
    assert_eq!(urls.len(), 1);
    let params = authorization_params(&urls[0]);
    let resource = server.mock.resource();
    assert_eq!(param(&params, "response_type"), "code");
    assert_eq!(param(&params, "client_id"), "dcr-client");
    assert_eq!(param(&params, "code_challenge_method"), "S256");
    assert_eq!(param(&params, "scope"), "mcp:tools");
    assert_eq!(param(&params, "resource"), resource.as_str());
    let redirect = param(&params, "redirect_uri");
    assert!(redirect.starts_with("http://127.0.0.1:"));
    assert!(redirect.ends_with("/callback"));
    let challenge = param(&params, "code_challenge");
    assert_eq!(challenge.len(), 43);
    assert!(!param(&params, "state").is_empty());

    let registrations = server.mock.registrations();
    assert_eq!(registrations.len(), 1);
    assert_eq!(registrations[0]["client_name"], "Sparrow");
    assert_eq!(registrations[0]["token_endpoint_auth_method"], "none");
    assert_eq!(registrations[0]["application_type"], "native");
    assert_eq!(registrations[0]["scope"], "mcp:tools");
    assert_eq!(registrations[0]["redirect_uris"], json!([redirect]));

    let requests = server.mock.token_requests();
    assert_eq!(requests.len(), 1);
    let grant = &requests[0];
    assert_eq!(param(grant, "grant_type"), "authorization_code");
    assert_eq!(param(grant, "code"), "auth-code");
    assert_eq!(param(grant, "client_id"), "dcr-client");
    assert_eq!(param(grant, "redirect_uri"), redirect);
    assert_eq!(param(grant, "resource"), resource.as_str());
    let verifier = param(grant, "code_verifier");
    assert_eq!(verifier.len(), 43);
    assert_ne!(verifier, challenge);
    use base64::Engine;
    assert_eq!(
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes())),
        challenge
    );

    let store = Store::new(home.path(), "demo", &definition);
    let mut stored = store.load().await.unwrap().unwrap();
    // Force the cached token past its expiry without shortening the login
    // response's authorization scope.
    stored.token_received_at = Some(0);
    store.save(stored).await.unwrap();
    let stored = store.load().await.unwrap().unwrap();
    assert_eq!(stored.client_id, "dcr-client");
    assert_eq!(stored.issuer.as_deref(), Some(server.base.as_str()));
    let token = stored.token_response.as_ref().unwrap();
    assert_eq!(token.access_token().secret(), "access-code");
    assert_eq!(token.refresh_token().unwrap().secret(), "refresh-code");

    // Silent reconnect: no prompt, no registration, just the cached manager.
    let manager = cached_manager(home.path(), &definition).await;
    let access = access_token(&manager).await;
    assert_eq!(access, "access-refreshed");
    assert_eq!(server.mock.registrations().len(), 1);

    let requests = server.mock.token_requests();
    assert_eq!(requests.len(), 2);
    let refresh = &requests[1];
    assert_eq!(param(refresh, "grant_type"), "refresh_token");
    assert_eq!(param(refresh, "refresh_token"), "refresh-code");
    assert_eq!(param(refresh, "client_id"), "dcr-client");
    assert_eq!(param(refresh, "resource"), resource.as_str());
    // rmcp omits scope when the refresh keeps the originally granted scopes.
    assert!(
        refresh
            .get("scope")
            .is_none_or(|scope| scope == "mcp:tools")
    );

    let reloaded = store.load().await.unwrap().unwrap();
    let token = reloaded.token_response.as_ref().unwrap();
    assert_eq!(token.access_token().secret(), "access-refreshed");
    // A refresh response without a new refresh token keeps the previous one.
    assert_eq!(token.refresh_token().unwrap().secret(), "refresh-code");

    // Exercise the product connection path, not just AuthorizationManager: the
    // Streamable HTTP client must actually put the refreshed bearer on requests.
    let config =
        json!({"mcpServers":{"demo":definition},"settings":{"timeoutMs":5000,"idleTimeoutMs":0}});
    tokio::fs::write(
        home.path().join(".config/sparrow/mcp.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    let manager =
        crate::core::mcp::Manager::load(home.path(), home.path(), tokio::sync::watch::channel(0).0)
            .await
            .unwrap();
    let output = manager
        .execute(
            json!({"tool":"demo:echo"}),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.text, "authorized");
    let headers = server.mock.mcp_authorizations.lock().unwrap().clone();
    assert!(headers.len() >= 3);
    assert!(
        headers
            .iter()
            .all(|header| header == "Bearer access-refreshed")
    );
    manager.close().await;
    server.stop().await;
}

#[tokio::test]
async fn preregistered_client_skips_registration_and_logout_removes_its_cache() {
    let server = MockServer::start().await;
    server
        .mock
        .registration_enabled
        .store(false, Ordering::SeqCst);
    let home = tempfile::tempdir().unwrap();
    let definition = mock_definition(&server, Some("registered-client"));

    let browser = Browser::new(Plan::Valid);
    let result = run_login(home.path(), &definition, &browser).await;
    result.unwrap();
    assert!(server.mock.registrations().is_empty());
    let params = authorization_params(&browser.urls()[0]);
    assert_eq!(param(&params, "client_id"), "registered-client");
    let requests = server.mock.token_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(param(&requests[0], "client_id"), "registered-client");

    let store = Store::new(home.path(), "demo", &definition);
    let stored = store.load().await.unwrap().unwrap();
    assert_eq!(stored.client_id, "registered-client");

    let manager = cached_manager(home.path(), &definition).await;
    assert_eq!(access_token(&manager).await, "access-code");
    // The cached token is still valid, so no second token request.
    assert_eq!(server.mock.token_requests().len(), 1);

    logout(home.path(), "demo", &definition).await.unwrap();
    assert!(!store.path.exists());
    assert!(store.load().await.unwrap().is_none());
    let result = cached(home.path(), "demo", &definition).await;
    assert_login_required(result);
    // Logout stays idempotent.
    logout(home.path(), "demo", &definition).await.unwrap();
    server.stop().await;
}

#[tokio::test]
async fn denied_and_cancelled_logins_preserve_previous_credentials() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let definition = mock_definition(&server, None);

    let browser = Browser::new(Plan::Valid);
    let result = run_login(home.path(), &definition, &browser).await;
    result.unwrap();
    let store = Store::new(home.path(), "demo", &definition);
    let saved = std::fs::read(&store.path).unwrap();

    // The resource owner denies the request: the callback reports failure and
    // no authorization code is exchanged.
    let browser = Browser::new(Plan::Denied);
    let error = run_login(home.path(), &definition, &browser)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("was denied"), "{error}");
    assert_eq!(server.mock.token_requests().len(), 1);
    assert_eq!(std::fs::read(&store.path).unwrap(), saved);

    let browser = Browser::new(Plan::WrongIssuer);
    let error = run_login(home.path(), &definition, &browser)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("issuer validation failed"),
        "{error}"
    );
    assert_eq!(server.mock.token_requests().len(), 1);
    assert_eq!(std::fs::read(&store.path).unwrap(), saved);

    // A login abandoned before the browser reaches the callback is cancelled
    // when the pending future is dropped. The credentials must stay untouched
    // and the held cache lock must be released.
    let browser = Browser::new(Plan::Silent);
    let notifier = browser.notifier();
    let mut pending = Box::pin(login(home.path(), "demo", &definition, notifier));
    let advertised = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if !browser.urls().is_empty() {
                break;
            }
            tokio::select! {
                result = &mut pending => panic!("login returned early: {result:?}"),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
        }
    });
    advertised
        .await
        .expect("login never advertised an authorization URL");
    drop(pending);
    assert_eq!(server.mock.token_requests().len(), 1);
    assert_eq!(std::fs::read(&store.path).unwrap(), saved);

    let manager = cached_manager(home.path(), &definition).await;
    assert_eq!(access_token(&manager).await, "access-code");

    // The dropped login must also have released the cross-process lock.
    let clear = logout(home.path(), "demo", &definition);
    let released = tokio::time::timeout(Duration::from_secs(10), clear);
    released.await.expect("cache lock").unwrap();
    server.stop().await;
}

#[tokio::test]
async fn dynamic_client_secrets_survive_reconnect_refresh_rotation_and_logout() {
    for method in [1, 2] {
        let server = MockServer::start().await;
        server.mock.auth_method.store(method, Ordering::SeqCst);
        server.mock.expires_in.store(0, Ordering::SeqCst);
        server.mock.rotate_refresh.store(true, Ordering::SeqCst);
        let home = tempfile::tempdir().unwrap();
        let definition = mock_definition(&server, None);
        run_login(home.path(), &definition, &Browser::new(Plan::Valid))
            .await
            .unwrap();
        let store = Store::new(home.path(), "demo", &definition);
        let document: Value = serde_json::from_slice(&std::fs::read(&store.path).unwrap()).unwrap();
        assert_eq!(
            document["client_registration"]["client_secret"],
            "dynamic-secret"
        );
        assert_eq!(document["client_registration"]["issuer"], server.base);
        assert_eq!(
            document["client_registration"]["client_secret_expires_at"],
            0
        );
        // A newly constructed manager simulates a process restart. Both Basic
        // and POST secret authentication must work without re-registering.
        let manager = cached_manager(home.path(), &definition).await;
        assert_eq!(access_token(&manager).await, "access-refreshed");
        drop(manager);
        let manager = cached_manager(home.path(), &definition).await;
        manager.refresh_token().await.unwrap();
        let requests = server.mock.token_requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1]["refresh_token"], "refresh-code");
        assert_eq!(requests[2]["refresh_token"], "refresh-rotated");
        assert_eq!(server.mock.registrations().len(), 1);
        let document: Value = serde_json::from_slice(&std::fs::read(&store.path).unwrap()).unwrap();
        assert_eq!(
            document["client_registration"]["client_secret"],
            "dynamic-secret"
        );
        assert_eq!(
            document["token_response"]["refresh_token"],
            "refresh-rotated"
        );
        if method == 1 {
            assert!(
                server
                    .mock
                    .token_authorizations
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|header| header.starts_with("Basic "))
            );
            assert!(
                requests
                    .iter()
                    .all(|form| !form.contains_key("client_secret"))
            );
        } else {
            assert!(requests.iter().all(|form| {
                form.get("client_secret")
                    .is_some_and(|secret| secret == "dynamic-secret")
            }));
        }
        logout(home.path(), "demo", &definition).await.unwrap();
        assert!(!store.path.exists());
        server.stop().await;
    }
}

#[tokio::test]
async fn pre_registered_secret_metadata_and_custom_callback_are_supported() {
    let server = MockServer::start().await;
    server.mock.auth_method.store(2, Ordering::SeqCst);
    server.mock.expires_in.store(0, Ordering::SeqCst);
    server
        .mock
        .registration_enabled
        .store(false, Ordering::SeqCst);
    let home = tempfile::tempdir().unwrap();
    let mut definition = mock_definition(&server, Some("registered-client"));
    let oauth = definition.oauth.as_mut().unwrap();
    oauth.client_secret = Some("dynamic-secret".into());
    oauth.redirect_uri = Some("http://localhost:{port}/oauth/return".into());
    oauth
        .authorization_params
        .insert("access_type".into(), "offline".into());
    oauth
        .authorization_params
        .insert("prompt".into(), "consent".into());
    let browser = Browser::new(Plan::Valid);
    run_login(home.path(), &definition, &browser).await.unwrap();
    let params = authorization_params(&browser.urls()[0]);
    assert_eq!(params["access_type"], "offline");
    assert_eq!(params["prompt"], "consent");
    assert!(params["redirect_uri"].starts_with("http://localhost:"));
    assert!(params["redirect_uri"].ends_with("/oauth/return"));
    assert!(!browser.urls()[0].contains("dynamic-secret"));
    assert!(server.mock.registrations().is_empty());
    let store = Store::new(home.path(), "demo", &definition);
    assert!(
        !std::fs::read_to_string(&store.path)
            .unwrap()
            .contains("dynamic-secret")
    );
    let manager = cached_manager(home.path(), &definition).await;
    assert_eq!(access_token(&manager).await, "access-refreshed");
    assert!(
        server
            .mock
            .token_requests()
            .iter()
            .all(|form| form["client_secret"] == "dynamic-secret")
    );
    server.stop().await;
}

#[tokio::test]
async fn configured_registration_metadata_is_sent_and_secret_expiry_fails_closed() {
    let server = MockServer::start().await;
    server.mock.auth_method.store(1, Ordering::SeqCst);
    let home = tempfile::tempdir().unwrap();
    let mut definition = mock_definition(&server, None);
    let oauth = definition.oauth.as_mut().unwrap();
    oauth.client_name = Some("Sparrow Test Distribution".into());
    oauth.client_uri = Some("https://example.com/sparrow".into());
    oauth.logo_uri = Some("https://example.com/logo.png".into());
    oauth.scope = Some("mcp:tools".into());
    oauth.scopes.clear();
    let browser = Browser::new(Plan::Valid);
    run_login(home.path(), &definition, &browser).await.unwrap();
    let registration = &server.mock.registrations()[0];
    assert_eq!(registration["client_name"], "Sparrow Test Distribution");
    assert_eq!(registration["client_uri"], "https://example.com/sparrow");
    assert_eq!(registration["logo_uri"], "https://example.com/logo.png");
    let store = Store::new(home.path(), "demo", &definition);
    let mut document: Value = serde_json::from_slice(&std::fs::read(&store.path).unwrap()).unwrap();
    document["client_registration"]["client_secret_expires_at"] = json!(1);
    std::fs::write(&store.path, serde_json::to_vec(&document).unwrap()).unwrap();
    let error = match cached(home.path(), "demo", &definition).await {
        Err(error) => error,
        Ok(_) => panic!("expired client secret must require login"),
    };
    assert!(error.to_string().contains("client secret expired"));
    assert!(!error.to_string().contains("dynamic-secret"));
    assert_eq!(server.mock.token_requests().len(), 1);
    server.stop().await;
}

#[test]
fn new_oauth_fields_validate_without_changing_legacy_cache_identity() {
    let home = tempfile::tempdir().unwrap();
    let old = json!({"clientId":null,"clientMetadataUrl":null,"scopes":[],"callbackPort":0});
    let definition = connection(
        Some("https://example.com/mcp"),
        Some(serde_json::from_value(old.clone()).unwrap()),
    );
    let identity =
        serde_json::to_vec(&("demo", &definition.url, &definition.headers, &Some(old))).unwrap();
    assert_eq!(
        Store::new(home.path(), "demo", &definition)
            .path
            .file_stem()
            .unwrap(),
        crate::core::digest_hex(identity).as_str()
    );
    // Reject flow overrides rather than weakening PKCE, state or resource binding.
    for key in [
        "client_id",
        "state",
        "code_challenge",
        "resource",
        "redirect_uri",
        "client_secret",
        "access_token",
    ] {
        let mut definition = definition.clone();
        definition
            .oauth
            .as_mut()
            .unwrap()
            .authorization_params
            .insert(key.into(), "bad".into());
        assert!(validate(&definition).is_err());
    }
    for redirect in [
        "https://example.com/callback",
        "http://example.com/callback",
        "http://localhost:9876/callback?state=bad",
        "http://user:secret@localhost:9876/callback",
        "http://localhost:9876/callback#bad",
        "http://localhost:9876/path:{port}/callback",
    ] {
        let mut definition = definition.clone();
        definition.oauth.as_mut().unwrap().redirect_uri = Some(redirect.into());
        assert!(validate(&definition).is_err());
    }
    let mut secret = definition.clone();
    secret.oauth.as_mut().unwrap().client_secret = Some("secret".into());
    assert!(validate(&secret).is_err());
    secret.oauth.as_mut().unwrap().client_id = Some("registered".into());
    assert!(validate(&secret).is_ok());
    secret.oauth.as_mut().unwrap().client_secret = Some("!echo unsafe".into());
    assert!(validate(&secret).is_err());
    secret.oauth.as_mut().unwrap().client_secret =
        Some("$SPARROW_MCP_NONEXISTENT_SECRET_TEST".into());
    let error = configured_secret(secret.oauth.as_ref().unwrap()).unwrap_err();
    assert!(format!("{error:#}").contains("Cannot resolve MCP OAuth clientSecret"));
}

#[tokio::test]
async fn secret_authenticated_client_silently_recovers_from_a_resource_401() {
    let server = MockServer::start().await;
    server.mock.auth_method.store(1, Ordering::SeqCst);
    let home = tempfile::tempdir().unwrap();
    let definition = mock_definition(&server, None);
    run_login(home.path(), &definition, &Browser::new(Plan::Valid))
        .await
        .unwrap();
    let config =
        json!({"mcpServers":{"demo":definition},"settings":{"timeoutMs":5000,"idleTimeoutMs":0}});
    tokio::fs::write(
        home.path().join(".config/sparrow/mcp.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .await
    .unwrap();
    let manager =
        crate::core::mcp::Manager::load(home.path(), home.path(), tokio::sync::watch::channel(0).0)
            .await
            .unwrap();
    let output = manager
        .execute(
            json!({"tool":"demo:echo"}),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.text, "authorized");
    let headers = server.mock.mcp_authorizations.lock().unwrap().clone();
    assert_eq!(
        headers.first().map(String::as_str),
        Some("Bearer access-code")
    );
    assert!(
        headers
            .iter()
            .skip(1)
            .all(|header| header == "Bearer access-refreshed")
    );
    assert_eq!(server.mock.token_requests().len(), 2);
    assert_eq!(server.mock.registrations().len(), 1);
    manager.close().await;
    server.stop().await;
}

#[tokio::test]
async fn live_manager_rejects_cache_replaced_by_a_different_client_or_issuer() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let definition = mock_definition(&server, None);
    run_login(home.path(), &definition, &Browser::new(Plan::Valid))
        .await
        .unwrap();
    let manager = cached_manager(home.path(), &definition).await;
    assert_eq!(access_token(&manager).await, "access-code");
    let store = Store::new(home.path(), "demo", &definition);
    let original: Value = serde_json::from_slice(&std::fs::read(&store.path).unwrap()).unwrap();
    for (key, value) in [
        ("client_id", "new-client"),
        ("issuer", "https://new-issuer.example"),
    ] {
        let mut document = original.clone();
        document[key] = json!(value);
        std::fs::write(&store.path, serde_json::to_vec(&document).unwrap()).unwrap();
        assert!(matches!(
            manager.get_access_token().await,
            Err(AuthError::AuthorizationRequired)
        ));
    }
    assert_eq!(server.mock.token_requests().len(), 1);
    server.stop().await;
}
