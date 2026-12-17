use super::super::prompts::{
    PromptTemplate, assign_commands, expand, load, parse, split_arguments, substitute,
};
use serde_json::json;

fn candidate(stem: &str, body: &str) -> (String, PromptTemplate) {
    (stem.into(), parse(body))
}

fn commands(templates: &[PromptTemplate]) -> Vec<&str> {
    templates
        .iter()
        .map(|template| template.command.as_str())
        .collect()
}

async fn write(root: &std::path::Path, relative: &str, text: &str) {
    let path = root.join(relative);
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(path, text).await.unwrap();
}

#[test]
fn frontmatter_supplies_description_and_argument_hint() {
    let template = parse(
        "---\ndescription: Review staged git changes\nargument-hint: \"[focus]\"\nmodel: ignored\n---\nReview the staged changes.\n",
    );
    assert_eq!(template.description, "Review staged git changes");
    assert_eq!(template.argument_hint.as_deref(), Some("[focus]"));
    assert_eq!(template.body, "Review the staged changes.");
    let template = parse("---\r\nargument-hint: <file>\r\n---\r\nbody");
    assert_eq!(template.argument_hint.as_deref(), Some("<file>"));
    assert_eq!(template.body, "body");
}

#[test]
fn description_falls_back_to_the_first_non_empty_body_line() {
    let template = parse("\n\n# Title\n\nBody text.\n");
    assert_eq!(template.description, "# Title");
    assert_eq!(template.argument_hint, None);
    assert_eq!(template.body, "# Title\n\nBody text.");
    let empty = parse("---\nargument-hint: <file>\n---\n");
    assert_eq!(empty.description, "");
    assert_eq!(empty.argument_hint.as_deref(), Some("<file>"));
}

#[test]
fn unterminated_frontmatter_stays_in_the_body() {
    let text = "---\ndescription: half a fence\n";
    let template = parse(text);
    assert_eq!(template.description, "---");
    assert_eq!(template.argument_hint, None);
    assert_eq!(template.body, text.trim());
}

#[test]
fn arguments_follow_shell_like_quoting() {
    assert_eq!(split_arguments(""), Vec::<String>::new());
    assert_eq!(split_arguments("  one\ttwo "), vec!["one", "two"]);
    assert_eq!(
        split_arguments("\"API compatibility\" plain"),
        vec!["API compatibility", "plain"]
    );
    assert_eq!(split_arguments("'single quoted'"), vec!["single quoted"]);
    assert_eq!(
        split_arguments("a\\ b \"esc\\\"aped\""),
        vec!["a b", "esc\"aped"]
    );
    assert_eq!(split_arguments("\"\" x"), vec!["", "x"]);
}

#[test]
fn placeholders_cover_positionals_defaults_and_slices() {
    let args = split_arguments("one \"two words\" three");
    assert_eq!(
        substitute("[$1] [$2] [$3] [$4]", &args),
        "[one] [two words] [three] []"
    );
    assert_eq!(
        substitute("$@ | $ARGUMENTS", &args),
        "one two words three | one two words three"
    );
    assert_eq!(
        substitute("${1:-fallback} ${4:-fallback}", &args),
        "one fallback"
    );
    assert_eq!(substitute("${@:-fallback}", &args), "one two words three");
    assert_eq!(substitute("${@:-fallback}", &[]), "fallback");
    assert_eq!(substitute("${@:2}", &args), "two words three");
    assert_eq!(substitute("${@:2:1}", &args), "two words");
    assert_eq!(substitute("${@:9}", &args), "");
    // Unknown or malformed forms stay literal.
    assert_eq!(
        substitute("$x $ARGUMENTS2 ${nope} ${4:-a:-b}", &args),
        "$x $ARGUMENTS2 ${nope} a:-b"
    );
    assert_eq!(substitute("100$ and ${", &args), "100$ and ${");
}

#[test]
fn duplicate_names_get_numeric_suffixes() {
    let templates = assign_commands(vec![
        candidate("prompt", "first"),
        candidate("prompt", "second"),
        candidate("prompt", "third"),
        candidate("review", "only"),
    ]);
    assert_eq!(
        commands(&templates),
        [
            "/prompt:prompt-1",
            "/prompt:prompt-2",
            "/prompt:prompt-3",
            "/prompt:review"
        ]
    );
}

#[test]
fn generated_names_never_shadow_commands_or_each_other() {
    let templates = assign_commands(vec![
        candidate("new", "reserved"),
        candidate("review", "first"),
        candidate("review", "second"),
        candidate("review-1", "collides"),
    ]);
    assert_eq!(
        commands(&templates),
        [
            "/prompt:new",
            "/prompt:review-1",
            "/prompt:review-2",
            "/prompt:review-1-1"
        ]
    );
}

#[test]
fn invocation_expands_only_at_the_start_of_the_input() {
    let templates = assign_commands(vec![candidate(
        "review",
        "---\nargument-hint: [focus]\n---\nReview the staged changes. Focus on ${1:-correctness}.",
    )]);
    assert_eq!(
        expand(&templates, "/prompt:review"),
        Some("Review the staged changes. Focus on correctness.".into())
    );
    assert_eq!(
        expand(&templates, "/prompt:review concurrency"),
        Some("Review the staged changes. Focus on concurrency.".into())
    );
    assert_eq!(
        expand(&templates, "  /prompt:review \"API compatibility\"  "),
        Some("Review the staged changes. Focus on API compatibility.".into())
    );
    assert_eq!(expand(&templates, "/review"), None);
    assert_eq!(expand(&templates, "please /prompt:review"), None);
    assert_eq!(expand(&templates, "/prompt:reviews"), None);
    assert_eq!(expand(&[], "/prompt:review"), None);
}

#[tokio::test]
async fn templates_load_from_user_and_project_directories_in_order() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write(
        home.path(),
        ".config/sparrow/prompts/review.md",
        "---\ndescription: User review\n---\nuser body",
    )
    .await;
    write(
        home.path(),
        ".config/sparrow/prompts/notes.md",
        "first non-empty line\nnotes body",
    )
    .await;
    write(
        project.path(),
        ".sparrow/prompts/review.md",
        "project review body",
    )
    .await;
    write(
        project.path(),
        ".sparrow/prompts/skipped.txt",
        "not markdown",
    )
    .await;
    write(project.path(), ".sparrow/prompts/nested/deep.md", "ignored").await;
    let templates = load(home.path(), project.path()).await.unwrap();
    assert_eq!(
        commands(&templates),
        ["/prompt:notes", "/prompt:review-1", "/prompt:review-2"]
    );
    assert_eq!(templates[0].description, "first non-empty line");
    assert_eq!(templates[1].description, "User review");
    assert_eq!(templates[1].body, "user body");
    assert_eq!(templates[2].body, "project review body");
    // Missing prompt directories simply contribute nothing.
    let empty_home = tempfile::tempdir().unwrap();
    assert!(
        load(empty_home.path(), empty_home.path())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn template_invocations_expand_and_reload_refreshes_commands() {
    let (home, service, _mock, server) = super::fixture("plain", json!({"*":"allow"})).await;
    let prompts = home.path().join(".config/sparrow/prompts");
    tokio::fs::create_dir_all(&prompts).await.unwrap();
    tokio::fs::write(
        prompts.join("review.md"),
        "---\ndescription: Review staged git changes\nargument-hint: \"[focus]\"\n---\nReview the staged changes. Focus on ${1:-correctness}.\n",
    )
    .await
    .unwrap();
    service.call("agent.reload", json!({})).await.unwrap();
    let state = super::state(&service).await;
    assert_eq!(state.prompts.len(), 1);
    assert_eq!(state.prompts[0].name, "/prompt:review");
    assert_eq!(state.prompts[0].description, "Review staged git changes");
    assert_eq!(state.prompts[0].argument_hint.as_deref(), Some("[focus]"));
    service
        .call("agent.prompt", json!({"text":"/prompt:review concurrency"}))
        .await
        .unwrap();
    super::wait_idle(&service).await;
    let state = super::state(&service).await;
    assert_eq!(state.error, None);
    // The transcript keeps the typed command while the model sees the template.
    assert_eq!(state.items[0].text, "/prompt:review concurrency");
    let saved = super::super::session::Store::new(home.path(), home.path())
        .load(None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        saved.messages[0].text,
        "Review the staged changes. Focus on concurrency."
    );
    assert_eq!(
        saved.messages[0].display_text.as_deref(),
        Some("/prompt:review concurrency")
    );
    service.close().await.unwrap();
    server.abort();
}
