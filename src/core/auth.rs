//! Rig ChatGPT authentication, wrapped in Sparrow's private atomic cache and
//! cross-process lifecycle lock. No OAuth wire protocol or JWT parsing here.
use anyhow::{Context, Result, bail, ensure};
use rig_core::providers::chatgpt::auth::{AuthSource, Authenticator, DeviceCodeHandler};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub const PROVIDER: &str = "openai-codex";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginMethod {
    DeviceCode,
}
#[derive(Clone, Debug)]
pub enum LoginEvent {
    DeviceCode { url: String, code: String },
    Complete,
    Error(String),
}
// No Debug: this value contains a bearer token.
pub struct Credential {
    pub access: String,
    pub account_id: String,
}

pub fn path(home: &Path) -> PathBuf {
    home.join(".config/sparrow/chatgpt-auth.json")
}
fn document(path: &Path) -> Result<Value> {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        ensure!(
            !metadata.file_type().is_symlink(),
            "OAuth cache must not be a symlink"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                metadata.permissions().mode() & 0o077 == 0,
                "OAuth cache must be private (chmod 600)"
            );
        }
    }
    let bytes = std::fs::read(path).context("ChatGPT is not logged in; run /login")?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("Invalid ChatGPT OAuth cache"))?;
    ensure!(
        value.get(PROVIDER).is_none(),
        "Legacy auth.json is unsupported; run /login. The old credentials were not modified."
    );
    for key in ["access_token", "refresh_token", "id_token"] {
        if let Some(secret) = value[key].as_str() {
            crate::logging::register_secret(secret);
        }
    }
    Ok(value)
}
pub fn stored(path: &Path) -> Result<Credential> {
    let value = document(path)?;
    Ok(Credential {
        access: value["access_token"]
            .as_str()
            .filter(|token| !token.is_empty())
            .context("ChatGPT is not logged in; run /login")?
            .into(),
        account_id: value["account_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("Missing ChatGPT account; run /login")?
            .into(),
    })
}
pub fn available(provider: &super::config::Provider) -> bool {
    if provider.api == "openai-codex-responses" && provider.api_key.is_none() {
        provider
            .auth_path
            .as_deref()
            .is_some_and(|path| stored(path).is_ok())
    } else {
        super::config::credential(provider.api_key.as_deref()).is_ok()
    }
}
pub(super) async fn lock(path: &Path) -> Result<std::fs::File> {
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
async fn authenticate<H: rig_core::http_client::HttpClientExt>(
    client: &H,
    path: &Path,
    handler: DeviceCodeHandler,
    interactive: bool,
) -> Result<Credential> {
    use std::io::Write;
    let _lock = lock(path).await?;
    // Rig writes its cache directly. Give it a private staging file, then commit
    // atomically under the stable lifecycle lock; failures leave the real cache intact.
    let mut stage =
        tempfile::NamedTempFile::new_in(path.parent().context("Missing OAuth directory")?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        stage
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    let previous = if path.exists() {
        document(path)?
    } else {
        serde_json::json!({})
    };
    // Explicit login must always start a new device flow, never reuse or refresh
    // the old session. Keep the real cache untouched until authorization succeeds.
    let initial = if interactive {
        serde_json::json!({})
    } else {
        previous.clone()
    };
    stage.write_all(&serde_json::to_vec(&initial)?)?;
    let authenticator = Authenticator::new(
        AuthSource::OAuth,
        Some(stage.path().into()),
        handler,
        interactive,
    );
    let context = authenticator
        .auth_context(client)
        .await
        // The library's AuthError may contain raw error bodies. Never propagate it.
        .map_err(|_| {
            anyhow::anyhow!("ChatGPT authentication failed; run /login or check your connection")
        })?;
    crate::logging::register_secret(context.access_token.expose());
    let credential = Credential {
        access: context.access_token.expose().into(),
        account_id: context.account_id.context("Missing ChatGPT account")?,
    };
    ensure!(
        interactive
            || previous["account_id"]
                .as_str()
                .is_none_or(|account| account == credential.account_id),
        "ChatGPT account changed during refresh; run /login"
    );
    document(stage.path())?;
    stage.as_file().sync_all()?;
    stage
        .persist(path)
        .map_err(|error| error.error)
        .context("Cannot save OAuth cache")?;
    // Opening directories for fsync is a Unix durability step. Windows ordinary
    // File::open cannot open directory handles (and reports access denied).
    #[cfg(unix)]
    std::fs::File::open(path.parent().context("Missing OAuth directory")?)?.sync_all()?;
    Ok(credential)
}
pub async fn resolve(client: &reqwest::Client, path: &Path) -> Result<Credential> {
    authenticate(
        &rig_reqwest::ReqwestClient::from(client.clone()),
        path,
        DeviceCodeHandler::new(|_| {}),
        false,
    )
    .await
}
pub async fn login(
    home: &Path,
    method: LoginMethod,
    events: mpsc::Sender<LoginEvent>,
    cancel: CancellationToken,
) -> Result<()> {
    let LoginMethod::DeviceCode = method;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .build()?;
    let sender = events.clone();
    let handler = DeviceCodeHandler::new(move |prompt| {
        let _ = sender.try_send(LoginEvent::DeviceCode {
            url: prompt.verification_uri,
            code: prompt.user_code,
        });
    });
    let (_, models) = super::config::load(home).await?;
    let cache = models
        .providers
        .get(PROVIDER)
        .and_then(|provider| provider.auth_path.clone())
        .unwrap_or_else(|| path(home));
    let client = rig_reqwest::ReqwestClient::from(client);
    tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("Login cancelled"),
        result = tokio::time::timeout(Duration::from_secs(1020), authenticate(&client, &cache, handler, true)) => { result.context("Login timed out")??; }
    }
    events.send(LoginEvent::Complete).await?;
    Ok(())
}

#[cfg(test)]
#[path = "auth_test.rs"]
mod tests;
