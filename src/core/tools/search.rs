//! Bounded, read-only repository search. No shell and no followed child symlinks.
use super::*;
use sha2::{Digest, Sha256};

const MAX_ENTRIES: usize = 10_000;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_FILE: usize = 512 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    path: String,
    pattern: String,
    glob: Option<String>,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}
fn default_limit() -> usize {
    40
}

pub(super) fn declaration() -> Value {
    json!({"type":"function","function":{"name":"search","description":"Read-only bounded regex search without shell access. Sorted traversal; child symlinks are not followed. Skips .git, target and node_modules subdirectories and files over 512 KiB; pass a skipped directory as path to search it explicitly. At most 10000 entries/16 MiB scanned. Results include source SHA-256, line numbers and bounded snippets; coverage/truncation is explicit. Use read for surrounding lines, not repeated full-file dumps.","parameters":{"type":"object","properties":{
        "path":{"type":"string","description":"File or directory to search."},
        "pattern":{"type":"string","description":"Rust regex, limited to 4096 bytes."},
        "glob":{"type":"string","description":"Optional relative-path glob filter."},
        "offset":{"type":"integer","minimum":0,"default":0,"description":"Zero-based matching-line offset."},
        "limit":{"type":"integer","minimum":1,"maximum":100,"default":40,"description":"Maximum matching lines to return."}
    },"required":["path","pattern"],"additionalProperties":false}}})
}
pub(super) fn validate(args: &Value) -> Result<()> {
    let args: Args = serde_json::from_value(args.clone())?;
    ensure!(
        !args.path.is_empty()
            && !args.pattern.is_empty()
            && args.pattern.len() <= 4096
            && (1..=100).contains(&args.limit),
        "Invalid search parameters"
    );
    regex::RegexBuilder::new(&args.pattern)
        .size_limit(1024 * 1024)
        .build()?;
    if let Some(glob) = args.glob {
        globset::Glob::new(&glob)?;
    }
    Ok(())
}
pub(super) async fn execute(
    args: Value,
    cwd: &Path,
    home: &Path,
    cancel: &CancellationToken,
) -> Result<ToolOutput> {
    validate(&args)?;
    let args: Args = serde_json::from_value(args)?;
    let root = resolve(&args.path, cwd, home);
    let cancel = cancel.clone();
    let value = tokio::task::spawn_blocking(move || scan(args, root, &cancel))
        .await
        .context("Search worker failed")??;
    Ok(ToolOutput::text(serde_json::to_string(&value)?))
}
fn scan(args: Args, root: PathBuf, cancel: &CancellationToken) -> Result<Value> {
    let regex = regex::RegexBuilder::new(&args.pattern)
        .size_limit(1024 * 1024)
        .build()?;
    let glob = args
        .glob
        .as_deref()
        .map(globset::Glob::new)
        .transpose()?
        .map(|g| g.compile_matcher());
    let mut pending = vec![root.clone()];
    let mut hits = Vec::new();
    let (mut entries, mut bytes, mut matches, mut skipped, mut unreadable) = (0, 0, 0, 0, 0);
    let mut covered = true;
    let mut more = false;
    while let Some(path) = pending.pop() {
        ensure!(!cancel.is_cancelled(), "Search cancelled");
        if entries >= MAX_ENTRIES || bytes >= MAX_BYTES {
            covered = false;
            break;
        }
        entries += 1;
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(value) => value,
            Err(error) if path == root => return Err(error.into()),
            Err(_) => {
                unreadable += 1;
                continue;
            }
        };
        if metadata.is_symlink() {
            skipped += 1;
            continue;
        }
        if metadata.is_dir() {
            let directory = match std::fs::read_dir(&path) {
                Ok(value) => value,
                Err(error) if path == root => return Err(error.into()),
                Err(_) => {
                    unreadable += 1;
                    continue;
                }
            };
            let mut children = Vec::new();
            for entry in directory {
                if children.len() + pending.len() + entries >= MAX_ENTRIES {
                    covered = false;
                    break;
                }
                let entry = match entry {
                    Ok(value) => value,
                    Err(_) => {
                        unreadable += 1;
                        continue;
                    }
                };
                let child = entry.path();
                if entry.file_type()?.is_dir()
                    && matches!(
                        entry.file_name().to_str(),
                        Some(".git" | "target" | "node_modules")
                    )
                {
                    skipped += 1;
                    continue;
                }
                children.push(child);
            }
            children.sort();
            pending.extend(children.into_iter().rev());
            continue;
        }
        if !metadata.is_file() {
            skipped += 1;
            continue;
        }
        let relative = path
            .strip_prefix(&root)
            .ok()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(&path);
        if glob.as_ref().is_some_and(|glob| !glob.is_match(relative)) {
            continue;
        }
        if metadata.len() > MAX_FILE as u64 || bytes + metadata.len() as usize > MAX_BYTES {
            skipped += 1;
            continue;
        }
        // Bounded even if the file grows after metadata inspection.
        use std::io::Read;
        let file = match std::fs::File::open(&path) {
            Ok(value) => value,
            Err(_) => {
                unreadable += 1;
                continue;
            }
        };
        let mut buffer = Vec::new();
        file.take((MAX_FILE + 1) as u64).read_to_end(&mut buffer)?;
        bytes += buffer.len();
        if buffer.len() > MAX_FILE {
            skipped += 1;
            continue;
        }
        let Ok(text) = std::str::from_utf8(&buffer) else {
            skipped += 1;
            continue;
        };
        let hash = format!("{:x}", Sha256::digest(&buffer));
        for (line, text) in text.lines().enumerate() {
            ensure!(!cancel.is_cancelled(), "Search cancelled");
            if !regex.is_match(text) {
                continue;
            }
            matches += 1;
            if matches <= args.offset {
                continue;
            }
            let hit = json!({"path":path,"line":line + 1,"text":text.chars().take(240).collect::<String>(),"sha256":hash});
            hits.push(hit);
            if hits.len() > args.limit
                || serde_json::to_vec(&hits)?.len() > TEXT_OUTPUT_LIMIT - 2048
            {
                hits.pop();
                more = true;
                covered = false;
                break;
            }
        }
        if more {
            break;
        }
    }
    let next = args.offset.saturating_add(hits.len());
    Ok(
        json!({"matches":hits,"offset":args.offset,"next_offset":more.then_some(next),"scan_complete":covered,"entries_scanned":entries,"bytes_scanned":bytes,"skipped":skipped,"unreadable":unreadable,"notice":"Coverage excludes skipped/unreadable files. Pagination rescans the current filesystem; use source hashes to detect changed evidence."}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn search_is_bounded_sorted_paged_and_versioned() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("a.rs"), "needle\nneedle two\n").unwrap();
        std::fs::write(directory.path().join("b.txt"), "needle three\n").unwrap();
        std::fs::create_dir(directory.path().join("target")).unwrap();
        std::fs::write(directory.path().join("target/skip"), "needle").unwrap();
        let output = execute(
            json!({"path":".","pattern":"needle","glob":"*.rs","limit":1}),
            directory.path(),
            directory.path(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let value: Value = serde_json::from_str(&output.text).unwrap();
        assert_eq!(value["matches"].as_array().unwrap().len(), 1);
        assert_eq!(value["matches"][0]["line"], 1);
        assert_eq!(value["matches"][0]["sha256"].as_str().unwrap().len(), 64);
        assert_eq!(value["next_offset"], 1);
        let output = execute(
            json!({"path":".","pattern":"needle","glob":"*.rs","offset":1}),
            directory.path(),
            directory.path(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let value: Value = serde_json::from_str(&output.text).unwrap();
        assert_eq!(value["matches"][0]["line"], 2);
        assert!(value["scan_complete"].as_bool().unwrap());
    }
    #[tokio::test]
    async fn search_cancellation_and_bad_patterns_fail_without_shell() {
        assert!(validate(&json!({"path":".","pattern":"["})).is_err());
        let directory = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(
            execute(
                json!({"path":".","pattern":"x"}),
                directory.path(),
                directory.path(),
                &cancel
            )
            .await
            .is_err()
        );
    }
}
