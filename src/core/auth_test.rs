use super::*;
use rig_http::test_utils::{MockHttpResponse, RecordingHttpClient, SequencedHttpClient};

fn jwt(exp: u64) -> String {
    jwt_for(exp, "test-account")
}
fn jwt_for(exp: u64, account: &str) -> String {
    use base64::Engine;
    format!("header.{}.signature", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&serde_json::json!({"exp":exp,"https://api.openai.com/auth":{"chatgpt_account_id":account}})).unwrap()))
}
fn cache(path: &Path, token: &str, expires: u64) {
    std::fs::write(path, serde_json::to_vec(&serde_json::json!({"access_token":token,"refresh_token":"old-private-refresh","expires_at":expires,"account_id":"test-account"})).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[tokio::test]
async fn refresh_cannot_silently_replace_the_account() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("oauth.json");
    cache(&path, &jwt(0), 0);
    let before = std::fs::read(&path).unwrap();
    let http = RecordingHttpClient::new(serde_json::json!({"access_token":jwt_for(crate::core::session::now() / 1000 + 3600, "other-account"),"refresh_token":"new-refresh"}).to_string());
    let result = authenticate(&http, &path, DeviceCodeHandler::default(), false).await;
    assert!(
        result
            .err()
            .unwrap()
            .to_string()
            .contains("account changed")
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[tokio::test]
async fn concurrent_refresh_is_serialized_and_committed_privately() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("oauth.json");
    cache(&path, &jwt(0), 0);
    let token = jwt(crate::core::session::now() / 1000 + 3600);
    let http = RecordingHttpClient::new(
        serde_json::json!({"access_token":token,"refresh_token":"rotated-private-refresh"})
            .to_string(),
    );
    let (first, second) = tokio::join!(
        authenticate(&http, &path, DeviceCodeHandler::default(), false),
        authenticate(&http, &path, DeviceCodeHandler::default(), false)
    );
    assert_eq!(first.unwrap().access, token);
    assert_eq!(second.unwrap().access, token);
    assert_eq!(http.requests().len(), 1);
    assert_eq!(
        document(&path).unwrap()["refresh_token"],
        "rotated-private-refresh"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[tokio::test]
async fn refresh_failure_neither_leaks_body_nor_damages_cache() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("oauth.json");
    cache(&path, &jwt(0), 0);
    let original = std::fs::read(&path).unwrap();
    let http = RecordingHttpClient::with_error_response(
        axum::http::StatusCode::BAD_REQUEST,
        r#"{"error":"invalid_grant","error_description":"old-private-refresh"}"#,
    );
    let error = authenticate(&http, &path, DeviceCodeHandler::default(), false)
        .await
        .err()
        .unwrap();
    assert!(!format!("{error:#}").contains("old-private-refresh"));
    assert_eq!(std::fs::read(path).unwrap(), original);
    assert_eq!(http.requests().len(), 1); // No device-code fallback in generation.
}

#[tokio::test]
async fn device_login_uses_rig_and_sparrow_receives_only_ui_prompt() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("oauth.json");
    let token = jwt(crate::core::session::now() / 1000 + 3600);
    let http = SequencedHttpClient::new([
        MockHttpResponse::success(
            r#"{"device_auth_id":"device-id","user_code":"ABCD-EFGH","interval":1}"#,
        ),
        MockHttpResponse::success(r#"{"authorization_code":"code","code_verifier":"verifier"}"#),
        MockHttpResponse::success(
            serde_json::json!({"access_token":token,"refresh_token":"refresh"}).to_string(),
        ),
    ]);
    let (sender, mut receiver) = mpsc::channel(1);
    let handler = DeviceCodeHandler::new(move |prompt| {
        sender.try_send(prompt).unwrap();
    });
    assert_eq!(
        authenticate(&http, &path, handler, true)
            .await
            .unwrap()
            .access,
        token
    );
    assert_eq!(receiver.recv().await.unwrap().user_code, "ABCD-EFGH");
    assert_eq!(http.requests().len(), 3);
    assert_eq!(stored(&path).unwrap().account_id, "test-account");
}

#[tokio::test]
async fn explicit_login_always_starts_device_flow_and_replaces_different_account() {
    for expired in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("oauth.json");
        let exp = if expired {
            0
        } else {
            crate::core::session::now() / 1000 + 3600
        };
        cache(&path, &jwt(exp), exp);
        let before_bytes = std::fs::read(&path).unwrap();

        let new_token = jwt_for(crate::core::session::now() / 1000 + 7200, "new-account");
        let http = SequencedHttpClient::new([
            MockHttpResponse::success(
                r#"{"device_auth_id":"device-id","user_code":"CODE-1234","interval":1}"#,
            ),
            MockHttpResponse::success(
                r#"{"authorization_code":"code","code_verifier":"verifier"}"#,
            ),
            MockHttpResponse::success(
                serde_json::json!({"access_token":new_token,"refresh_token":"new-refresh"})
                    .to_string(),
            ),
        ]);

        let (sender, mut receiver) = mpsc::channel(1);
        let path_clone = path.clone();
        let before_clone = before_bytes.clone();
        let handler = DeviceCodeHandler::new(move |prompt| {
            // Real cache remains byte-for-byte intact when prompt callback is triggered
            assert_eq!(std::fs::read(&path_clone).unwrap(), before_clone);
            sender.try_send(prompt).unwrap();
        });

        let cred = authenticate(&http, &path, handler, true).await.unwrap();
        assert_eq!(cred.access, new_token);
        assert_eq!(cred.account_id, "new-account");
        assert_eq!(receiver.recv().await.unwrap().user_code, "CODE-1234");
        assert_eq!(http.requests().len(), 3);
        let doc = document(&path).unwrap();
        assert_eq!(doc["access_token"], new_token);
        assert_eq!(doc["refresh_token"], "new-refresh");
        assert_eq!(doc["account_id"], "new-account");
    }
}

#[tokio::test]
async fn login_failure_after_prompt_leaves_cache_intact_and_cleans_up_staging() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("oauth.json");
    let exp = crate::core::session::now() / 1000 + 3600;
    cache(&path, &jwt(exp), exp);
    let original = std::fs::read(&path).unwrap();

    let http = SequencedHttpClient::new([
        MockHttpResponse::success(
            r#"{"device_auth_id":"device-id","user_code":"FAIL-1234","interval":1}"#,
        ),
        MockHttpResponse::error_with_headers(
            axum::http::StatusCode::BAD_REQUEST,
            "authorization rejected",
            axum::http::HeaderMap::new(),
        ),
    ]);

    let (sender, mut receiver) = mpsc::channel(1);
    let handler = DeviceCodeHandler::new(move |prompt| {
        sender.try_send(prompt).unwrap();
    });

    let result = authenticate(&http, &path, handler, true).await;
    assert!(result.is_err());
    assert_eq!(receiver.recv().await.unwrap().user_code, "FAIL-1234");
    assert_eq!(std::fs::read(&path).unwrap(), original);

    let mut entries: Vec<_> = std::fs::read_dir(home.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, ["oauth.json", "oauth.lock"]);
}

#[tokio::test]
async fn cancellation_during_device_polling_leaves_cache_intact() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("oauth.json");
    let exp = crate::core::session::now() / 1000 + 3600;
    cache(&path, &jwt(exp), exp);
    let original = std::fs::read(&path).unwrap();

    let http = SequencedHttpClient::new([
        MockHttpResponse::success(
            r#"{"device_auth_id":"device-id","user_code":"DROP-1234","interval":60}"#,
        ),
        MockHttpResponse::error_with_headers(
            axum::http::StatusCode::FORBIDDEN,
            "authorization pending",
            axum::http::HeaderMap::new(),
        ),
    ]);

    let (sender, mut receiver) = mpsc::channel(1);
    let handler = DeviceCodeHandler::new(move |prompt| {
        sender.try_send(prompt).unwrap();
    });

    {
        let mut auth_fut = Box::pin(authenticate(&http, &path, handler, true));
        tokio::select! {
            prompt = receiver.recv() => {
                assert_eq!(prompt.unwrap().user_code, "DROP-1234");
                drop(auth_fut);
            }
            res = &mut auth_fut => {
                panic!("authenticate should not complete before prompt: {:?}", res.is_ok());
            }
        }
    }

    assert_eq!(std::fs::read(&path).unwrap(), original);

    let mut entries: Vec<_> = std::fs::read_dir(home.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, ["oauth.json", "oauth.lock"]);
}

#[tokio::test]
async fn ordinary_generation_never_starts_interactive_login() {
    let home = tempfile::tempdir().unwrap();
    let error = resolve(&reqwest::Client::new(), &path(home.path()))
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("authentication failed"));
    assert!(!path(home.path()).exists());
}

#[test]
fn legacy_credentials_are_rejected_without_overwriting() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("auth.json");
    std::fs::write(
        &file,
        b"{\"openai-codex\":{\"access\":\"private-old-token\"}}",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let original = std::fs::read(&file).unwrap();
    let error = stored(&file).err().unwrap().to_string();
    assert!(error.contains("Legacy"));
    assert!(!error.contains("private-old-token"));
    assert_eq!(original, std::fs::read(&file).unwrap());
}

#[cfg(unix)]
#[test]
fn insecure_cache_and_symlinks_are_rejected() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("auth.json");
    std::fs::write(&file, b"{}").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(document(&file).unwrap_err().to_string().contains("private"));
    let link = directory.path().join("link.json");
    symlink(&file, &link).unwrap();
    assert!(document(&link).unwrap_err().to_string().contains("symlink"));
}
