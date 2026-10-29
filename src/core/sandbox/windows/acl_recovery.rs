//! Workspace ACL lease with durable before/after images and live-peer sharing.
//! Never overwrite a descriptor modified outside Sparrow's lease.
use super::super::acl_journal::{ActiveShare, ControlLease, coordinate_root};
use super::*;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use windows_sys::Win32::{
    Foundation::ERROR_WRITE_FAULT,
    Security::{
        ACE_HEADER, AddAce,
        Authorization::{SE_OBJECT_TYPE, SetSecurityInfo as RawSetSecurityInfo},
        GetSecurityDescriptorControl, INHERITED_ACE, InitializeSecurityDescriptor,
        PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED, SECURITY_DESCRIPTOR,
        SetKernelObjectSecurity, SetSecurityDescriptorDacl, UNPROTECTED_DACL_SECURITY_INFORMATION,
    },
    System::SystemServices::SECURITY_DESCRIPTOR_REVISION,
};

thread_local! {
    static SETUP_LEASE: RefCell<Option<(String, ControlLease)>> = const { RefCell::new(None) };
}

/// Canonical security image ignoring only ACL buffer slack and Win32
/// `SE_DACL_AUTO_INHERITED` bookkeeping while preserving every ACE byte,
/// order, inheritance flag, mandatory label, and `SE_DACL_PROTECTED`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CanonicalImage {
    protected: bool,
    dacl: Option<Vec<Vec<u8>>>,
    label: Vec<Vec<u8>>,
}

fn file_identity(handle: HANDLE) -> Result<String> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    ensure!(
        unsafe { GetFileInformationByHandle(handle, &mut info) } != 0,
        "Cannot identify ACL recovery target: {}",
        io::Error::last_os_error()
    );
    Ok(format!(
        "{}:{}:{}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
    ))
}

fn read_aces(acl: *const ACL) -> Result<Vec<Vec<u8>>> {
    if acl.is_null() {
        return Ok(Vec::new());
    }
    let mut info: ACL_SIZE_INFORMATION = unsafe { zeroed() };
    ensure!(
        unsafe {
            GetAclInformation(
                acl,
                (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        } != 0,
        "GetAclInformation failed: {}",
        io::Error::last_os_error()
    );
    let mut aces = Vec::with_capacity(info.AceCount as usize);
    for index in 0..info.AceCount {
        let mut raw = null_mut();
        ensure!(
            unsafe { GetAce(acl, index, &mut raw) } != 0,
            "GetAce failed: {}",
            io::Error::last_os_error()
        );
        let len = unsafe { (*raw.cast::<ACE_HEADER>()).AceSize } as usize;
        ensure!(
            len >= size_of::<ACE_HEADER>(),
            "Invalid ACE length in security descriptor"
        );
        aces.push(unsafe { std::slice::from_raw_parts(raw.cast::<u8>(), len) }.to_vec());
    }
    Ok(aces)
}

fn build_acl(aces: &[Vec<u8>]) -> Result<Vec<u64>> {
    let payload: usize = aces.iter().map(Vec::len).sum();
    let total = size_of::<ACL>()
        .checked_add(payload)
        .context("ACL size overflow")?;
    ensure!(
        total <= u16::MAX as usize,
        "ACL exceeds Win32 u16 size limit"
    );
    let words = total.div_ceil(size_of::<u64>()).max(1);
    let mut storage = vec![0u64; words];
    let acl = storage.as_mut_ptr().cast::<ACL>();
    let acl_bytes = (words * size_of::<u64>()).min(u16::MAX as usize) as u32;
    ensure!(
        unsafe { InitializeAcl(acl, acl_bytes, ACL_REVISION) } != 0,
        "InitializeAcl failed: {}",
        io::Error::last_os_error()
    );
    for ace in aces {
        ensure!(
            unsafe {
                AddAce(
                    acl,
                    ACL_REVISION,
                    u32::MAX,
                    ace.as_ptr().cast(),
                    ace.len() as u32,
                )
            } != 0,
            "AddAce failed: {}",
            io::Error::last_os_error()
        );
    }
    Ok(storage)
}

#[cfg(test)]
pub(super) fn snapshot_path(path: &Path) -> Result<String> {
    let directory = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    snapshot(directory.as_raw_handle() as HANDLE)
}

pub(super) fn snapshot(handle: HANDLE) -> Result<String> {
    let mut dacl = null_mut();
    let mut sacl = null_mut();
    let mut descriptor = null_mut();
    let code = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            &mut sacl,
            &mut descriptor,
        )
    };
    ensure!(
        code == ERROR_SUCCESS,
        "Cannot read ACL recovery descriptor: {}",
        win32_error(code)
    );
    let owned = LocalMem::new(descriptor, "ACL recovery descriptor");
    let mut control = 0u16;
    let mut revision = 0u32;
    ensure!(
        unsafe { GetSecurityDescriptorControl(owned.ptr(), &mut control, &mut revision) } != 0,
        "Cannot read security descriptor control: {}",
        io::Error::last_os_error()
    );
    let image = CanonicalImage {
        protected: control & SE_DACL_PROTECTED != 0,
        dacl: if dacl.is_null() {
            None
        } else {
            Some(read_aces(dacl)?)
        },
        label: read_aces(sacl)?,
    };
    Ok(serde_json::to_string(&image)?)
}

fn write_raw_dacl(handle: HANDLE, dacl_ptr: *const ACL) -> Result<()> {
    let mut sd: SECURITY_DESCRIPTOR = unsafe { zeroed() };
    ensure!(
        unsafe {
            InitializeSecurityDescriptor(
                (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
                SECURITY_DESCRIPTOR_REVISION,
            )
        } != 0,
        "InitializeSecurityDescriptor failed: {}",
        io::Error::last_os_error()
    );
    ensure!(
        unsafe {
            SetSecurityDescriptorDacl((&mut sd as *mut SECURITY_DESCRIPTOR).cast(), 1, dacl_ptr, 0)
        } != 0,
        "SetSecurityDescriptorDacl failed: {}",
        io::Error::last_os_error()
    );
    ensure!(
        unsafe {
            SetKernelObjectSecurity(
                handle,
                DACL_SECURITY_INFORMATION,
                (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
            )
        } != 0,
        "SetKernelObjectSecurity(DACL) failed: {}",
        io::Error::last_os_error()
    );
    Ok(())
}

fn restore(handle: HANDLE, text: &str) -> Result<()> {
    let image: CanonicalImage =
        serde_json::from_str(text).context("Cannot decode ACL recovery image")?;
    let dacl_buf = image.dacl.as_deref().map(build_acl).transpose()?;
    // Passing a null SACL leaves an existing mandatory label intact; an initialized
    // 0-ACE ACL removes the Low mandatory label and propagates inheritance cleanly.
    let label_buf = build_acl(&image.label)?;
    let dacl_ptr = dacl_buf
        .as_ref()
        .map_or(null(), |buf| buf.as_ptr().cast::<ACL>());
    let label_ptr = label_buf.as_ptr().cast::<ACL>();
    let legacy_unprotected = !image.protected
        && image.dacl.as_ref().is_some_and(|aces| {
            !aces.is_empty()
                && aces
                    .iter()
                    .all(|ace| ace.get(1).copied().unwrap_or(0) & (INHERITED_ACE as u8) == 0)
        });
    if legacy_unprotected {
        // Clear SE_DACL_AUTO_INHERITED before Win32 auto-inheritance runs so
        // non-INHERITED_ACE entries from a legacy pre-sandbox descriptor are
        // not duplicated alongside parent-inherited ACEs.
        write_raw_dacl(handle, dacl_ptr)?;
    }
    // Do NOT pass PROTECTED_SACL_SECURITY_INFORMATION / UNPROTECTED_SACL_SECURITY_INFORMATION:
    // Windows requires SeSecurityPrivilege for SACL protection flags, whereas
    // LABEL_SECURITY_INFORMATION only requires WRITE_OWNER.
    let flags = DACL_SECURITY_INFORMATION
        | LABEL_SECURITY_INFORMATION
        | if image.protected {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
    let code = unsafe {
        RawSetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            flags,
            null_mut(),
            null_mut(),
            dacl_ptr,
            label_ptr,
        )
    };
    ensure!(
        code == ERROR_SUCCESS,
        "Cannot restore workspace ACL and mandatory label: {}",
        win32_error(code)
    );
    if legacy_unprotected {
        write_raw_dacl(handle, dacl_ptr)?;
    }
    Ok(())
}

/// Checks whether `current` could only have been produced from `before` by an
/// interrupted Sparrow sandbox setup (between `RawSetSecurityInfo` and `commit_mutation`).
fn is_uncommitted_sandbox_mutation(workspace: &Path, before: &str, current: &str) -> Result<bool> {
    let capability = workspace_capability_sid(workspace)?;
    let everyone = everyone_sid()?;
    let low = low_integrity_sid()?;
    let before_img: CanonicalImage = serde_json::from_str(before)?;
    let current_img: CanonicalImage = serde_json::from_str(current)?;
    if before_img.protected != current_img.protected {
        return Ok(false);
    }
    let filter_dacl = |aces: &[Vec<u8>]| -> Vec<Vec<u8>> {
        aces.iter()
            .filter_map(|ace| {
                if ace.len() < 8 {
                    return Some(ace.clone());
                }
                let header = unsafe { &*(ace.as_ptr().cast::<ACE_HEADER>()) };
                let mask = u32::from_le_bytes(ace[4..8].try_into().unwrap());
                let sid = ace[8..].as_ptr() as PSID;
                let is_sparrow = unsafe {
                    (header.AceType == ACCESS_ALLOWED_ACE_TYPE
                        && mask == FILE_ALL_ACCESS
                        && EqualSid(sid, capability.as_ptr()) != 0)
                        || (header.AceType == ACCESS_DENIED_ACE_TYPE
                            && mask == FILE_DELETE_CHILD
                            && EqualSid(sid, everyone.as_ptr()) != 0)
                };
                if is_sparrow {
                    None
                } else {
                    let mut normalized = ace.clone();
                    normalized[1] &= !(INHERITED_ACE as u8);
                    Some(normalized)
                }
            })
            .collect()
    };
    let is_sparrow_low_label = |ace: &[u8]| -> bool {
        if ace.len() < 8 {
            return false;
        }
        let header = unsafe { &*(ace.as_ptr().cast::<ACE_HEADER>()) };
        let mask = u32::from_le_bytes(ace[4..8].try_into().unwrap());
        let sid = ace[8..].as_ptr() as PSID;
        header.AceType == LOW_LABEL_ACE_TYPE
            && mask == SYSTEM_MANDATORY_LABEL_NO_WRITE_UP
            && unsafe { EqualSid(sid, low.as_ptr()) != 0 }
    };
    let before_dacl = before_img.dacl.as_deref().map(filter_dacl);
    let current_dacl = current_img.dacl.as_deref().map(filter_dacl);
    let label_ok = current_img.label == before_img.label
        || (current_img.label.len() == 1 && is_sparrow_low_label(&current_img.label[0]));
    Ok(before_dacl == current_dacl && label_ok)
}

/// Same binding as `SetSecurityInfo`. Records durable before/after images when
/// mutating the active workspace root handle; rejects mutations whose journal write fails.
pub(super) unsafe fn set_security_info(
    handle: HANDLE,
    kind: SE_OBJECT_TYPE,
    flags: u32,
    owner: PSID,
    group: PSID,
    dacl: *const ACL,
    sacl: *const ACL,
) -> u32 {
    if kind != SE_FILE_OBJECT {
        return unsafe { RawSetSecurityInfo(handle, kind, flags, owner, group, dacl, sacl) };
    }
    let matched = SETUP_LEASE.with(|slot| -> Result<bool> {
        let mut slot = slot.borrow_mut();
        let Some((expected_id, lease)) = slot.as_mut() else {
            return Ok(false);
        };
        if *expected_id != file_identity(handle)? {
            return Ok(false);
        }
        let before = snapshot(handle)?;
        lease.begin_mutation(before)?;
        Ok(true)
    });
    let tracked = match matched {
        Ok(tracked) => tracked,
        Err(error) => {
            eprintln!("ACL journal preparation failed; mutation rejected: {error:#}");
            return ERROR_WRITE_FAULT;
        }
    };
    let code = unsafe { RawSetSecurityInfo(handle, kind, flags, owner, group, dacl, sacl) };
    if tracked {
        let post = SETUP_LEASE.with(|slot| -> Result<()> {
            let mut slot = slot.borrow_mut();
            let (_, lease) = slot.as_mut().context("Missing active ACL setup lease")?;
            let current = snapshot(handle)?;
            if code == ERROR_SUCCESS {
                lease.commit_mutation(current)
            } else {
                lease.abort_unapplied(&current)
            }
        });
        if let Err(error) = post {
            eprintln!("ACL journal commit failed: {error:#}");
            if code == ERROR_SUCCESS {
                return ERROR_WRITE_FAULT;
            }
        }
    }
    code
}

pub(super) fn default_journal_dir() -> Result<PathBuf> {
    Ok(crate::paths::home()?.join(".local/state/sparrow/acl"))
}

pub(super) fn journal_path_in(journal_dir: &Path, workspace: &Path) -> PathBuf {
    let key = format!(
        "{:x}",
        Sha256::digest(workspace.to_string_lossy().to_lowercase().as_bytes())
    );
    journal_dir.join(format!("{key}.json"))
}

/// Recognize only the complete, explicit root policy installed by pre-journal
/// Sparrow. Never infer an original descriptor from arbitrary Low labels.
fn legacy_clean_image(workspace: &Path, text: &str) -> Result<Option<String>> {
    let mut image: CanonicalImage = serde_json::from_str(text)?;
    let capability = workspace_capability_sid(workspace)?;
    let everyone = everyone_sid()?;
    let low = low_integrity_sid()?;
    let matches = |ace: &[u8], kind: u8, mask: u32, sid: PSID| {
        let sid_len = unsafe { GetLengthSid(sid) } as usize;
        ace.len() == 8 + sid_len
            && ace[0] == kind
            && ace[1] == REQUIRED_INHERIT
            && u32::from_le_bytes(ace[4..8].try_into().unwrap()) == mask
            && unsafe { EqualSid(ace[8..].as_ptr() as PSID, sid) != 0 }
    };
    let Some(dacl) = image.dacl.as_mut() else {
        return Ok(None);
    };
    let grant = |ace: &Vec<u8>| {
        matches(
            ace,
            ACCESS_ALLOWED_ACE_TYPE,
            FILE_ALL_ACCESS,
            capability.as_ptr(),
        )
    };
    let deny = |ace: &Vec<u8>| {
        matches(
            ace,
            ACCESS_DENIED_ACE_TYPE,
            FILE_DELETE_CHILD,
            everyone.as_ptr(),
        )
    };
    if dacl.iter().filter(|ace| grant(ace)).count() != 1
        || dacl.iter().filter(|ace| deny(ace)).count() != 1
        || image.label.len() != 1
        || !matches(
            &image.label[0],
            LOW_LABEL_ACE_TYPE,
            SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
            low.as_ptr(),
        )
    {
        return Ok(None);
    }
    dacl.retain(|ace| !grant(ace) && !deny(ace));
    image.label.clear();
    Ok(Some(serde_json::to_string(&image)?))
}

/// Explicit migration for old releases which left no before-image journal.
/// Preserve the observed descriptor in a durable backup before removing only
/// the recognized Sparrow root rules and label. Normal leases must not silently
/// adopt this contaminated policy as their pre-sandbox baseline.
pub(crate) fn repair_legacy(workspace: &Path) -> Result<PathBuf> {
    let workspace = canonical_directory(workspace, "legacy sandbox workspace")?;
    let directory = OpenOptions::new()
        .access_mode(READ_CONTROL | WRITE_DAC | WRITE_OWNER | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&workspace)?;
    let handle = directory.as_raw_handle() as HANDLE;
    inspect_writable_root(handle, &workspace)?;
    verify_acl_capable_volume(handle, &workspace)?;
    let journal_dir = default_journal_dir()?;
    let journal_path = journal_path_in(&journal_dir, &workspace);
    let _topology = coordinate_root(&journal_dir, &workspace, &journal_path)?;
    let mut control = ControlLease::open(journal_path.clone(), file_identity(handle)?)?;
    ensure!(
        ActiveShare::no_live_peers_under_control(&journal_path)?,
        "Workspace has live sandbox helpers; stop them before repairing permissions"
    );
    if control.has_pending_changes() {
        control.recover(
            || snapshot(handle),
            |before, current| is_uncommitted_sandbox_mutation(&workspace, before, current),
            |before| restore(handle, before),
        )?;
    }
    let before = snapshot(handle)?;
    let clean = legacy_clean_image(&workspace, &before)?
        .context("Workspace does not have the complete legacy Sparrow ACL signature; refusing to change permissions")?;
    let backup = journal_dir.join(format!("legacy-backup-{}.json", uuid::Uuid::new_v4()));
    let mut stage = tempfile::NamedTempFile::new_in(&journal_dir)?;
    serde_json::to_writer(
        &mut stage,
        &serde_json::json!({"workspace":workspace,"identity":file_identity(handle)?,"descriptor":before}),
    )?;
    use std::io::Write;
    stage.write_all(b"\n")?;
    stage.as_file().sync_all()?;
    stage.persist(&backup).map_err(|error| error.error)?;
    // Journal the intended clean baseline and the verified legacy image, so a
    // crash during migration uses the same compare-before-restore protocol.
    ensure!(
        snapshot(handle)? == before,
        "Workspace permissions changed while preparing repair"
    );
    control.begin_mutation(clean)?;
    control.commit_mutation(before)?;
    control.recover(
        || snapshot(handle),
        |before, current| is_uncommitted_sandbox_mutation(&workspace, before, current),
        |before| restore(handle, before),
    )?;
    Ok(backup)
}

pub(super) struct Guard {
    workspace: PathBuf,
    directory: std::fs::File,
    identity: String,
    journal_path: PathBuf,
    active_share: Option<ActiveShare>,
    finished: bool,
}

impl Guard {
    pub fn enter(workspace: &Path, setup: impl FnOnce() -> Result<()>) -> Result<Self> {
        Self::enter_in(&default_journal_dir()?, workspace, setup)
    }

    pub fn enter_in(
        journal_dir: &Path,
        workspace: &Path,
        setup: impl FnOnce() -> Result<()>,
    ) -> Result<Self> {
        let directory = OpenOptions::new()
            .access_mode(READ_CONTROL | WRITE_DAC | WRITE_OWNER | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(workspace)
            .with_context(|| {
                format!(
                    "Cannot open sandbox workspace for ACL lease: {}",
                    workspace.display()
                )
            })?;
        let handle = directory.as_raw_handle() as HANDLE;
        inspect_writable_root(handle, workspace)?;
        verify_acl_capable_volume(handle, workspace)?;
        let identity = file_identity(handle)?;
        let journal_path = journal_path_in(journal_dir, workspace);
        let _topology = coordinate_root(journal_dir, workspace, &journal_path)?;

        let mut control = ControlLease::open(journal_path.clone(), identity.clone())?;
        let (active_share, sole_holder) = ActiveShare::acquire_under_control(&journal_path)?;
        if sole_holder
            && control.has_pending_changes()
            && let Err(error) = control.recover(
                || snapshot(handle),
                |before, current| is_uncommitted_sandbox_mutation(workspace, before, current),
                |before| restore(handle, before),
            )
        {
            let _ = active_share.release();
            return Err(error);
        }

        if sole_holder && !control.has_pending_changes() {
            ensure!(
                legacy_clean_image(workspace, &snapshot(handle)?)?.is_none(),
                "Legacy Sparrow sandbox permissions remain on {}. Stop older Sparrow instances, then run: sparrow repair-windows-sandbox \"{}\"",
                workspace.display(),
                workspace.display()
            );
        }

        SETUP_LEASE.with(|slot| -> Result<()> {
            ensure!(slot.borrow().is_none(), "Nested workspace ACL setup lease");
            *slot.borrow_mut() = Some((identity.clone(), control));
            Ok(())
        })?;

        let setup_result = setup();
        let control = SETUP_LEASE
            .with(|slot| slot.borrow_mut().take())
            .map(|(_, lease)| lease);

        if let Err(setup_error) = setup_result {
            if sole_holder && let Some(mut control) = control {
                let _ = control.recover(
                    || snapshot(handle),
                    |before, current| is_uncommitted_sandbox_mutation(workspace, before, current),
                    |before| restore(handle, before),
                );
            }
            let _ = active_share.release();
            return Err(setup_error);
        }
        drop(control);

        Ok(Self {
            workspace: workspace.to_path_buf(),
            directory,
            identity,
            journal_path,
            active_share: Some(active_share),
            finished: false,
        })
    }

    pub fn finish(&mut self) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let handle = self.directory.as_raw_handle() as HANDLE;
        let _topology = coordinate_root(
            self.journal_path
                .parent()
                .context("Missing ACL journal directory")?,
            &self.workspace,
            &self.journal_path,
        )?;
        let mut control = ControlLease::open(self.journal_path.clone(), self.identity.clone())?;
        if let Some(share) = self.active_share.take() {
            share.release()?;
        }
        if ActiveShare::no_live_peers_under_control(&self.journal_path)? {
            control.recover(
                || snapshot(handle),
                |before, current| is_uncommitted_sandbox_mutation(&self.workspace, before, current),
                |before| restore(handle, before),
            )?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn simulate_crash_leak_for_test(mut self) {
        self.finished = true;
        drop(self.active_share.take());
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Err(error) = self.finish() {
            eprintln!("Workspace ACL recovery required: {error:#}");
        }
    }
}
