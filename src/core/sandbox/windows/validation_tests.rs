//! Native Windows compatibility and persistent-ACL regression tests.
//! All mutations are confined to fresh local temporary directories. The
//! snapshot helpers are test infrastructure, NOT a general recovery utility.
use super::*;
use std::{fs::File, process::Command as StdCommand};
use windows_sys::Win32::Security::{
    ACE_HEADER, GetSecurityDescriptorControl, PROTECTED_DACL_SECURITY_INFORMATION,
    SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION,
};

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Snapshot {
    dacl: Vec<u32>,
    label: Vec<u32>,
    protected: bool,
}

fn security_file(path: &Path, writable: bool) -> File {
    OpenOptions::new()
        .access_mode(READ_CONTROL | if writable { WRITE_DAC | WRITE_OWNER } else { 0 })
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .unwrap_or_else(|error| panic!("open {}: {error}", path.display()))
}

fn copy_acl(acl: *mut ACL) -> Vec<u32> {
    if acl.is_null() {
        return Vec::new();
    }
    let bytes = unsafe { (*acl).AclSize } as usize;
    let mut storage = vec![0u32; bytes.div_ceil(size_of::<u32>())];
    unsafe {
        std::ptr::copy_nonoverlapping(acl.cast::<u8>(), storage.as_mut_ptr().cast(), bytes);
    }
    storage
}

fn acl_pointer(storage: &[u32]) -> *const ACL {
    if storage.is_empty() {
        null()
    } else {
        storage.as_ptr().cast()
    }
}

// Ignore ACL allocation slack and descriptor AUTO_INHERITED bookkeeping, but
// compare every ACE byte, its order/flags, and DACL inheritance protection.
fn entries(storage: &[u32]) -> Option<Vec<Vec<u8>>> {
    let acl = acl_pointer(storage);
    if acl.is_null() {
        return None;
    }
    let mut result = Vec::new();
    for index in 0..unsafe { (*acl).AceCount } {
        let mut ace = null_mut();
        assert_ne!(unsafe { GetAce(acl, index as u32, &mut ace) }, 0);
        let len = unsafe { (*ace.cast::<ACE_HEADER>()).AceSize } as usize;
        result.push(unsafe { std::slice::from_raw_parts(ace.cast::<u8>(), len) }.to_vec());
    }
    Some(result)
}

impl Snapshot {
    fn read(path: &Path) -> Self {
        let file = security_file(path, false);
        let mut dacl = null_mut();
        let mut label = null_mut();
        let mut descriptor = null_mut();
        assert_eq!(
            unsafe {
                GetSecurityInfo(
                    file.as_raw_handle() as HANDLE,
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    &mut dacl,
                    &mut label,
                    &mut descriptor,
                )
            },
            ERROR_SUCCESS
        );
        let owned = LocalMem::new(descriptor, "validation security descriptor");
        let mut control = 0;
        let mut revision = 0;
        assert_ne!(
            unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) },
            0
        );
        let result = Self {
            dacl: copy_acl(dacl),
            label: copy_acl(label),
            protected: control & SE_DACL_PROTECTED != 0,
        };
        drop(owned);
        result
    }

    fn restore(&self, path: &Path) {
        let file = security_file(path, true);
        let protection = if self.protected {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        assert_eq!(
            unsafe {
                SetSecurityInfo(
                    file.as_raw_handle() as HANDLE,
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION | protection,
                    null_mut(),
                    null_mut(),
                    acl_pointer(&self.dacl),
                    acl_pointer(&self.label),
                )
            },
            ERROR_SUCCESS,
            "restore {}",
            path.display()
        );
    }

    fn assert_matches(&self, path: &Path) {
        let after = Self::read(path);
        assert_eq!(
            entries(&after.dacl),
            entries(&self.dacl),
            "DACL {}",
            path.display()
        );
        assert_eq!(
            entries(&after.label),
            entries(&self.label),
            "label {}",
            path.display()
        );
        assert_eq!(
            after.protected,
            self.protected,
            "inheritance {}",
            path.display()
        );
    }
}

fn literal(path: &Path) -> String {
    child_path(path).to_string_lossy().replace('\'', "''")
}

#[test]
fn persistent_acl_changes_can_be_restored_from_a_pre_sandbox_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let nested = workspace.join("existing-directory");
    let existing = nested.join("existing.txt");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(&existing, "before").unwrap();
    let paths = [&workspace, &nested, &existing];
    let before: Vec<_> = paths.iter().map(|path| Snapshot::read(path)).collect();
    let backup = root.path().join("pre-sandbox-security.json");
    std::fs::write(&backup, serde_json::to_vec(&before).unwrap()).unwrap();
    let capability = workspace_capability_sid(&workspace.canonicalize().unwrap()).unwrap();
    let everyone = everyone_sid().unwrap();
    let low = low_integrity_sid().unwrap();
    // Identical to helper preparation, but no running child during restoration.
    secure_writable_root(
        &workspace,
        capability.as_ptr(),
        everyone.as_ptr(),
        low.as_ptr(),
    )
    .unwrap();
    let after_first = Snapshot::read(&workspace);
    assert_ne!(entries(&after_first.dacl), entries(&before[0].dacl));
    assert_ne!(entries(&after_first.label), entries(&before[0].label));
    for path in paths {
        let state = Snapshot::read(path);
        assert!(
            acl_has(
                acl_pointer(&state.dacl),
                ACCESS_ALLOWED_ACE_TYPE,
                capability.as_ptr(),
                FILE_ALL_ACCESS,
                0
            )
            .unwrap(),
            "capability {}",
            path.display()
        );
        assert!(
            acl_has(
                acl_pointer(&state.label),
                LOW_LABEL_ACE_TYPE,
                low.as_ptr(),
                SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
                0
            )
            .unwrap(),
            "low label {}",
            path.display()
        );
    }
    secure_writable_root(
        &workspace,
        capability.as_ptr(),
        everyone.as_ptr(),
        low.as_ptr(),
    )
    .unwrap();
    after_first.assert_matches(&workspace);
    // Reload the on-disk backup: recovery must not depend on the original
    // in-memory security descriptor or on a still-running helper.
    let before: Vec<Snapshot> = serde_json::from_slice(&std::fs::read(&backup).unwrap()).unwrap();
    // Parent first, then the exact snapshots of descendants: never blindly
    // reset a tree, which would destroy custom explicit/protected policies.
    for (path, snapshot) in paths.iter().zip(&before) {
        snapshot.restore(path);
    }
    for (path, snapshot) in paths.iter().zip(&before) {
        snapshot.assert_matches(path);
    }
    std::fs::write(&existing, "restored").unwrap();
    std::fs::remove_file(&existing).unwrap();
    std::fs::remove_dir(&nested).unwrap();
}

#[test]
fn restoring_the_root_removes_inherited_rules_from_existing_and_new_children() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let temp = root.path().join("private");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&temp).unwrap();
    let existing = workspace.join("existing.txt");
    std::fs::write(&existing, "before").unwrap();
    let original = Snapshot::read(&workspace);
    let existing_original = Snapshot::read(&existing);
    let code = run_confined(&HelperArgs {
        workspace: workspace.clone(),
        temp: temp.clone(),
        program: OsString::from("powershell.exe"),
        args: vec![
            OsString::from("-NoLogo"),
            OsString::from("-NoProfile"),
            OsString::from("-NonInteractive"),
            OsString::from("-Command"),
            OsString::from(format!(
                "$ErrorActionPreference='Stop'; Set-Content -LiteralPath '{}' -Value child",
                literal(&workspace.join("new.txt"))
            )),
        ],
    })
    .unwrap();
    assert_eq!(code, 0);
    let new = workspace.join("new.txt");
    assert!(new.is_file());
    original.restore(&workspace);
    original.assert_matches(&workspace);
    existing_original.assert_matches(&existing);
    // A newly created file has no pre-sandbox snapshot. Verify propagation
    // rather than assuming that restoring just the root also restores it.
    let capability = workspace_capability_sid(&workspace.canonicalize().unwrap()).unwrap();
    let low = low_integrity_sid().unwrap();
    let after = Snapshot::read(&new);
    assert!(
        !acl_has(
            acl_pointer(&after.dacl),
            ACCESS_ALLOWED_ACE_TYPE,
            capability.as_ptr(),
            FILE_ALL_ACCESS,
            0
        )
        .unwrap()
    );
    assert!(
        after.label.is_empty()
            || !acl_has(
                acl_pointer(&after.label),
                LOW_LABEL_ACE_TYPE,
                low.as_ptr(),
                SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
                0
            )
            .unwrap()
    );
    // Do not call run_confined here: it would prepare the workspace again and
    // invalidate the recovery check. Launch an otherwise identical Low token
    // directly; restoring the ACL/label must revoke its former write access.
    let temp_capability = temp_capability_sid(&temp.canonicalize().unwrap()).unwrap();
    let null_capability = null_capability_sid().unwrap();
    let token = create_sandbox_token(
        &[
            capability.as_ptr(),
            temp_capability.as_ptr(),
            null_capability.as_ptr(),
        ],
        low.as_ptr(),
    )
    .unwrap();
    let desktop = PrivateDesktop::new(capability.as_ptr(), low.as_ptr()).unwrap();
    let program = resolve_program(OsStr::new("powershell.exe")).unwrap();
    let args: Vec<_> = ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"].map(OsString::from)
        .into_iter().chain([OsString::from(format!(
            "$ErrorActionPreference='Stop'; try {{ Set-Content -LiteralPath '{}' -Value bad; exit 1 }} catch {{ exit 0 }}",
            literal(&existing)
        ))]).collect();
    let mut command_line = build_command_line(program.as_os_str(), &args).unwrap();
    assert_eq!(
        launch_child(token.raw(), &mut command_line, &temp, &desktop).unwrap(),
        0
    );
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "before");
}

#[test]
fn protected_child_and_custom_medium_label_round_trip_without_resetting_user_rules() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let protected = workspace.join("protected-child");
    std::fs::create_dir_all(&protected).unwrap();
    let medium = allocate_sid(&SECURITY_MANDATORY_LABEL_AUTHORITY, &[0x2000]).unwrap();
    let anonymous = allocate_sid(&SECURITY_NT_AUTHORITY, &[7]).unwrap();
    let directory = security_file(&workspace, true);
    let label = low_label_acl(medium.as_ptr()).unwrap();
    assert_eq!(
        unsafe {
            SetSecurityInfo(
                directory.as_raw_handle() as HANDLE,
                SE_FILE_OBJECT,
                LABEL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null(),
                label.as_ptr().cast(),
            )
        },
        ERROR_SUCCESS
    );
    let current = Snapshot::read(&workspace);
    apply_dacl_entries(
        directory.as_raw_handle() as HANDLE,
        SE_FILE_OBJECT,
        acl_pointer(&current.dacl),
        &[deny_entry(anonymous.as_ptr(), FILE_GENERIC_READ, 0)],
    )
    .unwrap();
    let mut child_policy = Snapshot::read(&protected);
    child_policy.protected = true;
    child_policy.restore(&protected);
    let original = Snapshot::read(&workspace);
    let child_original = Snapshot::read(&protected);
    assert!(child_original.protected);
    let capability = workspace_capability_sid(&workspace.canonicalize().unwrap()).unwrap();
    let everyone = everyone_sid().unwrap();
    let low = low_integrity_sid().unwrap();
    secure_writable_root(
        &workspace,
        capability.as_ptr(),
        everyone.as_ptr(),
        low.as_ptr(),
    )
    .unwrap();
    let child_after = Snapshot::read(&protected);
    assert_eq!(entries(&child_after.dacl), entries(&child_original.dacl));
    assert!(child_after.protected);
    let root_after = Snapshot::read(&workspace);
    assert!(
        acl_has(
            acl_pointer(&root_after.dacl),
            ACCESS_DENIED_ACE_TYPE,
            anonymous.as_ptr(),
            FILE_GENERIC_READ,
            0
        )
        .unwrap()
    );
    original.restore(&workspace);
    child_original.restore(&protected);
    original.assert_matches(&workspace);
    child_original.assert_matches(&protected);
}

#[test]
fn powershell_51_confines_unicode_and_space_paths_and_retains_read_access() {
    let root = tempfile::Builder::new()
        .prefix("sparrow Unicode 空格 ")
        .tempdir()
        .unwrap();
    let workspace = root.path().join("workspace 项目");
    let temp = root.path().join("private temp");
    let outside = root.path().join("outside.txt");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&temp).unwrap();
    std::fs::write(&outside, "readable").unwrap();
    let code = run_confined(&HelperArgs {
        workspace: workspace.clone(),
        temp,
        program: OsString::from("powershell.exe"),
        args: ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]
            .map(OsString::from)
            .into_iter()
            .chain([OsString::from(format!(
                "$ErrorActionPreference='Stop'; \
                 if ((Get-Content -LiteralPath '{}') -ne 'readable') {{ exit 1 }}; \
                 Set-Content -LiteralPath '{}' -Value inside -NoNewline; \
                 Set-Content -LiteralPath ($env:TEMP + '\\private.txt') -Value temp; \
                 try {{ Set-Content -LiteralPath '{}' -Value escape; exit 2 }} catch {{}}; exit 0",
                literal(&outside),
                literal(&workspace.join("inside.txt")),
                literal(&outside)
            ))])
            .collect(),
    })
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        std::fs::read_to_string(workspace.join("inside.txt")).unwrap(),
        "inside"
    );
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "readable");
}

#[test]
fn network_root_forms_are_rejected_before_running_a_child() {
    for path in [
        r"\\server\share\workspace",
        r"\\?\UNC\server\share\workspace",
    ] {
        assert!(reject_network_path(Path::new(path)).is_err(), "{path}");
    }
}

#[test]
fn helper_exit_restores_workspace_security_and_never_grants_its_sibling() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let temp = root.path().join("private");
    let sibling = root.path().join("sibling");
    let profile = root.path().join("profile");
    for path in [&workspace, &temp, &sibling, &profile] {
        std::fs::create_dir(path).unwrap();
    }
    let original = Snapshot::read(&workspace);
    let sibling_original = Snapshot::read(&sibling);
    let capability = workspace_capability_sid(&workspace.canonicalize().unwrap()).unwrap();
    let low = low_integrity_sid().unwrap();
    let mut child = StdCommand::new(helper_executable().unwrap());
    child.env("USERPROFILE", &profile).args([
        OsStr::new(RUNNER_ARG),
        OsStr::new("--workspace"),
        workspace.as_os_str(),
        OsStr::new("--temp"),
        temp.as_os_str(),
        OsStr::new("--"),
        OsStr::new("cmd.exe"),
        OsStr::new("/d"),
        OsStr::new("/c"),
        OsStr::new("exit 0"),
    ]);
    let output = child.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let after = Snapshot::read(&workspace);
    assert!(
        !acl_has(
            acl_pointer(&after.dacl),
            ACCESS_ALLOWED_ACE_TYPE,
            capability.as_ptr(),
            FILE_ALL_ACCESS,
            REQUIRED_INHERIT
        )
        .unwrap()
    );
    assert!(
        after.label.is_empty()
            || !acl_has(
                acl_pointer(&after.label),
                LOW_LABEL_ACE_TYPE,
                low.as_ptr(),
                SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
                0
            )
            .unwrap()
    );
    original.assert_matches(&workspace);
    sibling_original.assert_matches(&sibling);
}

#[test]
fn legacy_policy_is_rejected_as_a_baseline_and_explicit_repair_cleans_descendants() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let nested = workspace.join("target");
    std::fs::create_dir_all(&nested).unwrap();
    let existing = nested.join("existing.txt");
    std::fs::write(&existing, "before").unwrap();
    let canonical = workspace.canonicalize().unwrap();
    let anonymous = allocate_sid(&SECURITY_NT_AUTHORITY, &[7]).unwrap();
    let root_file = security_file(&canonical, true);
    let root_state = Snapshot::read(&canonical);
    apply_dacl_entries(
        root_file.as_raw_handle() as HANDLE,
        SE_FILE_OBJECT,
        acl_pointer(&root_state.dacl),
        &[deny_entry(anonymous.as_ptr(), FILE_GENERIC_READ, 0)],
    )
    .unwrap();
    let protected = workspace.join("protected");
    std::fs::create_dir(&protected).unwrap();
    let mut child_policy = Snapshot::read(&protected);
    child_policy.protected = true;
    child_policy.restore(&protected);
    let protected_before = acl_recovery::snapshot_path(&protected).unwrap();
    let original = acl_recovery::snapshot_path(&canonical).unwrap();
    let original_child = acl_recovery::snapshot_path(&existing).unwrap();
    let capability = workspace_capability_sid(&canonical).unwrap();
    let everyone = everyone_sid().unwrap();
    let low = low_integrity_sid().unwrap();
    // Pre-journal releases applied this policy without a Guard or before image.
    secure_writable_root(
        &canonical,
        capability.as_ptr(),
        everyone.as_ptr(),
        low.as_ptr(),
    )
    .unwrap();
    let created = nested.join("created.exe");
    std::fs::write(&created, "new artifact").unwrap();
    let contaminated = acl_recovery::snapshot_path(&canonical).unwrap();
    let rejected = acl_recovery::Guard::enter_in(&root.path().join("journals"), &canonical, || {
        panic!("must reject before setup")
    });
    assert!(
        rejected
            .err()
            .unwrap()
            .to_string()
            .contains("repair-windows-sandbox")
    );
    assert_eq!(
        acl_recovery::snapshot_path(&canonical).unwrap(),
        contaminated
    );
    let backup = repair_legacy(&canonical).unwrap();
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&backup).unwrap()).unwrap();
    assert_eq!(saved["descriptor"], contaminated);
    assert_eq!(acl_recovery::snapshot_path(&canonical).unwrap(), original);
    assert_eq!(
        acl_recovery::snapshot_path(&existing).unwrap(),
        original_child
    );
    assert_eq!(
        acl_recovery::snapshot_path(&protected).unwrap(),
        protected_before
    );
    let created_state = Snapshot::read(&created);
    assert!(
        !acl_has(
            acl_pointer(&created_state.dacl),
            ACCESS_ALLOWED_ACE_TYPE,
            capability.as_ptr(),
            FILE_ALL_ACCESS,
            0
        )
        .unwrap()
    );
    assert!(created_state.label.is_empty());
    // A subsequent normal sandbox lease must restore the clean baseline.
    let mut lease =
        acl_recovery::Guard::enter_in(&root.path().join("journals"), &canonical, || {
            secure_writable_root(
                &canonical,
                capability.as_ptr(),
                everyone.as_ptr(),
                low.as_ptr(),
            )
        })
        .unwrap();
    lease.finish().unwrap();
    assert_eq!(acl_recovery::snapshot_path(&canonical).unwrap(), original);
    assert!(
        repair_legacy(&canonical).is_err(),
        "clean or custom policies must not be reset"
    );
    std::fs::remove_file(backup).unwrap();
}

#[test]
fn abruptly_killed_helper_recovers_workspace_acl_on_next_sandbox_run() {
    use std::time::{Duration, Instant};

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let temp = root.path().join("private");
    let profile = root.path().join("profile");
    for path in [&workspace, &temp, &profile] {
        std::fs::create_dir(path).unwrap();
    }
    let original = Snapshot::read(&workspace);
    let canonical = workspace.canonicalize().unwrap();
    let capability = workspace_capability_sid(&canonical).unwrap();
    let journal =
        acl_recovery::journal_path_in(&profile.join(".local/state/sparrow/acl"), &canonical);

    let mut crashed = StdCommand::new(helper_executable().unwrap())
        .env("USERPROFILE", &profile)
        .args([
            OsStr::new(RUNNER_ARG),
            OsStr::new("--workspace"),
            workspace.as_os_str(),
            OsStr::new("--temp"),
            temp.as_os_str(),
            OsStr::new("--"),
            OsStr::new("powershell.exe"),
            OsStr::new("-NoLogo"),
            OsStr::new("-NoProfile"),
            OsStr::new("-NonInteractive"),
            OsStr::new("-Command"),
            OsStr::new("Start-Sleep -Seconds 30"),
        ])
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let state = Snapshot::read(&workspace);
        if journal.exists()
            && acl_has(
                acl_pointer(&state.dacl),
                ACCESS_ALLOWED_ACE_TYPE,
                capability.as_ptr(),
                FILE_ALL_ACCESS,
                REQUIRED_INHERIT,
            )
            .unwrap()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for sandbox helper to widen workspace ACL"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Hard-kill the helper with TerminateProcess so Drop / finish() cannot run.
    crashed.kill().unwrap();
    let _ = crashed.wait().unwrap();
    assert!(
        journal.exists(),
        "hard-killed helper must leave its durable ACL recovery journal"
    );

    let recovery = StdCommand::new(helper_executable().unwrap())
        .env("USERPROFILE", &profile)
        .args([
            OsStr::new(RUNNER_ARG),
            OsStr::new("--workspace"),
            workspace.as_os_str(),
            OsStr::new("--temp"),
            temp.as_os_str(),
            OsStr::new("--"),
            OsStr::new("cmd.exe"),
            OsStr::new("/d"),
            OsStr::new("/c"),
            OsStr::new("exit 0"),
        ])
        .output()
        .unwrap();
    assert!(
        recovery.status.success(),
        "{}",
        String::from_utf8_lossy(&recovery.stderr)
    );
    original.assert_matches(&workspace);
    assert!(
        !journal.exists(),
        "cleanly recovered ACL journal must be retired"
    );
}
