use super::*;
use std::path::Path;

async fn write(root: &Path, relative: &str, text: &str) {
    let path = root.join(relative);
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(path, text).await.unwrap();
}

/// Skills join the system prompt as a catalog, expand through `/skill:<name>`,
/// and survive the reload that discovers them.
#[tokio::test]
async fn skill_catalog_commands_and_expansion_reach_the_model() {
    let (home, service, mock, server) = fixture("plain", json!({"*":"allow"})).await;
    write(
        home.path(),
        ".config/sparrow/skills/pdf-tools/SKILL.md",
        "---\nname: pdf-tools\ndescription: >-\n  Extract PDF text.\n  Use when handling PDFs.\nmetadata:\n  name: package-name\n---\n# PDF tools\n\nRun scripts/extract.sh.\n",
    )
    .await;
    write(
        home.path(),
        ".config/sparrow/skills/internal/SKILL.md",
        "---\nname: internal\ndescription: Explicitly loaded only.\ndisable-model-invocation: true # explicit use only\n---\nInternal body.\n",
    )
    .await;
    service.call("agent.reload", json!({})).await.unwrap();

    let initial = state(&service).await;
    let commands: Vec<&str> = initial
        .skills
        .iter()
        .map(|skill| skill.name.as_str())
        .collect();
    assert_eq!(commands.len(), 2, "{commands:?}");
    assert!(commands.contains(&"/skill:pdf-tools"), "{commands:?}");
    assert!(commands.contains(&"/skill:internal"), "{commands:?}");

    prompt_and_wait(&service, "/skill:pdf-tools extract report.pdf").await;
    let body = mock.requests.lock().await[0].clone();
    let transcript = serde_json::to_string(&body["messages"]).unwrap();
    // The catalog is progressive disclosure; only descriptions reach the prompt.
    assert!(transcript.contains("<available_skills>"), "{transcript}");
    assert!(
        transcript.contains("Extract PDF text. Use when handling PDFs."),
        "{transcript}"
    );
    // JSON escapes native separators; producers can also retain forward slashes
    // inside joined path components, so normalize both spellings for this check.
    let locations = transcript.replace(r"\\", "/");
    assert!(
        locations.contains(".config/sparrow/skills/pdf-tools/SKILL.md"),
        "{transcript}"
    );
    // The hidden skill is reachable only through its explicit command.
    assert!(
        !transcript.contains("Explicitly loaded only."),
        "{transcript}"
    );
    // The command loads the instructions and appends the request.
    assert!(
        transcript.contains("# PDF tools\\n\\nRun scripts/extract.sh."),
        "{transcript}"
    );
    assert!(
        transcript.contains("User: extract report.pdf"),
        "{transcript}"
    );
    let finished = state(&service).await;
    assert!(
        finished
            .items
            .iter()
            .any(|item| item.text == "/skill:pdf-tools extract report.pdf"),
        "{:?}",
        finished.items
    );

    // An unknown skill never ends the turn: the model is told the skill is
    // missing and keeps the request that followed the command.
    prompt_and_wait(&service, "/skill:missing finish the report").await;
    let body = mock.requests.lock().await[1].clone();
    let transcript = serde_json::to_string(&body["messages"]).unwrap();
    assert!(
        transcript.contains("The skill \\\"missing\\\" is not installed"),
        "{transcript}"
    );
    assert!(
        transcript.contains("Installed skills: internal, pdf-tools"),
        "{transcript}"
    );
    assert!(
        transcript.contains("User: finish the report"),
        "{transcript}"
    );
    let continued = state(&service).await;
    assert_eq!(continued.error, None);
    assert!(
        continued
            .items
            .iter()
            .any(|item| item.text == "/skill:missing finish the report"),
        "{:?}",
        continued.items
    );

    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn reloading_skills_mid_session_appends_user_deltas_and_preserves_prefix() {
    let (home, service, mock, server) = fixture("plain", json!({"*":"allow"})).await;
    write(
        home.path(),
        ".config/sparrow/skills/alpha/SKILL.md",
        "---\nname: alpha\ndescription: Initial alpha.\n---\nAlpha body.\n",
    )
    .await;
    service.call("agent.reload", json!({})).await.unwrap();
    prompt_and_wait(&service, "first turn").await;

    let first_messages = mock.requests.lock().await[0]["messages"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        !message_text(&first_messages[0]["content"]).contains("<available_skills>"),
        "system prompt must not include skills"
    );
    assert!(
        message_text(&first_messages[1]["content"]).starts_with("## Available skills\n\n")
            && message_text(&first_messages[1]["content"]).contains("Initial alpha.")
    );

    // Update alpha and add beta mid-session, then reload.
    write(
        home.path(),
        ".config/sparrow/skills/alpha/SKILL.md",
        "---\nname: alpha\ndescription: Updated alpha.\n---\nAlpha body.\n",
    )
    .await;
    write(
        home.path(),
        ".config/sparrow/skills/beta/SKILL.md",
        "---\nname: beta\ndescription: Added beta.\n---\nBeta body.\n",
    )
    .await;
    service.call("agent.reload", json!({})).await.unwrap();
    prompt_and_wait(&service, "second turn").await;

    let second_messages = mock.requests.lock().await[1]["messages"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        second_messages[..first_messages.len()],
        first_messages[..],
        "skill reload must keep the system prompt and prior prefix byte-identical"
    );
    let second_tail = second_messages[first_messages.len()..]
        .iter()
        .map(|message| message_text(&message["content"]))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        second_tail.contains("[Available skills changed]"),
        "{second_tail}"
    );
    assert!(
        second_tail.contains("updateSkill: alpha — Updated alpha."),
        "{second_tail}"
    );
    assert!(
        second_tail.contains("addSkill: beta — Added beta."),
        "{second_tail}"
    );

    // Remove alpha mid-session, reload, and verify rewind keeps live skills.
    tokio::fs::remove_dir_all(home.path().join(".config/sparrow/skills/alpha"))
        .await
        .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    prompt_and_wait(&service, "third turn").await;

    let third_messages = mock.requests.lock().await[2]["messages"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(third_messages[0], first_messages[0]);
    let third_tail = third_messages[second_messages.len()..]
        .iter()
        .map(|message| message_text(&message["content"]))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(third_tail.contains("removeSkill: alpha"), "{third_tail}");

    service.close().await.unwrap();
    server.abort();
    let _ = server.await;
}
