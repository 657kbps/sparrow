//! MCP OAuth wire behavior belongs to rmcp. Sparrow owns explicit login, the
//! loopback callback and a private, atomic, cross-process coordinated cache.
use super::{
    Definition,
    oauth_http::{ClientRegistration, OAuthHttp, RegistrationCapture},
};
use anyhow::{Context, Result, ensure};
use oauth2::TokenResponse;
use rmcp::transport::auth::{
    AuthError, AuthorizationManager, AuthorizationRequest, AuthorizationSession,
    CredentialRefreshGuard, CredentialStore, InMemoryCredentialStore, OAuthClientConfig,
    StoredCredentials,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct OAuthConfig {
    pub client_id: Option<String>,
    pub client_metadata_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub authorization_params: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub scopes: Vec<String>,
    /// Zero selects an ephemeral port (recommended for native public clients).
    pub callback_port: u16,
}

fn secure_url(value: &str) -> Result<()> {
    let url = reqwest::Url::parse(value)?;
    let loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && loopback),
        "MCP OAuth requires HTTPS (HTTP is allowed only on loopback)"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "MCP OAuth URLs must not contain user info or fragments"
    );
    Ok(())
}

fn scopes(oauth: &OAuthConfig) -> Vec<String> {
    oauth
        .scope
        .as_ref()
        .map(|scope| scope.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_else(|| oauth.scopes.clone())
}

fn redirect_url(oauth: &OAuthConfig) -> Result<reqwest::Url> {
    let template = oauth
        .redirect_uri
        .as_deref()
        .unwrap_or("http://127.0.0.1:0/callback");
    ensure!(
        template.matches("{port}").count() <= 1
            && (!template.contains("{port}")
                || template
                    .split_once("://")
                    .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
                    .is_some_and(|authority| authority.ends_with(":{port}"))),
        "MCP OAuth redirectUri supports {{port}} only in the port position"
    );
    let url = reqwest::Url::parse(&template.replace("{port}", "0"))
        .context("Invalid MCP OAuth redirectUri")?;
    secure_url(url.as_str())?;
    ensure!(
        url.scheme() == "http" && url.query().is_none(),
        "MCP OAuth redirectUri must be an HTTP loopback URL without a query"
    );
    ensure!(
        oauth.redirect_uri.is_none() || oauth.callback_port == 0,
        "Specify oauth.redirectUri or oauth.callbackPort, not both"
    );
    Ok(url)
}

async fn callback_listener(oauth: &OAuthConfig) -> Result<(TcpListener, String)> {
    let mut url = redirect_url(oauth)?;
    let port = if oauth.redirect_uri.is_some() {
        url.port_or_known_default().unwrap_or(0)
    } else {
        oauth.callback_port
    };
    let host = url
        .host_str()
        .context("Missing MCP OAuth callback host")?
        .trim_matches(['[', ']']);
    let listener = TcpListener::bind((host, port))
        .await
        .context("Cannot bind MCP OAuth callback address")?;
    url.set_port(Some(listener.local_addr()?.port()))
        .map_err(|_| anyhow::anyhow!("Invalid MCP OAuth callback port"))?;
    Ok((listener, url.to_string()))
}

fn configured_secret(oauth: &OAuthConfig) -> Result<Option<String>> {
    crate::core::config::credential(oauth.client_secret.as_deref())
        .context("Cannot resolve MCP OAuth clientSecret")
}

pub(super) fn validate(definition: &Definition) -> Result<()> {
    if let Some(oauth) = &definition.oauth {
        secure_url(
            definition
                .url
                .as_deref()
                .context("MCP OAuth requires HTTP transport")?,
        )?;
        ensure!(
            !has_authorization(definition),
            "MCP OAuth conflicts with the Authorization header"
        );
        ensure!(
            oauth
                .client_id
                .as_ref()
                .is_none_or(|id| !id.trim().is_empty()),
            "Empty MCP OAuth clientId"
        );
        if let Some(secret) = &oauth.client_secret {
            ensure!(
                oauth.client_id.is_some(),
                "MCP OAuth clientSecret requires a pre-registered clientId"
            );
            ensure!(
                !secret.trim().is_empty() && !secret.starts_with('!'),
                "MCP OAuth clientSecret must be a literal or an environment reference, not a command"
            );
            if !secret.starts_with('$') {
                crate::logging::register_secret(secret);
            }
        }
        if let Some(name) = &oauth.client_name {
            ensure!(
                !name.trim().is_empty() && !name.chars().any(char::is_control),
                "Invalid MCP OAuth clientName"
            );
        }
        for url in [&oauth.client_uri, &oauth.logo_uri].into_iter().flatten() {
            secure_url(url)?;
        }
        redirect_url(oauth)?;
        ensure!(
            oauth.scope.is_none() || oauth.scopes.is_empty(),
            "Specify oauth.scope or oauth.scopes, not both"
        );
        for scope in scopes(oauth) {
            ensure!(
                !scope.is_empty()
                    && scope.bytes().all(|byte| byte == 0x21
                        || (0x23..=0x5b).contains(&byte)
                        || (0x5d..=0x7e).contains(&byte)),
                "Invalid MCP OAuth scope"
            );
        }
        for key in oauth.authorization_params.keys() {
            ensure!(
                !key.is_empty()
                    && ![
                        "client_id",
                        "client_secret",
                        "code",
                        "code_verifier",
                        "code_challenge",
                        "code_challenge_method",
                        "redirect_uri",
                        "resource",
                        "response_type",
                        "scope",
                        "state",
                        "access_token",
                        "refresh_token"
                    ]
                    .contains(&key.as_str()),
                "OAuth authorizationParams cannot override reserved flow or credential parameters"
            );
        }
        if let Some(url) = &oauth.client_metadata_url {
            let url = reqwest::Url::parse(url)?;
            ensure!(
                url.scheme() == "https"
                    && url.path() != "/"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none(),
                "MCP OAuth clientMetadataUrl must be an HTTPS metadata document URL"
            );
        }
    }
    Ok(())
}

fn has_authorization(definition: &Definition) -> bool {
    definition
        .headers
        .keys()
        .any(|name| name.eq_ignore_ascii_case("authorization"))
}

// Backwards-compatible extension of the SDK's original cache document. Keep
// registration secrets bound to the token's exact client and issuer, and preserve
// them when the SDK replaces only the token_response during refresh.
#[derive(Deserialize, Serialize)]
struct CacheDocument {
    #[serde(flatten)]
    credentials: StoredCredentials,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_registration: Option<ClientRegistration>,
}

#[derive(Clone)]
pub(super) struct Store {
    path: PathBuf,
    registration: Arc<Mutex<Option<ClientRegistration>>>,
    binding: Option<(String, Option<String>)>,
}
impl Store {
    pub(super) fn new(home: &Path, server: &str, definition: &Definition) -> Self {
        // Bind tokens to the exact resource, server and authentication settings.
        // Descriptions and idle/timeout settings do not change credential identity.
        let identity = serde_json::to_vec(&(
            server,
            &definition.url,
            &definition.headers,
            &definition.oauth,
        ))
        .expect("MCP configuration is serializable");
        let key = crate::core::digest_hex(identity);
        Self {
            path: home
                .join(".config/sparrow/mcp-auth")
                .join(format!("{key}.json")),
            registration: Arc::new(Mutex::new(None)),
            binding: None,
        }
    }

    fn bound(&self, credentials: &StoredCredentials) -> Self {
        let mut store = self.clone();
        store.binding = Some((credentials.client_id.clone(), credentials.issuer.clone()));
        store
    }

    pub(super) async fn lock(&self) -> Result<std::fs::File> {
        lock(&self.path).await
    }
}
async fn lock(path: &Path) -> Result<std::fs::File> {
    let directory = path.parent().context("Missing OAuth directory")?;
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(directory).await?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path.with_extension("lock"))?;
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(()),
                Err(std::fs::TryLockError::WouldBlock) => {
                    tokio::time::sleep(Duration::from_millis(50)).await
                }
                Err(error) => return Err(anyhow::Error::new(error)),
            }
        }
    })
    .await
    .context("Authentication lock timed out")??;
    Ok(file)
}
fn store_error(_: impl std::fmt::Display) -> AuthError {
    // Neither serde errors nor provider bodies should leak token material.
    AuthError::CredentialStoreError("Cannot read or write private MCP OAuth cache".into())
}
fn register_secrets(credentials: &StoredCredentials) {
    if let Some(token) = &credentials.token_response {
        crate::logging::register_secret(token.access_token().secret());
        if let Some(refresh) = token.refresh_token() {
            crate::logging::register_secret(refresh.secret());
        }
    }
}
// Callers hold the lifecycle lock across login/logout; the SDK holds the same
// lock across refresh. load/save/clear must not re-acquire it.
#[async_trait::async_trait]
impl CredentialStore for Store {
    async fn load(&self) -> std::result::Result<Option<StoredCredentials>, AuthError> {
        let path = self.path.clone();
        let registration = self.registration.clone();
        let binding = self.binding.clone();
        tokio::task::spawn_blocking(move || {
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    *registration.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    return Ok(None);
                }
                Err(error) => return Err(store_error(error)),
            };
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                return Err(store_error("Cache is not a regular file"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o077 != 0 {
                    return Err(store_error("Cache must be private"));
                }
            }
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let file = options.open(&path).map_err(store_error)?;
            let metadata = file.metadata().map_err(store_error)?;
            if !metadata.is_file() || metadata.len() > 1024 * 1024 {
                return Err(store_error("Invalid cache file"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o077 != 0 {
                    return Err(store_error("Cache must be private"));
                }
            }
            let mut bytes = Vec::new();
            std::io::Read::take(file, 1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(store_error)?;
            let document: CacheDocument = serde_json::from_slice(&bytes).map_err(store_error)?;
            if let Some((id, issuer)) = binding
                && (id != document.credentials.client_id || issuer != document.credentials.issuer)
            {
                return Err(AuthError::AuthorizationRequired);
            }
            register_secrets(&document.credentials);
            let client = document.client_registration.filter(|client| {
                client.client_id == document.credentials.client_id
                    && client.issuer == document.credentials.issuer
            });
            if let Some(secret) = client
                .as_ref()
                .and_then(|client| client.client_secret.as_deref())
            {
                crate::logging::register_secret(secret);
            }
            *registration.lock().unwrap_or_else(|e| e.into_inner()) = client;
            Ok(Some(document.credentials))
        })
        .await
        .map_err(store_error)?
    }

    async fn save(&self, credentials: StoredCredentials) -> std::result::Result<(), AuthError> {
        if let Some((id, issuer)) = &self.binding
            && (*id != credentials.client_id || *issuer != credentials.issuer)
        {
            return Err(AuthError::AuthorizationRequired);
        }
        register_secrets(&credentials);
        // Commit without an await: a detached spawn_blocking writer could
        // outlive cancellation, lose its caller's lock and overwrite a newer login.
        let directory = self
            .path
            .parent()
            .ok_or_else(|| store_error("Missing cache directory"))?;
        let mut stage = tempfile::NamedTempFile::new_in(directory).map_err(store_error)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            stage
                .as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(store_error)?;
        }
        let client_registration = self
            .registration
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .filter(|client| {
                client.client_id == credentials.client_id && client.issuer == credentials.issuer
            });
        let document = CacheDocument {
            credentials,
            client_registration,
        };
        serde_json::to_writer(&mut stage, &document).map_err(store_error)?;
        stage.flush().map_err(store_error)?;
        stage.as_file().sync_all().map_err(store_error)?;
        stage.persist(&self.path).map_err(store_error)?;
        #[cfg(unix)]
        std::fs::File::open(directory)
            .and_then(|file| file.sync_all())
            .map_err(store_error)?;
        Ok(())
    }

    async fn clear(&self) -> std::result::Result<(), AuthError> {
        // Likewise, deletion must finish before cancellation can release the lock.
        match std::fs::remove_file(&self.path) {
            Ok(()) => {
                *self.registration.lock().unwrap_or_else(|e| e.into_inner()) = None;
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                *self.registration.lock().unwrap_or_else(|e| e.into_inner()) = None;
                Ok(())
            }
            Err(error) => Err(store_error(error)),
        }
    }

    async fn acquire_refresh_guard(
        &self,
    ) -> std::result::Result<Option<CredentialRefreshGuard>, AuthError> {
        Ok(Some(CredentialRefreshGuard::new(
            self.lock().await.map_err(store_error)?,
        )))
    }
}

fn auth_error(error: AuthError) -> anyhow::Error {
    // SDK errors may include raw token endpoint responses. Only expose a class.
    let reason = match error {
        AuthError::CredentialStoreError(_) => "cannot access private credential cache",
        AuthError::PkceUnsupported => "server does not support PKCE S256",
        AuthError::AuthorizationRequired
        | AuthError::TokenExpired
        | AuthError::TokenRefreshRejected(_) => "login required; run sparrow mcp login <server>",
        AuthError::AuthorizationServerMismatch { .. }
        | AuthError::AuthorizationServerMissingIssuer { .. } => {
            "authorization server issuer validation failed"
        }
        AuthError::RegistrationFailed(_) => "client registration failed",
        AuthError::TokenExchangeFailed(_) => {
            "authorization code / token exchange failed; the server rejected the exchange or returned an invalid response"
        }
        AuthError::TokenRefreshFailed(_) => {
            "token refresh failed; check the network and authorization server, then retry or log in again"
        }
        AuthError::MetadataError(_) => {
            "authorization metadata discovery failed; check the server URL and its OAuth discovery documents"
        }
        AuthError::NoAuthorizationSupport => "server did not advertise OAuth authorization support",
        AuthError::HttpError(error) => return http_error(&error),
        _ => {
            "discovery, authorization or token exchange failed; check the server and try logging in again"
        }
    };
    anyhow::anyhow!("MCP OAuth: {reason}")
}

// Never print SDK error strings verbatim: registration/token responses can
// contain newly issued secrets which have not yet reached our credential store.
fn diagnostic_url(value: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(value) else {
        return "[invalid endpoint URL]".into();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    crate::logging::redact(url.as_str())
}

fn http_error(error: &reqwest::Error) -> anyhow::Error {
    let reason = if error.is_timeout() {
        "request timed out"
    } else if error.is_connect() {
        "connection failed (DNS, TCP, proxy or TLS)"
    } else if error.is_builder() {
        "invalid HTTP request configuration"
    } else {
        "HTTP request or response failed"
    };
    let mut message = format!("MCP OAuth: {reason}");
    if let Some(url) = error.url() {
        message.push_str(&format!("\n  endpoint: {}", diagnostic_url(url.as_str())));
    }
    if let Some(status) = error.status() {
        message.push_str(&format!("\n  HTTP status: {status}"));
    }
    anyhow::anyhow!(message)
}

fn registration_error(error: AuthError, endpoint: Option<&str>) -> anyhow::Error {
    let AuthError::RegistrationFailed(mut detail) = error else {
        return auth_error(error);
    };
    let mut message = "MCP OAuth: client registration failed".to_owned();
    let Some(endpoint) = endpoint else {
        message.push_str("\n  server metadata has no registration_endpoint\n  hint: configure a pre-registered oauth.clientId, or oauth.clientMetadataUrl if the server supports it");
        return anyhow::anyhow!(message);
    };
    message.push_str(&format!("\n  endpoint: POST {}", diagnostic_url(endpoint)));
    // rmcp 3.5.1 wraps registration errors as strings. Read only its status
    // envelope, never interpolate arbitrary provider text into the diagnostic.
    loop {
        let unwrapped = ["Dynamic registration failed: ", "Registration failed: "]
            .iter()
            .find_map(|prefix| detail.strip_prefix(prefix));
        match unwrapped {
            Some(inner) => detail = inner.to_owned(),
            None => break,
        }
    }
    if let Some((status, body)) = detail
        .strip_prefix("HTTP ")
        .and_then(|value| value.split_once(':'))
        && let Some(status) = status
            .split_whitespace()
            .next()
            .and_then(|code| code.parse::<u16>().ok())
            .and_then(|code| oauth2::http::StatusCode::from_u16(code).ok())
    {
        message.push_str(&format!(
            "\n  HTTP status: {status}\n  server response: {}",
            registration_response(body)
        ));
        let hint = match status.as_u16() {
            401 => {
                "the registration endpoint requires authorization; check the server's client registration requirements"
            }
            403 => {
                "the server denied client registration; check its client-access policy (some services require approved clients)"
            }
            429 => "the registration endpoint is rate limited; retry later",
            500..=599 => {
                "the registration endpoint reported a server error; retry later or contact the provider"
            }
            _ => "check the server's registration requirements, redirect URI and requested scopes",
        };
        message.push_str(&format!("\n  hint: {hint}"));
    } else {
        let reason = if detail.starts_with("analyze response error:") {
            "the registration endpoint returned an invalid client registration response"
        } else if detail.starts_with("HTTP request error:") {
            "registration HTTP request failed; check DNS, connectivity, TLS and timeouts"
        } else {
            "the SDK could not complete client registration; check the server's registration requirements"
        };
        message.push_str(&format!("\n  reason: {reason}"));
    }
    anyhow::anyhow!(message)
}

fn registration_response(body: &str) -> String {
    // A bounded allowlist keeps useful protocol errors while excluding arbitrary
    // response fields, error descriptions, HTML and echoed request credentials.
    let body = body.trim();
    if [
        "Forbidden",
        "Unauthorized",
        "Bad Request",
        "Not Found",
        "Too Many Requests",
        "Internal Server Error",
        "Service Unavailable",
    ]
    .contains(&body)
    {
        return body.into();
    }
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body)
        && let Some(code) = value.get("error").and_then(|value| value.as_str())
        && [
            "invalid_redirect_uri",
            "invalid_client_metadata",
            "invalid_client",
            "invalid_request",
            "unauthorized_client",
            "unsupported_grant_type",
            "invalid_scope",
            "access_denied",
            "server_error",
            "temporarily_unavailable",
            "invalid_software_statement",
            "unapproved_software_statement",
        ]
        .contains(&code)
    {
        return format!("OAuth error {code} (other response fields omitted)");
    }
    "body omitted because it may contain credentials".into()
}

pub(super) fn http_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .build()?)
}

async fn manager(
    definition: &Definition,
) -> Result<(AuthorizationManager, Option<String>, RegistrationCapture)> {
    let url = definition
        .url
        .as_ref()
        .context("MCP OAuth requires an HTTP server")?;
    secure_url(url)?;
    let oauth = definition.oauth.clone().unwrap_or_default();
    let registration = RegistrationCapture::new(oauth.client_uri, oauth.logo_uri);
    let client = http_client()?;
    let http = OAuthHttp::new(client.clone(), registration.clone());
    let mut manager =
        AuthorizationManager::new_with_oauth_http_client(url.as_str(), Arc::new(http))
            .await
            .map_err(auth_error)?;
    // Probe the real resource to honor RFC 9728 WWW-Authenticate pointers, even
    // when protected-resource metadata is not at the conventional endpoint.
    let mut probe = client.get(url).header("MCP-Protocol-Version", "2025-06-18");
    for (name, value) in &definition.headers {
        probe = probe.header(name, value);
    }
    let response = probe
        .send()
        .await
        .map_err(|error| auth_error(AuthError::HttpError(error)))
        .context("Cannot discover MCP OAuth challenge")?;
    let challenge = response
        .headers()
        .get(reqwest::header::WWW_AUTHENTICATE)
        .and_then(|value| value.to_str().ok());
    let resolution = manager
        .resolve_metadata_from_challenge(challenge)
        .await
        .map_err(auth_error)?;
    ensure!(
        resolution.source.is_discovered(),
        "MCP server did not advertise OAuth metadata"
    );
    secure_url(&resolution.metadata.authorization_endpoint)?;
    secure_url(&resolution.metadata.token_endpoint)?;
    if let Some(endpoint) = &resolution.metadata.registration_endpoint {
        secure_url(endpoint)?;
    }
    let registration_endpoint = resolution.metadata.registration_endpoint.clone();
    registration.set_endpoint(registration_endpoint.clone());
    manager.set_metadata(resolution.metadata);
    Ok((manager, registration_endpoint, registration))
}

/// Silent connection path: no browser, registration or authorization prompts.
pub(super) async fn cached(
    home: &Path,
    server: &str,
    definition: &Definition,
) -> Result<Option<AuthorizationManager>> {
    if definition.url.is_none() || has_authorization(definition) {
        return Ok(None);
    }
    let store = Store::new(home, server, definition);
    if store.load().await.map_err(auth_error)?.is_none() {
        ensure!(
            definition.oauth.is_none(),
            "MCP OAuth login required; run sparrow mcp login {server}"
        );
        return Ok(None);
    }
    let _guard = store.lock().await?;
    let (mut manager, _, _) = manager(definition).await?;
    manager.set_credential_store(store.clone());
    ensure!(
        manager.initialize_from_store().await.map_err(auth_error)?,
        "MCP OAuth login required; run sparrow mcp login {server}"
    );
    let stored = store
        .load()
        .await
        .map_err(auth_error)?
        .context("MCP OAuth credentials disappeared; log in again")?;
    let registration = store.registration.lock().unwrap().clone();
    let oauth = definition.oauth.clone().unwrap_or_default();
    if let Some(id) = &oauth.client_id {
        ensure!(
            *id == stored.client_id,
            "MCP OAuth cached client identity changed; log in again"
        );
    }
    let mut secret = configured_secret(&oauth)?;
    if secret.is_none()
        && let Some(client) = &registration
    {
        if client.client_secret.is_some()
            && let Some(expiry) = client.client_secret_expires_at
        {
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            ensure!(
                expiry == 0 || expiry > now,
                "MCP OAuth client secret expired; run sparrow mcp login {server}"
            );
        }
        secret = client.client_secret.clone();
    }
    let redirect = registration
        .as_ref()
        .and_then(|client| client.redirect_uris.first())
        .cloned()
        .unwrap_or_else(|| "http://127.0.0.1/callback".into());
    let mut config = OAuthClientConfig::new(stored.client_id.clone(), redirect)
        .with_scopes(stored.granted_scopes.clone());
    if let Some(secret) = secret {
        config = config.with_client_secret(secret);
    }
    manager.configure_client(config).map_err(auth_error)?;
    // A live connection must never refresh another login's client/issuer using
    // its old in-memory OAuth configuration. Reconnect after reauthorization.
    manager.set_credential_store(store.bound(&stored));
    Ok(Some(manager))
}

pub(super) async fn logout(home: &Path, server: &str, definition: &Definition) -> Result<()> {
    ensure!(
        definition.url.is_some(),
        "MCP OAuth requires an HTTP server"
    );
    let store = Store::new(home, server, definition);
    let _guard = store.lock().await?;
    store.clear().await.map_err(auth_error)
}

pub(super) async fn login(
    home: &Path,
    server: &str,
    definition: &Definition,
    notify: impl Fn(&str),
) -> Result<()> {
    ensure!(
        definition.url.is_some(),
        "MCP OAuth requires an HTTP server"
    );
    ensure!(
        !has_authorization(definition),
        "Remove the Authorization header before using MCP OAuth"
    );
    validate(definition)?;
    let store = Store::new(home, server, definition);
    let _guard = store.lock().await?;
    let oauth = definition.oauth.clone().unwrap_or_default();
    // Bind before registration so the advertised port is already reserved.
    let (listener, redirect) = callback_listener(&oauth).await?;
    let secret = configured_secret(&oauth)?;
    let mut request = AuthorizationRequest::new(&redirect)
        .with_client_name(oauth.client_name.as_deref().unwrap_or("Sparrow"))
        .with_scopes(scopes(&oauth));
    if let Some(id) = &oauth.client_id {
        request = request.with_preregistered_client(id.clone());
    }
    if let Some(secret) = secret {
        request = request.with_client_secret(secret);
    }
    if let Some(url) = &oauth.client_metadata_url {
        request = request.with_client_metadata_url(url.clone());
    }
    // Failed or cancelled login leaves existing credentials intact.
    let memory = InMemoryCredentialStore::new();
    let (mut manager, registration_endpoint, registration) = manager(definition).await?;
    manager.set_credential_store(memory.clone());
    let mut session = AuthorizationSession::new(manager, request)
        .await
        .map_err(|(_, error)| registration_error(error, registration_endpoint.as_deref()))?;
    if !oauth.authorization_params.is_empty() {
        let mut url = reqwest::Url::parse(session.get_authorization_url())?;
        for (key, value) in &oauth.authorization_params {
            ensure!(
                !url.query_pairs()
                    .any(|(existing, _)| existing == key.as_str()),
                "MCP OAuth authorizationParams conflict with authorization server parameters"
            );
            url.query_pairs_mut().append_pair(key, value);
        }
        session.auth_url = url.to_string();
    }
    notify(session.get_authorization_url());
    callback(&listener, &redirect, &session).await?;
    let credentials = memory
        .load()
        .await
        .map_err(auth_error)?
        .context("MCP OAuth returned no credentials")?;
    if let Some(mut client) = registration.get() {
        ensure!(
            client.client_id == credentials.client_id,
            "MCP OAuth registration client ID did not match the issued credentials"
        );
        client.issuer = credentials.issuer.clone();
        *store.registration.lock().unwrap() = Some(client);
    }
    store.save(credentials).await.map_err(auth_error)
}

async fn callback(
    listener: &TcpListener,
    redirect: &str,
    session: &AuthorizationSession,
) -> Result<()> {
    let redirect = reqwest::Url::parse(redirect)?;
    let expected_state = reqwest::Url::parse(session.get_authorization_url())?
        .query_pairs()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value.into_owned())
        .context("MCP OAuth missing authorization state")?;
    loop {
        let (stream, _) = listener.accept().await?;
        let mut reader = BufReader::new(stream);
        // Bound both time and memory per request; unrelated local requests do
        // not consume the pending OAuth state or end the login attempt.
        let mut line = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(3), async {
            use tokio::io::AsyncReadExt;
            (&mut reader).take(8192).read_until(b'\n', &mut line).await
        })
        .await;
        if !matches!(read, Ok(Ok(_))) || !line.ends_with(b"\r\n") {
            continue;
        }
        let request = String::from_utf8_lossy(&line);
        let parts: Vec<_> = request.split_whitespace().collect();
        let url = parts.get(1).and_then(|target| {
            if !target.starts_with('/') {
                return None;
            }
            let url = reqwest::Url::parse(&format!(
                "{}{target}",
                redirect.origin().ascii_serialization()
            ))
            .ok()?;
            (url.path() == redirect.path() && url.fragment().is_none()).then_some(url)
        });
        let valid = parts.first() == Some(&"GET")
            && url.as_ref().is_some_and(|url| {
                let states: Vec<_> = url
                    .query_pairs()
                    .filter(|(key, _)| key == "state")
                    .collect();
                states.len() == 1
                    && states[0].1 == expected_state
                    && ["code", "error", "iss"]
                        .iter()
                        .all(|name| url.query_pairs().filter(|(key, _)| key == name).count() <= 1)
            });
        if !valid {
            let _ = reader.get_mut().write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 16\r\nConnection: close\r\n\r\nInvalid callback").await;
            continue;
        }
        let url = url.expect("validated callback URL");
        let result = if url.query_pairs().any(|(key, _)| key == "error") {
            Err(anyhow::anyhow!("MCP OAuth authorization was denied"))
        } else {
            session
                .handle_callback_url(url.as_str())
                .await
                .map(|_| ())
                .map_err(auth_error)
        };
        let body = if result.is_ok() {
            "Sparrow MCP login complete. You may close this window."
        } else {
            "Sparrow MCP login failed. Return to your terminal."
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = reader.get_mut().write_all(response.as_bytes()).await;
        return result;
    }
}

#[cfg(test)]
mod tests;
