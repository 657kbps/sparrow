//! An abrupt executable exit must not lose a completed tool or replay its effects.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

struct Core {
    child: Child,
    ready: Value,
}

impl Core {
    fn start(home: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_sparrow"))
            .arg("--rpc")
            .env("HOME", home)
            .env("SPARROW_LOG_DIR", home.join("logs"))
            .env("SPARROW_MANAGED", "1")
            .env_remove("SPARROW_RPC_TOKEN")
            .current_dir(home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        Self {
            child,
            ready: serde_json::from_str(&line).unwrap(),
        }
    }

    async fn call(&self, method: &str, params: Value) -> Value {
        let response: Value = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap()
            .post(format!("http://127.0.0.1:{}/rpc", self.ready["port"]))
            .bearer_auth(self.ready["token"].as_str().unwrap())
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }

    async fn stop(&mut self) {
        self.child.stdin.take();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    assert!(status.success());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn completed_tools_survive_abrupt_exit_without_replay_on_resume() {
    let home = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let app = axum::Router::new().route(
        "/chat/completions",
        axum::routing::post(move || {
            let count = count.clone();
            async move {
                if count.fetch_add(1, Ordering::SeqCst) > 0 {
                    // Keep the turn open: kill must bypass all normal finalization saves.
                    return std::future::pending::<([(&str, &str); 1], String)>().await;
                }
                let call = json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,
                    "id":"effect-call","type":"function","function":{"name":"bash","arguments":"{\"command\":\"printf x >> effects.txt\"}"}
                }]}}]});
                let finish = json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]});
                ([("content-type", "text/event-stream")], format!("data: {call}\n\ndata: {finish}\n\ndata: [DONE]\n\n"))
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let config = home.path().join(".config/sparrow");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("config.json"),
        serde_json::to_vec(&json!({
            "defaultProvider":"test","defaultModel":"test","permission":{"*":"allow"},
            "compaction":{"enabled":false}
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(config.join("models.json"), serde_json::to_vec(&json!({
        "providers":{"test":{"api":"openai-completions","baseUrl":format!("http://{address}"),
            "models":[{"id":"test","name":"test","reasoning":false,"contextWindow":100000,"maxTokens":10000}]}}
    })).unwrap()).unwrap();

    let mut core = Core::start(home.path());
    core.call("agent.initialize", json!({"protocolVersion":5}))
        .await;
    let prompted = core
        .call("agent.prompt", json!({"text":"record an effect"}))
        .await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while requests.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(home.path().join("effects.txt")).unwrap(),
        "x"
    );
    core.child.kill().unwrap();
    assert!(!core.child.wait().unwrap().success());

    use sha2::{Digest, Sha256};
    let cwd = std::fs::canonicalize(home.path()).unwrap();
    let hash = format!("{:x}", Sha256::digest(cwd.to_string_lossy().as_bytes()));
    let path = home
        .path()
        .join(".local/share/sparrow/sessions")
        .join(&hash[..24])
        .join(format!("{}.json", prompted["sessionId"].as_str().unwrap()));
    let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved["messages"].as_array().unwrap().len(), 3);
    assert_eq!(saved["messages"][0]["text"], "record an effect");
    assert_eq!(saved["messages"][1]["calls"][0]["id"], "effect-call");
    assert_eq!(saved["messages"][2]["tool_call_id"], "effect-call");
    assert!(saved["messages"][2]["finished_at"].is_number());
    assert_eq!(saved["messages"][2]["is_error"], false);

    let mut resumed = Core::start(home.path());
    let restored = resumed
        .call(
            "agent.initialize",
            json!({"protocolVersion":5,"resume":true}),
        )
        .await;
    assert_eq!(restored["sessionId"], prompted["sessionId"]);
    assert_eq!(restored["busy"], false);
    assert!(
        restored["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["kind"] == "toolCall" && item["status"] == "success" })
    );
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(
        std::fs::read_to_string(home.path().join("effects.txt")).unwrap(),
        "x"
    );
    resumed.stop().await;
    server.abort();
    let _ = server.await;
}
