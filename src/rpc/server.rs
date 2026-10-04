use super::validation::{RpcError, dispatch};
use crate::{core::Service, logging, protocol::PROTOCOL_VERSION};
use anyhow::{Context, Result};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use std::{io::Write, sync::Arc};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct HttpState {
    service: Service,
    authorization: Arc<str>,
}
#[derive(serde::Serialize)]
#[serde(untagged)]
enum WireResponse {
    Result {
        jsonrpc: &'static str,
        id: Value,
        result: crate::core::Response,
    },
    Error {
        jsonrpc: &'static str,
        id: Value,
        error: RpcError,
    },
}
#[derive(serde::Serialize)]
#[serde(untagged)]
enum HttpResponse {
    Single(WireResponse),
    Batch(Vec<WireResponse>),
}
fn error(id: Value, error: RpcError) -> WireResponse {
    WireResponse::Error {
        jsonrpc: "2.0",
        id,
        error,
    }
}
async fn request(service: &Service, value: Value) -> Option<WireResponse> {
    let id = value.get("id").cloned().unwrap_or(Value::Null);
    if value["jsonrpc"] != "2.0"
        || !value["method"].is_string()
        || !value.is_object()
        || (!id.is_null() && !id.is_string() && !id.is_number())
    {
        return Some(error(Value::Null, RpcError::new(-32600, "Invalid Request")));
    }
    let notification = value.get("id").is_none();
    let result = dispatch(
        service,
        value["method"].as_str().unwrap(),
        value.get("params").cloned(),
    )
    .await;
    if notification {
        return None;
    }
    Some(match result {
        Ok(result) => WireResponse::Result {
            jsonrpc: "2.0",
            id,
            result,
        },
        Err(e) => error(id, e),
    })
}
async fn handle(State(state): State<HttpState>, headers: HeaderMap, body: Bytes) -> Response {
    let supplied = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // Constant-time comparison for equal-sized credentials.
    let expected = state.authorization.as_bytes();
    let supplied = supplied.as_bytes();
    let mut mismatch = expected.len() ^ supplied.len();
    for (a, b) in expected.iter().zip(supplied) {
        mismatch |= (a ^ b) as usize;
    }
    if mismatch != 0 {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return Json(error(Value::Null, RpcError::new(-32700, "Parse error"))).into_response();
        }
    };
    let response = if let Value::Array(batch) = value {
        if batch.is_empty() {
            Some(HttpResponse::Single(error(
                Value::Null,
                RpcError::new(-32600, "Invalid Request"),
            )))
        } else {
            let mut responses = vec![];
            for value in batch {
                if let Some(response) = request(&state.service, value).await {
                    responses.push(response);
                }
            }
            if responses.is_empty() {
                None
            } else {
                Some(HttpResponse::Batch(responses))
            }
        }
    } else {
        request(&state.service, value)
            .await
            .map(HttpResponse::Single)
    };
    match response {
        Some(value) => Json(value).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    }
}
fn router(service: Service, token: &str) -> Router {
    Router::new()
        .route("/rpc", post(handle))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .with_state(HttpState {
            service,
            authorization: format!("Bearer {token}").into(),
        })
}
pub async fn run(service: Service, port: u16) -> Result<()> {
    let listener = match tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await
    {
        Ok(listener) => listener,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?
        }
        Err(e) => return Err(e.into()),
    };
    let token = std::env::var("SPARROW_RPC_TOKEN").unwrap_or_else(|_| {
        format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )
    });
    anyhow::ensure!(
        !token.is_empty() && !token.contains(['\r', '\n']),
        "Invalid RPC token"
    );
    logging::register_secret(&token);
    // Install handlers before publishing readiness to eliminate a shutdown race.
    let signal = StopSignal::new()?;
    println!(
        "{}",
        json!({"type":"ready","protocolVersion":PROTOCOL_VERSION,"port":listener.local_addr()?.port(),"token":token,"logFile":logging::file_path()})
    );
    std::io::stdout().flush()?;
    let shutdown = CancellationToken::new();
    let server = axum::serve(listener, router(service.clone(), &token))
        .with_graceful_shutdown(shutdown.clone().cancelled_owned());
    let server = server.into_future();
    tokio::pin!(server);
    let result = tokio::select! {
        result = &mut server => result.context("RPC server failed"),
        result = signal.wait() => {
            result?;
            // Cancel active operations before draining HTTP connections.
            let result = service.close().await;
            shutdown.cancel();
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut server).await.context("RPC shutdown timed out")??;
            result
        }
    };
    service.close().await?;
    result
}
struct StopSignal {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
}
impl StopSignal {
    fn new() -> Result<Self> {
        Ok(Self {
            #[cfg(unix)]
            interrupt: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?,
            #[cfg(unix)]
            terminate: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?,
        })
    }
    async fn wait(mut self) -> Result<()> {
        let managed = async {
            if std::env::var("SPARROW_MANAGED").as_deref() == Ok("1") {
                managed_stdin().await
            } else {
                std::future::pending().await
            }
        };
        #[cfg(unix)]
        {
            tokio::select! { _ = self.interrupt.recv() => {}, _ = self.terminate.recv() => {}, result = managed => result? }
        }
        #[cfg(not(unix))]
        tokio::select! { result = tokio::signal::ctrl_c() => result?, result = managed => result? }
        Ok(())
    }
}
#[cfg(unix)]
async fn managed_stdin() -> Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // A blocking Tokio stdin reader cannot be interrupted by SIGTERM; use readiness instead.
    let descriptor = unsafe { libc::fcntl(libc::STDIN_FILENO, libc::F_DUPFD_CLOEXEC, 3) };
    anyhow::ensure!(descriptor >= 0, "Cannot duplicate managed stdin");
    let descriptor = unsafe { OwnedFd::from_raw_fd(descriptor) };
    let flags = unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFL) };
    anyhow::ensure!(
        flags >= 0
            && unsafe {
                libc::fcntl(
                    descriptor.as_raw_fd(),
                    libc::F_SETFL,
                    flags | libc::O_NONBLOCK,
                )
            } >= 0,
        "Cannot configure managed stdin"
    );
    let input = tokio::io::unix::AsyncFd::new(descriptor)
        .context("Managed stdin must be a pipe or socket")?;
    let mut bytes = [0u8; 1024];
    loop {
        let mut ready = input.readable().await?;
        let read = ready.try_io(|fd| {
            let count =
                unsafe { libc::read(fd.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
            if count < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(count)
            }
        });
        match read {
            Ok(Ok(0)) => return Ok(()),
            Ok(Ok(_)) | Err(_) => {}
            Ok(Err(error)) => return Err(error.into()),
        }
    }
}
#[cfg(not(unix))]
async fn managed_stdin() -> Result<()> {
    use tokio::io::AsyncReadExt;
    let mut bytes = [0; 1024];
    while tokio::io::stdin().read(&mut bytes).await? != 0 {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn authenticated_http_and_jsonrpc_errors() {
        let home = tempfile::tempdir().unwrap();
        let service = Service::new(home.path().into(), home.path().into()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/rpc", listener.local_addr().unwrap());
        let shutdown = CancellationToken::new();
        let server = tokio::spawn(
            axum::serve(listener, router(service.clone(), "secret"))
                .with_graceful_shutdown(shutdown.clone().cancelled_owned())
                .into_future(),
        );
        let client = reqwest::Client::new();
        assert_eq!(
            client
                .post(&url)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let rpc = |body: Value| client.post(&url).bearer_auth("secret").json(&body);
        let response:Value = rpc(json!({"jsonrpc":"2.0","id":1,"method":"agent.initialize","params":{"protocolVersion":5}})).send().await.unwrap().json().await.unwrap();
        assert_eq!(response["result"]["busy"], false);
        let response: Value = rpc(
            json!({"jsonrpc":"2.0","id":2,"method":"agent.state","params":{"unexpected":true}}),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(response["error"]["code"], -32602);
        assert_eq!(
            rpc(json!({"jsonrpc":"2.0","method":"agent.state"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        let response: Value = rpc(json!([])).send().await.unwrap().json().await.unwrap();
        assert_eq!(response["error"]["code"], -32600);
        let response = client
            .post(&url)
            .bearer_auth("secret")
            .body(vec![b' '; 2 * 1024 * 1024 + 1])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        service.close().await.unwrap();
        shutdown.cancel();
        server.await.unwrap().unwrap();
    }
}
