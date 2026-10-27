use std::{
    path::Path,
    process::{Command, Stdio},
};

fn main() {
    // Windows defaults to a 1 MiB main-thread stack. Debug builds of the
    // current-thread async runtime can exceed that while polling nested model
    // and tool futures. Match the usual Unix stack budget for the executable
    // (and test harnesses); this reserves address space, not 8 MiB of resident RAM.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo::rustc-link-arg=/STACK:8388608");
        } else {
            println!("cargo::rustc-link-arg=-Wl,--stack,8388608");
        }
    }
    // Startup records need to identify the build without copying repository or
    // environment contents into the log. Only a commit hash, target, profile and
    // compiler version are exported; every value degrades to `unknown` instead of
    // failing a build that has no git metadata (source package) or no usable
    // compiler metadata.
    //
    // Watch code/assets plus resolved git refs, not `.git` as a whole (objects,
    // index locks and worktree metadata would cause needless rebuilds). Only
    // existing paths are watched: missing paths rebuild source packages forever.
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").map(std::path::PathBuf::from);
    if let Some(directory) = manifest_dir.as_deref() {
        for path in ["build.rs", "Cargo.toml", "Cargo.lock", "src", "assets"] {
            let path = directory.join(path);
            if path.exists() {
                println!("cargo::rerun-if-changed={}", path.display());
            }
        }
        watch_git_refs(directory);
    }
    println!(
        "cargo::rustc-env=SPARROW_BUILD_SHA={}",
        manifest_dir
            .as_deref()
            .and_then(git_commit)
            .unwrap_or_else(|| "unknown".into())
    );
    println!(
        "cargo::rustc-env=SPARROW_BUILD_TARGET={}",
        std::env::var("TARGET").unwrap_or_else(|_| "unknown".into())
    );
    println!(
        "cargo::rustc-env=SPARROW_BUILD_PROFILE={}",
        std::env::var("PROFILE").unwrap_or_else(|_| "unknown".into())
    );
    println!(
        "cargo::rustc-env=SPARROW_BUILD_RUSTC={}",
        rustc_version().unwrap_or_else(|| "unknown".into())
    );
}

/// Resolve the checked-out commit without assuming `.git` is a directory: a
/// linked worktree stores a `.git` file, and a source package has no git
/// metadata at all. Anything unexpected (missing binary, foreign repository,
/// failed ownership checks) is reported as absent rather than guessed.
///
/// The commit hash is the only repository data exported; local configuration and
/// remote URLs are never read for output, and no network access is attempted.
fn git_commit(manifest_dir: &Path) -> Option<String> {
    // A `.git` file in the manifest directory is a linked worktree or submodule
    // pointer; a directory is an ordinary checkout. Neither is required, and the
    // lookup is skipped entirely when the git binary is unavailable.
    let metadata = std::fs::metadata(manifest_dir.join(".git")).ok()?;
    if !(metadata.is_dir() || metadata.is_file()) {
        return None;
    }
    let output = git_command(manifest_dir)
        .args(["rev-parse", "--short=12", "--verify", "HEAD^{commit}"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let commit = String::from_utf8(output.stdout).ok()?;
    let commit = commit.trim();
    let commit = commit.get(..commit.len().min(12)).unwrap_or(commit);
    (!commit.is_empty() && commit.len() >= 7 && commit.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| commit.to_ascii_lowercase())
}

fn git_command(directory: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(directory)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_ASKPASS", "")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_CEILING_DIRECTORIES")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn watch_git_refs(directory: &Path) {
    if !directory.join(".git").exists() {
        return;
    }
    let Ok(output) = git_command(directory)
        .args([
            "rev-parse",
            "--git-path",
            "HEAD",
            "--git-path",
            "refs/heads",
            "--git-path",
            "packed-refs",
        ])
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let Ok(paths) = String::from_utf8(output.stdout) else {
        return;
    };
    for path in paths.lines().take(3) {
        let path = directory.join(path);
        if path.exists() {
            println!("cargo::rerun-if-changed={}", path.display());
        }
    }
}

/// Compiler identity is a diagnostic nicety, not a requirement; wrappers that do
/// not answer `--version` simply yield no value.
fn rustc_version() -> Option<String> {
    // `RUSTC` can be a wrapper path, which is fine: nothing about it is recorded.
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = Command::new(rustc)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8(output.stdout).ok()?;
    let version = version.lines().next()?.trim();
    let version: String = version
        .chars()
        .filter(|character| character.is_ascii_graphic() || *character == ' ')
        .take(96)
        .collect();
    (!version.is_empty()).then_some(version)
}
