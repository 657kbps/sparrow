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
