use super::*;
use std::io::Write;

#[test]
fn normalized_boundaries_map_back_to_original_utf8_and_crlf() {
    for original in [
        "",
        "\r\n\r\n",
        "\u{feff}\u{feff}中\r\n🦀\nlast\r\n",
        "bare\rcarriage\r\nreturn",
    ] {
        let normalized = original.replace("\r\n", "\n");
        for offset in normalized
            .char_indices()
            .map(|(offset, _)| offset)
            .chain([normalized.len()])
        {
            let mapped = original_offset(original, offset);
            assert_eq!(
                original[..mapped].replace("\r\n", "\n"),
                normalized[..offset]
            );
            assert_eq!(
                original[mapped..].replace("\r\n", "\n"),
                normalized[offset..]
            );
        }
    }
}

#[tokio::test]
async fn edit_preserves_unmatched_mixed_endings_boms_and_missing_final_newline() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    let original = "\u{feff}\u{feff}head\r\none\n二🦀\nthree\r\nfour\r\ntail";
    std::fs::write(&path, original).unwrap();
    let output = execute(
        "edit",
        json!({"path":"file","edits":[
            {"oldText":"tail","newText":"end"},
            {"oldText":"one\r\n二🦀","newText":"first\r\nsecond"},
            {"oldText":"three\nfour","newText":"third\nfourth"}
        ]}),
        root.path(),
        root.path(),
        &CancellationToken::new(),
        false,
    )
    .await
    .unwrap();
    assert_eq!(output.line_ranges, vec![(2, 3), (4, 5), (6, 6)]);
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "\u{feff}\u{feff}head\r\nfirst\nsecond\nthird\r\nfourth\r\nend"
    );
}

#[tokio::test]
async fn edit_inserts_newlines_using_the_edited_line_not_an_unrelated_crlf() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    for (original, old, expected) in [
        ("head\r\none\ntail", "one", "head\r\nnew\nextra\ntail"),
        ("head\none\r\ntail", "one", "head\nnew\r\nextra\r\ntail"),
        ("head\r\ntail", "tail", "head\r\nnew\r\nextra"),
        ("head\ntail", "tail", "head\nnew\nextra"),
    ] {
        std::fs::write(&path, original).unwrap();
        execute(
            "edit",
            json!({"path":"file","edits":[{"oldText":old,"newText":"new\nextra"}]}),
            root.path(),
            root.path(),
            &CancellationToken::new(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
    }
}

#[tokio::test]
async fn edit_rejects_normalized_ambiguity_and_overlap_without_mutation() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    for (original, edits) in [
        (
            "a\r\nb a\nb",
            json!([{"oldText":"a\nb","newText":"changed"}]),
        ),
        (
            "head\r\nmiddle\ntail",
            json!([
                {"oldText":"head\nmiddle","newText":"first"},
                {"oldText":"middle\ntail","newText":"last"}
            ]),
        ),
    ] {
        std::fs::write(&path, original).unwrap();
        assert!(
            execute(
                "edit",
                json!({"path":"file","edits":edits}),
                root.path(),
                root.path(),
                &CancellationToken::new(),
                false,
            )
            .await
            .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), original.as_bytes());
    }
}

#[test]
fn staging_failure_or_cancellation_keeps_original_and_removes_temporary_files() {
    let root = tempfile::tempdir().unwrap();
    for exists in [false, true] {
        let path = root.path().join("file");
        if exists {
            std::fs::write(&path, "original").unwrap();
        }
        for cancel_during_write in [false, true] {
            let cancel = CancellationToken::new();
            let result = commit_file(&path, &cancel, |stage| {
                stage.write_all(b"partial replacement")?;
                if exists {
                    assert_eq!(std::fs::read(&path)?, b"original");
                } else {
                    assert!(!path.exists());
                }
                if cancel_during_write {
                    cancel.cancel();
                    Ok(())
                } else {
                    bail!("simulated disk write failure")
                }
            });
            assert!(result.is_err());
            if exists {
                assert_eq!(std::fs::read(&path).unwrap(), b"original");
            } else {
                assert!(!path.exists());
            }
            assert_eq!(
                std::fs::read_dir(root.path()).unwrap().count(),
                usize::from(exists)
            );
        }
    }
}

#[tokio::test]
async fn write_creates_parents_and_preserves_supplied_bytes_when_replacing() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("nested/file");
    for content in ["\u{feff}a\r\nb\nc\r\n", "short", ""] {
        execute(
            "write",
            json!({"path":"nested/file","content":content}),
            root.path(),
            root.path(),
            &CancellationToken::new(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), content.as_bytes());
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }
}

#[tokio::test]
async fn file_tools_reject_nonregular_and_readonly_targets_without_replacing_them() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("directory");
    std::fs::create_dir(&directory).unwrap();
    assert!(
        replace_file(directory.clone(), "bad".into(), CancellationToken::new())
            .await
            .is_err()
    );
    assert!(directory.is_dir());

    let path = root.path().join("readonly");
    std::fs::write(&path, "original").unwrap();
    let original_permissions = std::fs::metadata(&path).unwrap().permissions();
    let mut readonly = original_permissions.clone();
    readonly.set_readonly(true);
    std::fs::set_permissions(&path, readonly).unwrap();
    for (name, args) in [
        ("write", json!({"path":"readonly","content":"changed"})),
        (
            "edit",
            json!({"path":"readonly","edits":[{"oldText":"original","newText":"changed"}]}),
        ),
    ] {
        assert!(
            execute(
                name,
                args,
                root.path(),
                root.path(),
                &CancellationToken::new(),
                false
            )
            .await
            .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
    }
    std::fs::set_permissions(path, original_permissions).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn file_tools_preserve_symlinks_and_modes_and_replace_only_the_named_hardlink() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("target");
    std::fs::write(&target, "original").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o751)).unwrap();
    std::fs::hard_link(&target, root.path().join("hardlink")).unwrap();
    symlink("target", root.path().join("link")).unwrap();
    for (name, args, expected) in [
        (
            "write",
            json!({"path":"link","content":"written"}),
            "written",
        ),
        (
            "edit",
            json!({"path":"link","edits":[{"oldText":"written","newText":"edited"}]}),
            "edited",
        ),
    ] {
        execute(
            name,
            args,
            root.path(),
            root.path(),
            &CancellationToken::new(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), expected);
        assert_eq!(
            std::fs::read_link(root.path().join("link")).unwrap(),
            Path::new("target")
        );
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o751
        );
        assert_eq!(
            std::fs::read(root.path().join("hardlink")).unwrap(),
            b"original"
        );
    }

    symlink("missing/target", root.path().join("dangling")).unwrap();
    execute(
        "write",
        json!({"path":"dangling","content":"created"}),
        root.path(),
        root.path(),
        &CancellationToken::new(),
        false,
    )
    .await
    .unwrap();
    assert!(
        std::fs::symlink_metadata(root.path().join("dangling"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read(root.path().join("missing/target")).unwrap(),
        b"created"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn new_file_permissions_follow_normal_creation_and_umask() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("ordinary"), "ordinary").unwrap();
    execute(
        "write",
        json!({"path":"created","content":"created"}),
        root.path(),
        root.path(),
        &CancellationToken::new(),
        false,
    )
    .await
    .unwrap();
    let mode = |name| {
        std::fs::metadata(root.path().join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode("created"), mode("ordinary"));
}

#[cfg(unix)]
#[tokio::test]
async fn verified_writes_use_the_checked_target_instead_of_a_retargeted_link() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let inside = root.path().join("inside");
    std::fs::write(&inside, "before").unwrap();
    std::fs::write(outside.path().join("victim"), "safe").unwrap();
    std::os::unix::fs::symlink(&inside, root.path().join("link")).unwrap();
    let verified = crate::core::permissions::canonical(&root.path().join("link")).unwrap();
    // The permission check has finished; a concurrent writer now retargets the link.
    std::fs::remove_file(root.path().join("link")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("victim"), root.path().join("link")).unwrap();
    let output = execute_verified(
        "write",
        json!({"path":"link","content":"new"}),
        root.path(),
        root.path(),
        &CancellationToken::new(),
        false,
        Some(verified),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(&inside).unwrap(), "new");
    assert_eq!(
        std::fs::read_to_string(outside.path().join("victim")).unwrap(),
        "safe"
    );
    assert!(output.text.contains("link"), "{}", output.text);
}
