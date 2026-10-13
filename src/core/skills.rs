//! Agent Skills (https://agentskills.io/specification) discovered and loaded
//! the way pi-agent does it: only names, descriptions and locations reach the
//! system prompt, and the full instructions load on demand through
//! `/skill:<name>` or a plain `read` of the listed `SKILL.md`.
//!
//! Locations mirror the prompt template and instruction directories plus the
//! cross-client `.agents/skills` convention:
//!
//! * user: `~/.config/sparrow/skills/`, `~/.agents/skills/`
//! * project: `.sparrow/skills/`, `.agents/skills/` from the working directory
//!   through its ancestors up to the git root (or the filesystem root outside a
//!   repository)
//!
//! A skill is a directory holding `SKILL.md`; standalone Markdown files declare
//! themselves through skill frontmatter. Validation is lenient like pi's:
//! cosmetic violations warn but still load, while missing descriptions and
//! malformed `SKILL.md` files are skipped with a warning. Name collisions keep
//! the first discovered skill and warn.
use super::prompts::split_frontmatter;
use serde_yaml_ng::Value;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// Prefix of the explicit activation command, as in pi's `/skill:name`.
pub const COMMAND: &str = "/skill:";

/// The user-level skill root beside the configuration. The permission system
/// pre-allows reading it (see `core::permissions`), so the spelling lives here
/// only once.
pub fn user_root(home: &Path) -> PathBuf {
    home.join(".config/sparrow/skills")
}

/// File declaring a directory as one skill.
pub const SKILL_FILE: &str = "SKILL.md";

/// The skill a reader tool loaded, labelled by its directory. A transcript can
/// then name the skill instead of the file path. Skills declaring a name other
/// than their directory already warn at discovery, so the directory is the
/// label.
pub fn loaded_skill(path: &str) -> Option<&str> {
    let path = Path::new(path);
    if path.file_name()?.to_str()? != SKILL_FILE {
        return None;
    }
    path.parent()?.file_name()?.to_str()
}

/// Locations scan at most this deep and visit at most this many directories.
const MAX_DEPTH: usize = 6;
const MAX_DIRECTORIES: usize = 2000;

/// Directory names that never contain skills.
const SKIPPED_DIRECTORIES: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "vendor",
    "__pycache__",
];

#[cfg(test)]
#[path = "skills_test.rs"]
mod tests;

/// One discovered skill. Bundled scripts, references and assets stay on disk
/// beside [`Skill::location`]; the model loads them on demand.
#[derive(Clone, Debug, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// Absolute path to the `SKILL.md` or standalone skill Markdown file.
    pub location: PathBuf,
    /// Instructions after the frontmatter fence, trimmed.
    pub body: String,
    /// Hidden from the system prompt catalog; only `/skill:<name>` loads it.
    pub disable_model_invocation: bool,
}

impl Skill {
    /// The directory bundling the skill's files; relative paths resolve here.
    pub fn directory(&self) -> &Path {
        self.location.parent().unwrap_or(self.location.as_path())
    }

    /// The instructions plus where they live, so the model can resolve the
    /// bundled relative paths the body refers to.
    fn render(&self, request: &str) -> String {
        let mut text = format!(
            "{}\n\nSkill directory: {}\nRelative paths in this skill are relative to the skill directory.",
            self.body,
            self.directory().display()
        );
        if !request.is_empty() {
            text.push_str("\n\nUser: ");
            text.push_str(request);
        }
        text
    }
}

/// Discovered skills plus lenient-validation warnings. Discovery never fails
/// on a bad skill file; it warns and keeps going.
#[derive(Clone, Debug, Default)]
pub struct Discovery {
    pub entries: Vec<Skill>,
    pub warnings: Vec<String>,
}

impl Discovery {
    /// The system-prompt section advertising model-invocable skills, empty when
    /// none may be loaded automatically (Agent Skills progressive disclosure).
    pub fn catalog(&self) -> String {
        let mut entries = self
            .entries
            .iter()
            .filter(|skill| !skill.disable_model_invocation)
            .peekable();
        if entries.peek().is_none() {
            return String::new();
        }
        let mut catalog = String::from(
            "## Available skills\n\nThe following skills provide specialized instructions for specific tasks. When a task matches a skill's description, use read to load the SKILL.md at the listed location before proceeding. When a skill references relative paths, resolve them against the skill's directory (the parent of SKILL.md) and use absolute paths in tool calls.\n\n<available_skills>",
        );
        for skill in entries {
            catalog.push_str(&format!(
                "\n  <skill>\n    <name>{}</name>\n    <description>{}</description>\n    <location>{}</location>\n  </skill>",
                escape(&skill.name),
                escape(&skill.description),
                escape(&skill.location.display().to_string()),
            ));
        }
        catalog.push_str("\n</available_skills>");
        catalog
    }

    /// `/skill:<name> [request]` loads a skill's instructions and appends the
    /// trailing request as a user message (`User: <args>`, as in pi). Returns
    /// `None` when the text is not a skill command. A command naming no
    /// installed skill never fails the turn: the model is told which skill is
    /// missing and which ones exist, so it can carry on with the request.
    pub fn expand(&self, text: &str) -> Option<String> {
        let rest = text.trim().strip_prefix(COMMAND)?;
        let rest = rest.trim_start();
        let (name, request) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let request = request.trim();
        let Some(skill) = self.entries.iter().find(|skill| skill.name == name) else {
            return Some(self.missing(name, request));
        };
        Some(skill.render(request))
    }

    /// What the model gets instead of a skill it could not load.
    fn missing(&self, name: &str, request: &str) -> String {
        let installed = if self.entries.is_empty() {
            "none".to_owned()
        } else {
            self.entries
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut text = if name.is_empty() {
            format!("The {COMMAND} command needs a skill name, so no instructions were loaded.")
        } else {
            format!("The skill \"{name}\" is not installed, so its instructions were not loaded.")
        };
        text.push_str(&format!(
            " Installed skills: {installed}. Continue the request without it."
        ));
        if !request.is_empty() {
            text.push_str("\n\nUser: ");
            text.push_str(request);
        }
        text
    }
}

/// Escapes text for the catalog's XML elements.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Scans every skill location in discovery order. User skills load before
/// project skills, and the first skill of a name wins a collision, matching
/// pi's "keep the first discovered skill" rule.
pub async fn load(home: &Path, cwd: &Path) -> Discovery {
    let mut discovery = Discovery::default();
    let mut budget = MAX_DIRECTORIES;
    let mut locations = vec![
        (user_root(home), RootMarkdown::Discover),
        (home.join(".agents/skills"), RootMarkdown::Ignore),
        (cwd.join(".sparrow/skills"), RootMarkdown::Discover),
    ];
    for root in project_roots(cwd).await {
        locations.push((root.join(".agents/skills"), RootMarkdown::Ignore));
    }
    // The project walk reaches the working directory's ancestors, so a user
    // location can appear twice whenever the working directory sits under the
    // home directory. Scanning it again would re-read every skill there and
    // report it as a collision with itself.
    let mut visited = HashSet::new();
    for (location, root_markdown) in locations {
        if !visited.insert(location.clone()) {
            continue;
        }
        scan(&location, root_markdown, &mut discovery, &mut budget).await;
    }
    discovery
}

/// Whether direct Markdown children of a location root count as skills. The
/// `.agents/skills` convention ignores them so shared repositories can keep
/// notes beside their skills; the sparrow directories treat them as standalone
/// skills when they declare skill frontmatter.
#[derive(Clone, Copy, PartialEq)]
enum RootMarkdown {
    Discover,
    Ignore,
}

/// How a Markdown file declares a skill, deciding the fallback name and what
/// gets skipped silently.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// A `SKILL.md` inside a skill directory: everything is reported.
    SkillFile,
    /// A standalone Markdown file: silence means "not a skill".
    Standalone,
}

/// One location's skill directories and standalone Markdown skills.
async fn scan(
    location: &Path,
    root_markdown: RootMarkdown,
    out: &mut Discovery,
    budget: &mut usize,
) {
    let mut warned_budget = false;
    let mut stack = vec![(location.to_path_buf(), 0usize)];
    while let Some((directory, depth)) = stack.pop() {
        let entries = read_entries(&directory, out).await;
        // A directory holding SKILL.md is one skill; its bundled files stay
        // resources and are never scanned for more skills.
        if depth > 0
            && entries
                .iter()
                .any(|(name, is_file)| *is_file && name == SKILL_FILE)
        {
            let name = directory
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            load_file(&directory.join(SKILL_FILE), &name, Kind::SkillFile, out).await;
            continue;
        }
        // Files load in sorted order and come before the subdirectories queued
        // below, so a standalone Markdown skill wins a collision against a
        // nested SKILL.md. Directories are pushed in reverse so the stack still
        // pops them in that sorted order (depth-first, deterministic).
        let mut directories = Vec::new();
        for (name, is_file) in entries {
            let path = directory.join(&name);
            if is_file {
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                    && (depth > 0 || root_markdown == RootMarkdown::Discover)
                {
                    let stem = path
                        .file_stem()
                        .map(|stem| stem.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    load_file(&path, &stem, Kind::Standalone, out).await;
                }
                continue;
            }
            if name.starts_with('.') || SKIPPED_DIRECTORIES.contains(&name.as_str()) {
                continue;
            }
            if depth >= MAX_DEPTH {
                continue;
            }
            if *budget == 0 {
                if !warned_budget {
                    warned_budget = true;
                    out.warnings.push(format!(
                        "{}: directory budget exhausted; some skills may be missing",
                        location.display()
                    ));
                }
                continue;
            }
            *budget -= 1;
            directories.push((path, depth + 1));
        }
        stack.extend(directories.into_iter().rev());
    }
}

/// Sorted `(name, is_file)` children; a missing directory is silent while other
/// failures warn.
async fn read_entries(directory: &Path, out: &mut Discovery) -> Vec<(String, bool)> {
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return vec![],
        Err(e) => {
            out.warnings.push(format!("{}: {e}", directory.display()));
            return vec![];
        }
    };
    let mut names = Vec::new();
    while let Some(entry) = entries.next_entry().await.ok().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_file = match tokio::fs::metadata(entry.path()).await {
            Ok(meta) => meta.is_file(),
            Err(_) => continue,
        };
        names.push((name, is_file));
    }
    names.sort();
    names
}

/// Parses one candidate file and adds it when it declares a skill.
async fn load_file(path: &Path, fallback_name: &str, kind: Kind, out: &mut Discovery) {
    let text = match tokio::fs::read_to_string(path).await {
        Ok(text) => text,
        Err(e) => {
            out.warnings.push(format!("{}: {e}", path.display()));
            return;
        }
    };
    let (parsed, warnings) = parse(&text);
    out.warnings.extend(
        warnings
            .iter()
            .map(|warning| format!("{}: {warning}", path.display())),
    );
    if !parsed.declared {
        if kind == Kind::SkillFile && warnings.is_empty() {
            out.warnings
                .push(format!("{}: missing skill frontmatter", path.display()));
        }
        return;
    }
    if parsed.description.is_empty() {
        if kind == Kind::SkillFile {
            out.warnings
                .push(format!("{}: missing description", path.display()));
        }
        return;
    }
    let name = if parsed.name.is_empty() {
        out.warnings.push(format!(
            "{}: missing name; using \"{fallback_name}\"",
            path.display()
        ));
        fallback_name.to_owned()
    } else {
        parsed.name
    };
    // Lenient rules: cosmetic violations warn but the skill still loads.
    if let Some(reason) = name_problem(&name) {
        out.warnings
            .push(format!("{}: name \"{name}\" {reason}", path.display()));
    }
    if parsed.description.chars().count() > 1024 {
        out.warnings.push(format!(
            "{}: description exceeds 1024 characters",
            path.display()
        ));
    }
    if out.entries.iter().any(|skill| skill.name == name) {
        out.warnings.push(format!(
            "{}: skill \"{name}\" is already defined; keeping the first",
            path.display()
        ));
        return;
    }
    out.entries.push(Skill {
        name,
        description: parsed.description,
        location: path.to_path_buf(),
        body: parsed.body,
        disable_model_invocation: parsed.disable_model_invocation,
    });
}

/// The cwd through its ancestors up to the git root, nearest first, or to the
/// filesystem root outside a repository.
async fn project_roots(cwd: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut current = Some(cwd);
    while let Some(directory) = current {
        roots.push(directory.to_path_buf());
        if tokio::fs::try_exists(directory.join(".git"))
            .await
            .unwrap_or(false)
        {
            break;
        }
        current = directory.parent();
    }
    roots
}

/// Frontmatter plus body of one candidate file.
struct Parsed {
    /// Whether the file has a frontmatter fence containing usable YAML.
    declared: bool,
    name: String,
    description: String,
    disable_model_invocation: bool,
    body: String,
}

/// Parses YAML frontmatter separately from the body. Only top-level skill
/// fields are read; nested metadata and other unknown fields stay opaque.
fn parse(text: &str) -> (Parsed, Vec<String>) {
    let text = text.replace("\r\n", "\n");
    let (frontmatter, body) = split_frontmatter(&text);
    let mut parsed = Parsed {
        declared: frontmatter.is_some(),
        name: String::new(),
        description: String::new(),
        disable_model_invocation: false,
        body: body.trim().to_owned(),
    };
    let mut warnings = Vec::new();
    let Some(frontmatter) = frontmatter else {
        return (parsed, warnings);
    };
    let fields = match serde_yaml_ng::from_str::<Value>(frontmatter) {
        Ok(Value::Mapping(fields)) => fields,
        Ok(Value::Null) => return (parsed, warnings),
        Ok(_) => {
            parsed.declared = false;
            warnings.push("skill frontmatter must be a YAML mapping".to_owned());
            return (parsed, warnings);
        }
        Err(error) => {
            parsed.declared = false;
            warnings.push(format!("invalid skill YAML frontmatter: {error}"));
            return (parsed, warnings);
        }
    };
    for (key, value) in fields {
        let Some(key) = key.as_str() else {
            continue;
        };
        match (key.trim().to_ascii_lowercase().as_str(), &value) {
            ("name", Value::String(value)) => parsed.name = value.clone(),
            ("description", Value::String(value)) => parsed.description = value.clone(),
            ("name" | "description", Value::Null) => {}
            ("name" | "description", _) => {
                warnings.push(format!("{key} must be a string"));
            }
            ("disable-model-invocation", Value::Bool(value)) => {
                parsed.disable_model_invocation = *value;
            }
            ("disable-model-invocation", Value::Null) => {}
            ("disable-model-invocation", Value::String(value)) => {
                match value.to_ascii_lowercase().as_str() {
                    "true" => parsed.disable_model_invocation = true,
                    "false" | "" => {}
                    _ => warnings.push(format!(
                        "disable-model-invocation \"{value}\" is not a boolean; using false"
                    )),
                }
            }
            ("disable-model-invocation", _) => {
                warnings.push("disable-model-invocation is not a boolean; using false".to_owned())
            }
            _ => {}
        }
    }
    (parsed, warnings)
}

/// Why a skill name breaks the Agent Skills rules, if it does. pi warns about
/// these but loads the skill anyway.
fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() || name.chars().count() > 64 {
        return Some("must be 1-64 characters");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Some("may only contain lowercase letters, digits and hyphens");
    }
    if name.starts_with('-') || name.ends_with('-') {
        return Some("may not start or end with a hyphen");
    }
    if name.contains("--") {
        return Some("may not contain consecutive hyphens");
    }
    None
}
