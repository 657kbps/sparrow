//! Explicit opt-in validation receipts, never generic shell result memoization.
use super::*;
use sha2::{Digest, Sha256};

const MAX_CACHE_ENTRIES: usize = 32;
const MAX_ENTRIES: usize = 100_000;
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

#[derive(Default)]
pub(crate) struct Cache(pub std::sync::Mutex<VecDeque<(String, ToolOutput)>>);

impl Cache {
    pub fn get(&self, key: &str) -> Option<ToolOutput> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(old, _)| old == key)
            .map(|(_, result)| result.clone())
    }
    pub fn put(&self, key: String, result: ToolOutput) {
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = entries.iter().position(|(old, _)| *old == key) {
            entries.remove(pos);
        } else if entries.len() == MAX_CACHE_ENTRIES {
            entries.pop_front();
        }
        entries.push_back((key, result));
    }
}

pub(super) fn eligible(program: &str, args: &[String]) -> bool {
    let name = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let Some(subcommand) = args.first().map(String::as_str) else {
        return false;
    };
    matches!(name.as_str(), "cargo" | "cargo.exe")
        && matches!(subcommand, "test" | "check" | "clippy" | "fmt")
        && (subcommand != "fmt" || args.iter().any(|arg| arg == "--check"))
        && !args.iter().any(|arg| {
            arg.starts_with("--config")
                || arg.starts_with("--manifest-path")
                || arg.starts_with("--target-dir")
                || arg == "-C"
                || arg.starts_with("-Z")
        })
}

fn feed(hash: &mut Sha256, tag: &[u8], bytes: &[u8]) {
    hash.update((tag.len() as u64).to_le_bytes());
    hash.update(tag);
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

/// Use Cargo's parsed, resolved paths rather than approximating TOML syntax.
/// A partial output (including truncation) cannot certify a validation.
fn check_metadata_paths(root: &Path, metadata: &Value) -> Result<()> {
    let within = |value: &Value| -> Result<()> {
        let path = value.as_str().context("Missing Cargo input path")?;
        ensure!(
            std::fs::canonicalize(path)?.starts_with(root),
            "Cargo input outside fingerprinted workspace: {path}"
        );
        Ok(())
    };
    let workspace = metadata["workspace_root"]
        .as_str()
        .context("Missing Cargo workspace root")?;
    ensure!(
        std::fs::canonicalize(workspace)? == root,
        "Cargo workspace differs from fingerprinted working directory"
    );
    for package in metadata["packages"]
        .as_array()
        .context("Missing Cargo packages")?
    {
        if !package["source"].is_null() {
            continue;
        }
        within(&package["manifest_path"])?;
        for target in package["targets"]
            .as_array()
            .context("Missing Cargo targets")?
        {
            within(&target["src_path"])?;
        }
        for dependency in package["dependencies"]
            .as_array()
            .context("Missing Cargo dependencies")?
        {
            if let Some(path) = dependency.get("path") {
                within(path)?;
            }
        }
    }
    Ok(())
}

fn hash_optional_config(hash: &mut Sha256, path: &Path) -> Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            feed(
                hash,
                b"cargo-config-absent",
                path.as_os_str().as_encoded_bytes(),
            );
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    ensure!(
        !metadata.is_symlink() && metadata.is_file() && metadata.len() <= MAX_CONFIG_BYTES,
        "External Cargo configuration cannot be certified: {}",
        path.display()
    );
    use std::io::Read;
    let mut content = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut content)?;
    ensure!(
        content.len() as u64 <= MAX_CONFIG_BYTES,
        "Cargo config grew beyond certification limit"
    );
    feed(
        hash,
        b"cargo-config-path",
        path.as_os_str().as_encoded_bytes(),
    );
    feed(hash, b"cargo-config-body", &content);
    // Configuration can redirect compilers, wrappers, sources or aliases to
    // unmeasured executables/inputs. Until those are resolved, execute normally.
    ensure!(
        content.iter().all(u8::is_ascii_whitespace),
        "Cargo configuration cannot be certified for validation reuse"
    );
    Ok(())
}

fn mtime_nanos(metadata: &std::fs::Metadata) -> u128 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos())
}

/// Returns `(content_environment_key, tree_state_key)`.
/// Cache lookup matches `content_environment_key`; post-execution stability
/// requires BOTH keys to stay identical before and after the run.
pub(super) async fn fingerprint(
    program: &str,
    args: &[String],
    cwd: &Path,
    cancel: &CancellationToken,
) -> Result<(String, String)> {
    ensure!(
        [
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "RUSTC",
            "RUSTDOC",
            "RUSTFMT"
        ]
        .iter()
        .all(|name| std::env::var_os(name).is_none_or(|value| value.is_empty())),
        "Custom compiler/wrapper cannot be certified for validation reuse"
    );
    ensure!(
        !std::env::vars_os().any(|(name, _)| {
            let name = name.to_string_lossy();
            [
                "CARGO_BUILD_",
                "CARGO_TARGET_",
                "CARGO_SOURCE_",
                "CARGO_ALIAS_",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        }),
        "Cargo environment overrides cannot be certified for validation reuse"
    );
    let mut metadata_command = Command::new(program);
    metadata_command.args([
        "metadata",
        "--locked",
        "--offline",
        "--all-features",
        "--format-version",
        "1",
    ]);
    let metadata = run_command(
        metadata_command,
        Duration::from_secs(10),
        cwd,
        cancel,
        "cargo input discovery",
    )
    .await?;
    ensure!(!metadata.is_error, "Cannot discover Cargo inputs");
    let metadata: Value =
        serde_json::from_str(&metadata.text).context("Cargo input discovery was incomplete")?;
    check_metadata_paths(&std::fs::canonicalize(cwd)?, &metadata)?;

    // Tool and compiler identities are measured, never supplied by a model.
    let mut cargo_cmd = Command::new(program);
    cargo_cmd.arg("-V");
    let cargo_ver = run_command(
        cargo_cmd,
        Duration::from_secs(10),
        cwd,
        cancel,
        "cargo identity",
    )
    .await?;
    ensure!(!cargo_ver.is_error, "Cannot verify cargo identity");

    let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let mut compiler = Command::new(&rustc_bin);
    compiler.arg("-vV");
    let compiler = run_command(
        compiler,
        Duration::from_secs(10),
        cwd,
        cancel,
        "rustc identity",
    )
    .await?;
    ensure!(!compiler.is_error, "Cannot verify compiler identity");

    let auxiliary_identity = if matches!(args.first().map(String::as_str), Some("fmt" | "clippy")) {
        let mut auxiliary = Command::new(program);
        auxiliary.args([args[0].as_str(), "--version"]);
        let identity = run_command(
            auxiliary,
            Duration::from_secs(10),
            cwd,
            cancel,
            "Cargo validator identity",
        )
        .await?;
        ensure!(!identity.is_error, "Cannot verify Cargo validator identity");
        identity.text
    } else {
        String::new()
    };

    let (cwd, program, args, cancel) = (
        cwd.to_owned(),
        program.to_owned(),
        args.to_vec(),
        cancel.clone(),
    );
    tokio::task::spawn_blocking(move || {
        let root = std::fs::canonicalize(&cwd)?;
        let mut hash = Sha256::new();
        let mut tree = Sha256::new();
        feed(&mut hash, b"os", std::env::consts::OS.as_bytes());
        feed(&mut hash, b"arch", std::env::consts::ARCH.as_bytes());
        feed(&mut hash, b"root", root.as_os_str().as_encoded_bytes());
        feed(&mut hash, b"program", program.as_bytes());
        for arg in &args {
            feed(&mut hash, b"arg", arg.as_bytes());
        }
        feed(&mut hash, b"cargo-version", cargo_ver.text.as_bytes());
        feed(&mut hash, b"rustc-version", compiler.text.as_bytes());
        feed(
            &mut hash,
            b"auxiliary-version",
            auxiliary_identity.as_bytes(),
        );

        let mut environment = std::env::vars_os().collect::<Vec<_>>();
        environment.sort();
        for (name, value) in environment {
            feed(&mut hash, b"env-key", name.as_encoded_bytes());
            feed(&mut hash, b"env-val", value.as_encoded_bytes());
        }

        for ancestor in root.ancestors() {
            hash_optional_config(&mut hash, &ancestor.join(".cargo/config.toml"))?;
            hash_optional_config(&mut hash, &ancestor.join(".cargo/config"))?;
        }
        if let Some(cargo_home) = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| crate::paths::home().ok().map(|home| home.join(".cargo")))
        {
            hash_optional_config(&mut hash, &cargo_home.join("config.toml"))?;
            hash_optional_config(&mut hash, &cargo_home.join("config"))?;
        }

        let mut pending = vec![root.clone()];
        let mut bytes = 0u64;
        let mut entries = 0usize;
        while let Some(path) = pending.pop() {
            ensure!(!cancel.is_cancelled(), "Validation fingerprint cancelled");
            entries += 1;
            ensure!(
                entries <= MAX_ENTRIES,
                "Validation input entry limit exceeded"
            );
            let metadata = std::fs::symlink_metadata(&path)?;
            ensure!(
                !metadata.is_symlink(),
                "Symlinked validation input cannot be certified"
            );
            let relative = path.strip_prefix(&root)?;
            let rel_bytes = relative.as_os_str().as_encoded_bytes();
            feed(&mut hash, b"entry", rel_bytes);
            feed(&mut tree, b"entry", rel_bytes);
            if metadata.is_dir() {
                feed(&mut hash, b"kind", b"dir");
                let mut children = std::fs::read_dir(&path)?
                    .map(|entry| entry.map(|e| e.path()))
                    .collect::<std::io::Result<Vec<_>>>()?;
                ensure!(
                    children.len() + entries + pending.len() <= MAX_ENTRIES,
                    "Validation input entry limit exceeded"
                );
                children.sort();
                let in_git = relative
                    .components()
                    .next()
                    .is_some_and(|c| c.as_os_str() == ".git");
                for child in children.into_iter().rev() {
                    let name = child.file_name().and_then(|name| name.to_str());
                    if relative.as_os_str().is_empty() && name == Some("target") {
                        continue;
                    }
                    // Keep .git/HEAD and refs so git-aware build scripts invalidate,
                    // while skipping packfiles, reflogs and lockfiles.
                    if in_git && matches!(name, Some("objects" | "logs" | "hooks" | "modules")) {
                        continue;
                    }
                    pending.push(child);
                }
            } else {
                ensure!(
                    metadata.is_file() && metadata.len() <= MAX_FILE_BYTES,
                    "Unbounded validation input"
                );
                use std::io::Read;
                let mut content = Vec::new();
                std::fs::File::open(&path)?
                    .take(MAX_FILE_BYTES + 1)
                    .read_to_end(&mut content)?;
                bytes += content.len() as u64;
                ensure!(
                    bytes <= MAX_TOTAL_BYTES && content.len() as u64 <= MAX_FILE_BYTES,
                    "Validation input byte limit exceeded"
                );
                feed(&mut hash, b"file", &content);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    feed(
                        &mut hash,
                        b"file-mode",
                        &metadata.permissions().mode().to_le_bytes(),
                    );
                }
                feed(
                    &mut hash,
                    b"readonly",
                    &[u8::from(metadata.permissions().readonly())],
                );
                tree.update((content.len() as u64).to_le_bytes());
                tree.update(mtime_nanos(&metadata).to_le_bytes());
            }
        }
        Ok((
            format!("{:x}", hash.finalize()),
            format!("{:x}", tree.finalize()),
        ))
    })
    .await
    .context("Validation fingerprint worker failed")?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_args(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn eligibility_allows_only_bounded_readonly_cargo_validations() {
        assert!(eligible(
            "cargo",
            &vec_args(&["check", "--all-targets", "--locked"])
        ));
        assert!(eligible("cargo.exe", &vec_args(&["test", "--locked"])));
        assert!(eligible(
            "/usr/bin/cargo",
            &vec_args(&["clippy", "--", "-D", "warnings"])
        ));
        assert!(eligible("cargo", &vec_args(&["fmt", "--check"])));

        assert!(!eligible("cargo", &vec_args(&["fmt"])));
        assert!(!eligible("cargo", &vec_args(&["build"])));
        assert!(!eligible("cargo", &vec_args(&["run"])));
        assert!(!eligible(
            "cargo",
            &vec_args(&["check", "--manifest-path", "../Cargo.toml"])
        ));
        assert!(!eligible(
            "cargo",
            &vec_args(&["check", "--target-dir", "/tmp/out"])
        ));
        assert!(!eligible(
            "cargo",
            &vec_args(&["check", "--config", "net.offline=true"])
        ));
        assert!(!eligible("cargo", &vec_args(&["-C", "..", "check"])));
        assert!(!eligible(
            "cargo",
            &vec_args(&["-Zunstable-options", "check"])
        ));
        assert!(!eligible("rustc", &vec_args(&["--version"])));
    }

    #[test]
    fn resolved_cargo_inputs_must_stay_inside_the_fingerprinted_workspace() {
        let directory = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        let member = root.join("member");
        std::fs::create_dir(&member).unwrap();
        let mut metadata = json!({"workspace_root":root,"packages":[{
            "manifest_path":root,"targets":[{"src_path":member}],"dependencies":[]
        }]});
        check_metadata_paths(&root, &metadata).unwrap();
        assert!(check_metadata_paths(&member, &metadata).is_err());
        let outside = tempfile::tempdir().unwrap();
        metadata["packages"][0]["dependencies"] = json!([{"path":outside.path()}]);
        assert!(check_metadata_paths(&root, &metadata).is_err());
        metadata["packages"][0]["dependencies"] = json!([]);
        metadata["packages"][0]["targets"][0]["src_path"] = json!(outside.path());
        assert!(check_metadata_paths(&root, &metadata).is_err());
    }
}
