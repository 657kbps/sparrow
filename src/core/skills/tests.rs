use super::*;
use std::path::Path;

fn write(root: &Path, relative: &str, text: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn skill_file(name: &str, description: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n{body}\n")
}

fn names(discovery: &Discovery) -> Vec<&str> {
    discovery
        .entries
        .iter()
        .map(|skill| skill.name.as_str())
        .collect()
}

/// Bound the ancestor walk so a hostile or stray `.agents/skills` above the
/// fixture cannot leak into exact assertions.
fn repository(root: &Path) {
    std::fs::create_dir_all(root.join(".git")).unwrap();
}

#[tokio::test]
async fn skill_directories_are_discovered_recursively() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    repository(project.path());
    write(
        home.path(),
        ".config/sparrow/skills/pdf-tools/SKILL.md",
        &skill_file(
            "pdf-tools",
            "Extract text from PDFs. Use when handling PDFs.",
            "# PDF tools\n\nRead references/formats.md first.\n",
        ),
    );
    // Bundled resources stay resources even when they carry skill frontmatter.
    write(
        home.path(),
        ".config/sparrow/skills/pdf-tools/references/formats.md",
        &skill_file("formats", "Not a skill.", "Formats."),
    );
    write(
        home.path(),
        ".config/sparrow/skills/pdf-tools/scripts/extract.sh",
        "echo extracted",
    );
    write(
        home.path(),
        ".config/sparrow/skills/group/nested/SKILL.md",
        &skill_file("nested", "A nested skill.", "Nested."),
    );

    let discovery = load(home.path(), project.path()).await;
    // Depth-first in sorted order: the nested group comes before pdf-tools.
    assert_eq!(names(&discovery), ["nested", "pdf-tools"]);
    assert!(discovery.warnings.is_empty(), "{:?}", discovery.warnings);
    let skill = discovery
        .entries
        .iter()
        .find(|skill| skill.name == "pdf-tools")
        .unwrap();
    assert_eq!(
        skill.description,
        "Extract text from PDFs. Use when handling PDFs."
    );
    assert_eq!(
        skill.body,
        "# PDF tools\n\nRead references/formats.md first."
    );
    assert_eq!(
        skill.location,
        home.path()
            .join(".config/sparrow/skills/pdf-tools/SKILL.md")
    );
    assert_eq!(
        skill.directory(),
        home.path().join(".config/sparrow/skills/pdf-tools")
    );
}

#[tokio::test]
async fn root_markdown_skills_follow_each_location_policy() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    repository(project.path());
    // Sparrow directories treat declared root Markdown files as skills.
    write(
        home.path(),
        ".config/sparrow/skills/review.md",
        &skill_file("review", "Review code. Use when reviewing.", "Review."),
    );
    write(
        project.path(),
        ".sparrow/skills/extra.md",
        &skill_file("extra", "Extra help.", "Extra."),
    );
    // .agents/skills keeps notes at its root and skills in grouping folders.
    write(
        home.path(),
        ".agents/skills/README.md",
        &skill_file("readme", "Looks like a skill at the root.", "Ignored."),
    );
    write(
        project.path(),
        ".agents/skills/office/word.md",
        &skill_file("word", "Write documents. Use for docx.", "Word."),
    );
    write(project.path(), ".agents/skills/notes.md", "Just notes.\n");

    let discovery = load(home.path(), project.path()).await;
    assert_eq!(names(&discovery), ["review", "extra", "word"]);
    assert!(discovery.warnings.is_empty(), "{:?}", discovery.warnings);
}

#[tokio::test]
async fn root_markdown_skills_load_in_sorted_order_and_keep_the_first() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    repository(project.path());
    write(
        project.path(),
        ".sparrow/skills/zeta.md",
        &skill_file("zeta", "Zeta.", "Body."),
    );
    write(
        project.path(),
        ".sparrow/skills/alpha.md",
        &skill_file("alpha", "Alpha.", "Body."),
    );
    // Declaring an already known name never replaces the first declaration.
    write(
        project.path(),
        ".sparrow/skills/beta.md",
        &skill_file("alpha", "Duplicate alpha.", "Body."),
    );

    let discovery = load(home.path(), project.path()).await;
    assert_eq!(names(&discovery), ["alpha", "zeta"]);
    assert_eq!(discovery.entries[0].description, "Alpha.");
    assert_eq!(discovery.warnings.len(), 1, "{:?}", discovery.warnings);
    assert!(
        discovery.warnings[0].contains("beta.md") && discovery.warnings[0].contains("alpha"),
        "{:?}",
        discovery.warnings
    );
}

#[tokio::test]
async fn malformed_skill_files_warn_while_undeclared_markdown_stays_silent() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    repository(project.path());
    write(
        home.path(),
        ".config/sparrow/skills/broken/SKILL.md",
        "# No frontmatter\n",
    );
    write(
        home.path(),
        ".config/sparrow/skills/empty/SKILL.md",
        "---\nname: empty\n---\nBody.\n",
    );
    write(
        project.path(),
        ".sparrow/skills/notes.md",
        "Ordinary markdown without frontmatter.\n",
    );

    let discovery = load(home.path(), project.path()).await;
    assert!(discovery.entries.is_empty(), "{:?}", discovery.entries);
    assert!(
        discovery.warnings.iter().any(|warning| warning
            .replace('\\', "/")
            .contains("broken/SKILL.md")
            && warning.contains("frontmatter")),
        "{:?}",
        discovery.warnings
    );
    assert!(
        discovery.warnings.iter().any(|warning| warning
            .replace('\\', "/")
            .contains("empty/SKILL.md")
            && warning.contains("description")),
        "{:?}",
        discovery.warnings
    );
    assert_eq!(discovery.warnings.len(), 2, "{:?}", discovery.warnings);
}

#[tokio::test]
async fn lenient_rules_warn_but_load_and_missing_names_fall_back() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    repository(project.path());
    write(
        home.path(),
        ".config/sparrow/skills/pdf-tools/SKILL.md",
        "---\ndescription: Extract PDF text.\n---\nBody.\n",
    );
    write(
        home.path(),
        ".config/sparrow/skills/odd/SKILL.md",
        &skill_file("pdf--tools", "Odd name.", "Body."),
    );
    write(
        home.path(),
        ".config/sparrow/skills/long/SKILL.md",
        &skill_file("long", &"x".repeat(1025), "Body."),
    );

    let discovery = load(home.path(), project.path()).await;
    assert_eq!(names(&discovery), ["long", "pdf--tools", "pdf-tools"]);
    let warnings = discovery.warnings.join("\n");
    assert!(
        warnings.contains("missing name; using \"pdf-tools\""),
        "{warnings}"
    );
    assert!(warnings.contains("consecutive hyphens"), "{warnings}");
    assert!(warnings.contains("exceeds 1024 characters"), "{warnings}");
}

#[tokio::test]
async fn name_collisions_keep_the_first_discovered_skill() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    repository(project.path());
    write(
        home.path(),
        ".config/sparrow/skills/shared/SKILL.md",
        &skill_file("shared", "From the user.", "User body."),
    );
    write(
        project.path(),
        ".sparrow/skills/shared/SKILL.md",
        &skill_file("shared", "From the project.", "Project body."),
    );

    let discovery = load(home.path(), project.path()).await;
    assert_eq!(names(&discovery), ["shared"]);
    assert_eq!(discovery.entries[0].description, "From the user.");
    assert!(
        discovery
            .warnings
            .iter()
            .any(|warning| warning.contains("already defined") && warning.contains("shared")),
        "{:?}",
        discovery.warnings
    );
}

#[tokio::test]
async fn project_agent_skills_stop_at_the_git_root() {
    let home = tempfile::tempdir().unwrap();
    let outer = tempfile::tempdir().unwrap();
    let repo = outer.path().join("repo");
    repository(&repo);
    write(
        home.path(),
        ".agents/skills/from-home/SKILL.md",
        &skill_file("from-home", "User scope.", "Body."),
    );
    write(
        outer.path(),
        ".agents/skills/above-root/SKILL.md",
        &skill_file("above-root", "Outside the repository.", "Body."),
    );
    write(
        &repo,
        ".agents/skills/in-repo/SKILL.md",
        &skill_file("in-repo", "Repository root.", "Body."),
    );
    write(
        &repo.join("sub"),
        ".agents/skills/in-sub/SKILL.md",
        &skill_file("in-sub", "Nested directory.", "Body."),
    );

    let discovery = load(home.path(), &repo.join("sub")).await;
    assert_eq!(names(&discovery), ["from-home", "in-sub", "in-repo"]);
    assert!(discovery.warnings.is_empty(), "{:?}", discovery.warnings);
}

#[tokio::test]
async fn a_location_the_project_walk_reaches_is_scanned_once() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    // Bounding the walk at home keeps it reaching the user scope, which the
    // first pass already scanned and which must not be read a second time.
    repository(home.path());
    write(
        home.path(),
        ".agents/skills/shared/SKILL.md",
        &skill_file("shared", "User scope.", "Body."),
    );

    let discovery = load(home.path(), &project).await;
    assert_eq!(names(&discovery), ["shared"]);
    assert!(discovery.warnings.is_empty(), "{:?}", discovery.warnings);
}

#[test]
fn catalog_advertises_model_invocable_skills_with_locations() {
    let discovery = Discovery {
        entries: vec![
            Skill {
                name: "pdf-tools".into(),
                description: "Extract PDF text & tables.".into(),
                location: PathBuf::from("/skills/pdf-tools/SKILL.md"),
                body: "Body.".into(),
                disable_model_invocation: false,
            },
            Skill {
                name: "internal".into(),
                description: "Explicitly loaded only.".into(),
                location: PathBuf::from("/skills/internal/SKILL.md"),
                body: "Body.".into(),
                disable_model_invocation: true,
            },
        ],
        warnings: vec![],
    };
    let catalog = discovery.catalog();
    assert!(catalog.starts_with("## Available skills\n\n"), "{catalog}");
    assert!(catalog.contains("<available_skills>"), "{catalog}");
    assert!(
        catalog.contains(
            "    <name>pdf-tools</name>\n    <description>Extract PDF text &amp; tables.</description>\n    <location>/skills/pdf-tools/SKILL.md</location>"
        ),
        "{catalog}"
    );
    assert!(!catalog.contains("internal"), "{catalog}");
    assert!(catalog.ends_with("</available_skills>"), "{catalog}");

    // No skills, or only skills the model may not invoke: omit the section.
    assert_eq!(Discovery::default().catalog(), "");
    let hidden = Discovery {
        entries: vec![discovery.entries[1].clone()],
        warnings: vec![],
    };
    assert_eq!(hidden.catalog(), "");
}

#[test]
fn skill_commands_expand_with_the_body_and_a_user_request() {
    let discovery = Discovery {
        entries: vec![Skill {
            name: "pdf-tools".into(),
            description: "Extract PDF text.".into(),
            location: PathBuf::from("/skills/pdf-tools/SKILL.md"),
            body: "# PDF tools\n\nRun scripts/extract.sh.".into(),
            disable_model_invocation: true,
        }],
        warnings: vec![],
    };
    let expanded = discovery
        .expand("/skill:pdf-tools extract report.pdf")
        .unwrap();
    assert!(
        expanded.contains("# PDF tools\n\nRun scripts/extract.sh."),
        "{expanded}"
    );
    assert!(
        expanded.contains("Skill directory: /skills/pdf-tools"),
        "{expanded}"
    );
    assert!(expanded.ends_with("User: extract report.pdf"), "{expanded}");

    let expanded = discovery.expand("/skill:pdf-tools").unwrap();
    assert!(!expanded.contains("User:"), "{expanded}");

    // Hidden skills are still reachable through their explicit command.
    assert!(discovery.expand("/skill:pdf-tools").is_some());
    // A name nobody installed reaches the model as a missing skill instead of
    // failing the turn, and the request after it survives.
    let missing = discovery
        .expand("/skill:missing extract report.pdf")
        .unwrap();
    assert!(
        missing.contains("\"missing\" is not installed"),
        "{missing}"
    );
    assert!(missing.contains("Installed skills: pdf-tools"), "{missing}");
    assert!(missing.contains("Continue the request"), "{missing}");
    assert!(missing.ends_with("User: extract report.pdf"), "{missing}");
    let unnamed = discovery.expand("/skill:").unwrap();
    assert!(unnamed.contains("needs a skill name"), "{unnamed}");
    assert!(unnamed.contains("Installed skills: pdf-tools"), "{unnamed}");
    assert_eq!(
        Discovery::default().expand("/skill:missing").unwrap(),
        "The skill \"missing\" is not installed, so its instructions were not loaded. Installed skills: none. Continue the request without it."
    );
    assert_eq!(discovery.expand("hello"), None);
    assert_eq!(discovery.expand("/skill-helper"), None);
}

#[test]
fn loaded_skills_are_labelled_by_their_directory() {
    assert_eq!(
        loaded_skill("/home/u/.agents/skills/pdf-tools/SKILL.md"),
        Some("pdf-tools")
    );
    assert_eq!(
        loaded_skill(".sparrow/skills/pdf-tools/SKILL.md"),
        Some("pdf-tools")
    );
    assert_eq!(
        loaded_skill("/skills/pdf-tools/references/formats.md"),
        None
    );
    assert_eq!(loaded_skill("/skills/pdf-tools/SKILL.markdown"), None);
    assert_eq!(loaded_skill("SKILL.md"), None);
    assert_eq!(loaded_skill(""), None);
}

#[tokio::test]
async fn frontmatter_accepts_quotes_crlf_and_ignores_unknown_fields() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    repository(project.path());
    write(
        home.path(),
        ".config/sparrow/skills/quoted/SKILL.md",
        "---\r\nname: \"quoted\"\r\ndescription: \"Use when: it matters.\"\r\ndisable-model-invocation: true\r\nlicense: MIT\r\nmetadata:\r\n  author: someone\r\n---\r\nBody.\r\n",
    );

    let discovery = load(home.path(), project.path()).await;
    assert_eq!(names(&discovery), ["quoted"]);
    let skill = &discovery.entries[0];
    assert_eq!(skill.description, "Use when: it matters.");
    assert!(skill.disable_model_invocation);
    assert_eq!(skill.body, "Body.");
    assert!(discovery.catalog().is_empty());
    assert!(
        discovery
            .expand("/skill:quoted now")
            .unwrap()
            .ends_with("User: now")
    );
}

#[test]
fn yaml_frontmatter_preserves_top_level_skill_fields() {
    let (parsed, warnings) = parse(
        "---\nname: review\ndescription: >-\n  Review code\n  changes.\ndisable-model-invocation: true # explicit use only\nmetadata:\n  name: package-name\n  description: Package description.\n  disable-model-invocation: false\n---\nReview instructions.\n",
    );
    assert_eq!(parsed.name, "review");
    assert_eq!(parsed.description, "Review code changes.");
    assert!(parsed.disable_model_invocation);
    assert_eq!(parsed.body, "Review instructions.");
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn yaml_frontmatter_supports_literal_descriptions_and_escaped_quotes() {
    let (parsed, warnings) = parse(
        "---\nname: review\ndescription: |-\n  Review code changes.\n  Use when: reviewing a patch.\n---\nBody.\n",
    );
    assert_eq!(
        parsed.description,
        "Review code changes.\nUse when: reviewing a patch."
    );
    assert!(warnings.is_empty(), "{warnings:?}");

    let (parsed, warnings) = parse(
        "---\nname: review # command name\ndescription: \"Review \\\"quoted\\\" text.\"\n---\nBody.\n",
    );
    assert_eq!(parsed.name, "review");
    assert_eq!(parsed.description, "Review \"quoted\" text.");
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn yaml_frontmatter_keeps_lenient_string_booleans() {
    for (value, expected) in [
        ("true", true),
        ("false", false),
        ("\"TRUE\"", true),
        ("'False'", false),
        ("\"\"", false),
        ("null", false),
    ] {
        let (parsed, warnings) = parse(&format!(
            "---\nname: review\ndescription: Review code.\ndisable-model-invocation: {value} # comment\n---\nBody.\n"
        ));
        assert_eq!(parsed.disable_model_invocation, expected, "{value}");
        assert!(warnings.is_empty(), "{value}: {warnings:?}");
    }
}

#[tokio::test]
async fn invalid_yaml_skills_warn_and_do_not_block_discovery() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    repository(project.path());
    write(
        home.path(),
        ".config/sparrow/skills/broken/SKILL.md",
        "---\nname: broken\ndescription: [unterminated\n---\nBody.\n",
    );
    write(
        home.path(),
        ".config/sparrow/skills/not-a-mapping/SKILL.md",
        "---\n- name: not-a-mapping\n- description: Not a mapping.\n---\nBody.\n",
    );
    write(
        home.path(),
        ".config/sparrow/skills/valid/SKILL.md",
        &skill_file("valid", "Valid skill.", "Body."),
    );

    let discovery = load(home.path(), project.path()).await;
    assert_eq!(names(&discovery), ["valid"]);
    let warnings = discovery.warnings.join("\n");
    assert!(
        warnings.contains("invalid skill YAML frontmatter"),
        "{warnings}"
    );
    assert!(warnings.contains("must be a YAML mapping"), "{warnings}");
    assert!(
        !warnings.contains("missing skill frontmatter"),
        "{warnings}"
    );
}

#[tokio::test]
async fn unparsable_booleans_warn_and_disable_nothing() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    repository(project.path());
    write(
        home.path(),
        ".config/sparrow/skills/flagged/SKILL.md",
        "---\nname: flagged\ndescription: Flagged.\ndisable-model-invocation: sometimes\n---\nBody.\n",
    );

    let discovery = load(home.path(), project.path()).await;
    assert_eq!(names(&discovery), ["flagged"]);
    assert!(!discovery.entries[0].disable_model_invocation);
    assert!(
        discovery
            .warnings
            .iter()
            .any(|warning| warning.contains("not a boolean")),
        "{:?}",
        discovery.warnings
    );
    assert!(!discovery.catalog().is_empty());
}
