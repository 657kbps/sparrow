use super::*;
use axum::{Router, http::HeaderMap, routing::post};

// Abort the listener even if an assertion fails.
struct Server(tokio::task::JoinHandle<()>);
impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn request(session: Option<&str>) -> Request<()> {
    let mut builder = Request::builder();
    if let Some(session) = session {
        builder = builder.header("session_id", session);
    }
    builder.body(()).unwrap()
}

#[test]
fn a_pinned_session_replaces_all_codex_identity_headers() {
    let mut outbound = request(Some("rotating"));
    outbound
        .headers_mut()
        .insert("session-id", HeaderValue::from_static("old-session"));
    outbound.headers_mut().insert(
        "x-client-request-id",
        HeaderValue::from_static("old-request"),
    );
    pin_session(&mut outbound, Some(&HeaderValue::from_static("session-1")));
    for name in ["session_id", "session-id", "x-client-request-id"] {
        assert_eq!(outbound.headers()[name], "session-1");
    }
}

#[test]
fn a_pinned_session_adds_nothing_to_a_dialect_that_sends_no_header() {
    let mut outbound = request(None);
    pin_session(&mut outbound, Some(&HeaderValue::from_static("session-1")));
    for name in ["session_id", "session-id", "x-client-request-id"] {
        assert!(!outbound.headers().contains_key(name));
    }
}

#[test]
fn without_a_pinned_session_rigs_own_header_survives() {
    let mut outbound = request(Some("rotating"));
    pin_session(&mut outbound, None);
    assert_eq!(outbound.headers()["session_id"], "rotating");
    assert!(!outbound.headers().contains_key("session-id"));
    assert!(!outbound.headers().contains_key("x-client-request-id"));
}

#[tokio::test]
async fn unary_requests_send_the_pinned_header_and_preserve_body_and_other_headers() {
    let app = Router::new().route(
        "/",
        post(|headers: HeaderMap, body: String| async move {
            assert_eq!(headers["authorization"], "Bearer test-token");
            assert_eq!(body, "original body");
            for name in ["session_id", "session-id", "x-client-request-id"] {
                assert_eq!(headers[name], "session-1");
            }
            headers["session_id"].to_str().unwrap().to_owned()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let _server = Server(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    }));
    let client = TimedClient::new(
        reqwest::Client::new(),
        Timeouts {
            response: Duration::from_secs(2),
            idle: Some(Duration::from_secs(2)),
        },
    )
    .with_session(Some("session-1"));
    for rotating in ["random-1", "random-2"] {
        let outbound = Request::builder()
            .method("POST")
            .uri(&url)
            .header("session_id", rotating)
            .header("session-id", rotating)
            .header("x-client-request-id", rotating)
            .header("authorization", "Bearer test-token")
            .body("original body")
            .unwrap();
        let response = client.send::<_, Bytes>(outbound).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.into_body().await.unwrap(), "session-1");
    }
}
