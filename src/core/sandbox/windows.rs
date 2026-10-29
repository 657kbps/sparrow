//! Windows workspace-write shell confinement.
//!
//! `configure` replaces the shell command with a small helper invocation in the
//! same executable. Before Tokio starts, `run_helper` builds a restricted token
//! and launches the original command with `CreateProcessAsUserW`.
//!
//! Confinement is kernel-enforced writes only:
//! - the token is write-restricted to three capability SIDs (a stable one
//!   scoped to the canonical workspace, a private one scoped to the session
//!   temp, and a constant one for the NUL device), the interactive logon SID
//!   that the inherited window station and desktop require, and Everyone for
//!   ordinary system devices such as BCrypt. Writes outside the labelled roots
//!   are therefore gated by the Low integrity mandatory label, not the DACL
//!   alone;
//! - each capability has an inheritable full-control ACE only on its matching
//!   root: the stable workspace SID on the workspace and the private SID on the
//!   session temp;
//! - the sandbox is Low integrity, with an inheritable Low mandatory label on
//!   those roots. It launches on a private Low desktop with the workspace
//!   capability; the interactive logon SID keeps the inherited window station
//!   and desktop usable;
//! - the token's default DACL gains the logon SID so the child can create its
//!   own process/thread objects. This does not grant writes to existing files.
//! - an inheritable `Everyone` deny for `FILE_DELETE_CHILD` prevents using a
//!   parent directory's delete-child permission to remove objects that were
//!   not explicitly granted delete access.
//!
//! Reads use the normal user token and are not restricted. Any setup failure is
//! returned to the caller, which exits without running the command; there is no
//! unconstrained fallback.

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString, c_void},
    fs::OpenOptions,
    io,
    mem::{size_of, zeroed},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use tokio::process::Command;
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_SUCCESS, HANDLE, HANDLE_FLAG_INHERIT, HLOCAL, INVALID_HANDLE_VALUE,
        LocalFree, SetHandleInformation,
    },
    Security::{
        ACL, ACL_REVISION, ACL_SIZE_INFORMATION, AclSizeInformation, AddMandatoryAce,
        AllocateAndInitializeSid,
        Authorization::{
            DENY_ACCESS, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetSecurityInfo, SE_FILE_OBJECT,
            SE_KERNEL_OBJECT, SE_WINDOW_OBJECT, SetEntriesInAclW, TRUSTEE_IS_SID,
            TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
        },
        CONTAINER_INHERIT_ACE, CreateRestrictedToken, DACL_SECURITY_INFORMATION,
        DISABLE_MAX_PRIVILEGE, EqualSid, FreeSid, GetAce, GetAclInformation, GetLengthSid,
        GetTokenInformation, INHERIT_ONLY_ACE, InitializeAcl, LABEL_SECURITY_INFORMATION,
        LUA_TOKEN, NO_PROPAGATE_INHERIT_ACE, OBJECT_INHERIT_ACE, PSECURITY_DESCRIPTOR, PSID,
        SECURITY_MANDATORY_LABEL_AUTHORITY, SECURITY_NT_AUTHORITY, SECURITY_WORLD_SID_AUTHORITY,
        SID_AND_ATTRIBUTES, SID_IDENTIFIER_AUTHORITY, SYSTEM_MANDATORY_LABEL_ACE,
        SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DEFAULT_DACL,
        TOKEN_DUPLICATE, TOKEN_GROUPS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenDefaultDacl,
        TokenIntegrityLevel, TokenLogonSid, WRITE_RESTRICTED,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE,
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetFileInformationByHandle,
        GetVolumeInformationByHandleW, OPEN_EXISTING, READ_CONTROL, SearchPathW, WRITE_DAC,
        WRITE_OWNER,
    },
    System::{
        Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
        Diagnostics::Debug::{
            CREATE_PROCESS_DEBUG_EVENT, ContinueDebugEvent, DEBUG_EVENT, DebugSetProcessKillOnExit,
            EXCEPTION_DEBUG_EVENT, EXIT_PROCESS_DEBUG_EVENT, LOAD_DLL_DEBUG_EVENT,
            WaitForDebugEvent,
        },
        Environment::{FreeEnvironmentStringsW, GetEnvironmentStringsW},
        IO::DeviceIoControl,
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        StationsAndDesktops::{CloseDesktop, CreateDesktopW, HDESK},
        SystemServices::{
            SE_GROUP_INTEGRITY, SECURITY_MANDATORY_LOW_RID, SYSTEM_MANDATORY_LABEL_ACE_TYPE,
            SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
            DEBUG_ONLY_THIS_PROCESS, GetCurrentProcess, INFINITE, OpenProcessToken,
            PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW,
            TerminateProcess,
        },
    },
};

const RUNNER_ARG: &str = "--sparrow-sandbox-runner";
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
const REQUIRED_INHERIT: u8 = (CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE) as u8;
const INHERIT_ONLY: u8 = INHERIT_ONLY_ACE as u8;
const NO_PROPAGATE: u8 = NO_PROPAGATE_INHERIT_ACE as u8;
const LOW_LABEL_ACE_TYPE: u8 = SYSTEM_MANDATORY_LABEL_ACE_TYPE as u8;
const DRIVE_REMOTE: u32 = 4;
const MAX_COMMAND_LINE: usize = 32_766;

#[cfg(test)]
use windows_sys::Win32::Security::Authorization::SetSecurityInfo;

mod acl_recovery;
pub(crate) use acl_recovery::repair_legacy;

/// Replace the shell command with `sparrow --sparrow-sandbox-runner ... -- <argv>`.
///
/// The caller must apply stdio, job isolation, and `kill_on_drop` after this
/// function: std/tokio expose no getters for them, so replacing the command is
/// the only way to redirect it through the helper.
pub(super) fn configure(command: &mut Command, workspace: &Path, temp: &Path) -> Result<()> {
    let std_command = command.as_std();
    let program = std_command.get_program().to_os_string();
    ensure!(!program.is_empty(), "Cannot sandbox an empty command");
    let args: Vec<OsString> = std_command.get_args().map(OsStr::to_os_string).collect();
    let cwd = std_command.get_current_dir().map(Path::to_path_buf);
    let env: Vec<(OsString, Option<OsString>)> = std_command
        .get_envs()
        .map(|(key, value)| (key.to_os_string(), value.map(OsStr::to_os_string)))
        .collect();

    let workspace = canonical_directory(workspace, "sandbox workspace")?;
    let temp = canonical_directory(temp, "sandbox temporary directory")?;
    let executable = helper_executable()?;

    let mut helper = Command::new(executable);
    helper
        .arg(RUNNER_ARG)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--temp")
        .arg(&temp)
        .arg("--")
        .arg(&program)
        .args(&args);
    if let Some(cwd) = cwd {
        helper.current_dir(cwd);
    }
    for (key, value) in env {
        match value {
            Some(value) => {
                helper.env(key, value);
            }
            None => {
                helper.env_remove(key);
            }
        }
    }
    *command = helper;
    Ok(())
}

/// Dispatch the helper before Tokio and normal CLI initialization.
/// Returns `Ok(None)` for an ordinary invocation.
pub(crate) fn run_helper() -> Result<Option<i32>> {
    let Some(args) = parse_helper_args(std::env::args_os().skip(1))? else {
        return Ok(None);
    };
    run_confined(&args).map(Some)
}

struct HelperArgs {
    workspace: PathBuf,
    temp: PathBuf,
    program: OsString,
    args: Vec<OsString>,
}

fn parse_helper_args(args: impl IntoIterator<Item = OsString>) -> Result<Option<HelperArgs>> {
    let mut args = args.into_iter();
    if args.next().as_deref() != Some(OsStr::new(RUNNER_ARG)) {
        return Ok(None);
    }
    let mut workspace = None;
    let mut temp = None;
    loop {
        let flag = args
            .next()
            .context("Sandbox helper arguments are incomplete")?;
        if flag == OsStr::new("--workspace") {
            ensure!(workspace.is_none(), "Duplicate sandbox helper --workspace");
            workspace = Some(PathBuf::from(
                args.next()
                    .context("Sandbox helper --workspace requires a path")?,
            ));
        } else if flag == OsStr::new("--temp") {
            ensure!(temp.is_none(), "Duplicate sandbox helper --temp");
            temp = Some(PathBuf::from(
                args.next()
                    .context("Sandbox helper --temp requires a path")?,
            ));
        } else if flag == OsStr::new("--") {
            break;
        } else {
            bail!("Unexpected sandbox helper argument: {:?}", flag);
        }
    }
    let workspace = workspace.context("Sandbox helper is missing --workspace")?;
    let temp = temp.context("Sandbox helper is missing --temp")?;
    let program = args
        .next()
        .context("Sandbox helper is missing the command to run")?;
    ensure!(!program.is_empty(), "Sandbox helper command is empty");
    Ok(Some(HelperArgs {
        workspace,
        temp,
        program,
        args: args.collect(),
    }))
}

fn run_confined(helper: &HelperArgs) -> Result<i32> {
    let workspace = canonical_directory(&helper.workspace, "sandbox workspace")?;
    let temp = canonical_directory(&helper.temp, "sandbox temporary directory")?;
    let workspace_capability = workspace_capability_sid(&workspace)?;
    let temp_capability = temp_capability_sid(&temp)?;
    let null_capability = null_capability_sid()?;
    let low_integrity = low_integrity_sid()?;
    let everyone = everyone_sid()?;
    let token = create_sandbox_token(
        &[
            workspace_capability.as_ptr(),
            temp_capability.as_ptr(),
            null_capability.as_ptr(),
        ],
        low_integrity.as_ptr(),
    )?;

    let mut workspace_acl = acl_recovery::Guard::enter(&workspace, || {
        secure_writable_root(
            &workspace,
            workspace_capability.as_ptr(),
            everyone.as_ptr(),
            low_integrity.as_ptr(),
        )
    })?;
    let result = (|| -> Result<i32> {
        if temp != workspace {
            secure_writable_root(
                &temp,
                temp_capability.as_ptr(),
                everyone.as_ptr(),
                low_integrity.as_ptr(),
            )?;
        }
        allow_null_device(null_capability.as_ptr());

        let desktop = PrivateDesktop::new(workspace_capability.as_ptr(), low_integrity.as_ptr())?;
        let program = resolve_program(&helper.program)?;
        let mut command_line = build_command_line(program.as_os_str(), &helper.args)?;
        launch_child(token.raw(), &mut command_line, &temp, &desktop)
    })();
    let cleanup = workspace_acl.finish();
    match (result, cleanup) {
        (Ok(code), Ok(())) => Ok(code),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(cleanup_error)) => Err(cleanup_error),
        (Err(error), Err(cleanup_error)) => Err(error.context(format!(
            "Additionally failed to restore workspace ACL: {cleanup_error:#}"
        ))),
    }
}

/// The helper must be the Sparrow CLI itself so `main` can dispatch
/// [`run_helper`] before Tokio starts.
fn helper_executable() -> Result<PathBuf> {
    let current = std::env::current_exe().context("Cannot locate the Sparrow executable")?;
    // `cargo test` runs the libtest harness from `target/<profile>/deps`, so
    // `current_exe` is not the CLI. Resolve the sibling CLI instead and fail
    // closed when it has not been built; production stays on current_exe.
    #[cfg(test)]
    {
        let resolved = sibling_cli_path(&current);
        if resolved != current {
            ensure!(
                resolved.is_file(),
                "Cannot run the sandbox helper: build the sparrow CLI first (missing {})",
                resolved.display()
            );
        }
        Ok(resolved)
    }
    #[cfg(not(test))]
    {
        Ok(current)
    }
}

#[cfg(test)]
fn sibling_cli_path(current: &Path) -> PathBuf {
    let Some(directory) = current.parent() else {
        return current.to_path_buf();
    };
    if directory.file_name() != Some(OsStr::new("deps")) {
        return current.to_path_buf();
    }
    let Some(profile) = directory.parent() else {
        return current.to_path_buf();
    };
    profile.join("sparrow.exe")
}

/// App Execution Aliases (notably Store-installed pwsh) are activation stubs,
/// not ordinary executables. CreateProcessAsUser cannot activate the stub with
/// a Low token: resolve its bounded reparse payload without ever executing a
/// discovery command at the caller's unrestricted integrity level.
fn resolve_program(program: &OsStr) -> Result<PathBuf> {
    let name = to_wide(program);
    let extension = to_wide(OsStr::new(".exe"));
    let needed = unsafe {
        SearchPathW(
            null(),
            name.as_ptr(),
            extension.as_ptr(),
            0,
            null_mut(),
            null_mut(),
        )
    };
    ensure!(
        needed != 0,
        "Cannot locate sandbox shell {:?}: {}",
        program,
        io::Error::last_os_error()
    );
    let mut path = vec![0u16; needed as usize + 1];
    let len = unsafe {
        SearchPathW(
            null(),
            name.as_ptr(),
            extension.as_ptr(),
            path.len() as u32,
            path.as_mut_ptr(),
            null_mut(),
        )
    };
    ensure!(
        len != 0 && (len as usize) < path.len(),
        "Cannot resolve sandbox executable path"
    );
    let mut path = PathBuf::from(OsString::from_wide(&path[..len as usize]));
    for _ in 0..8 {
        let file = OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(&path)
            .with_context(|| format!("Cannot inspect executable {}", path.display()))?;
        let mut buffer = [0u8; 16 * 1024];
        let mut returned = 0u32;
        // FSCTL_GET_REPARSE_POINT, from winioctl.h.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle().cast(),
                0x0009_00a8,
                null(),
                0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut returned,
                null_mut(),
            )
        };
        if ok == 0 {
            // ERROR_NOT_A_REPARSE_POINT means an ordinary executable. Any
            // other error is a setup failure, never permission to launch a stub.
            let error = io::Error::last_os_error();
            ensure!(
                error.raw_os_error() == Some(4390),
                "Cannot inspect executable reparse data: {error}"
            );
            return Ok(path);
        }
        let data = &buffer[..returned as usize];
        if let Some(target) = app_alias_target(data)? {
            path = target;
        } else {
            return std::fs::canonicalize(&path).context("Cannot resolve executable link");
        }
    }
    bail!("Too many executable alias links")
}
fn app_alias_target(data: &[u8]) -> Result<Option<PathBuf>> {
    ensure!(data.len() >= 8, "Truncated executable reparse data");
    let tag = u32::from_le_bytes(data[..4].try_into().unwrap());
    if tag != 0x8000_001b {
        return Ok(None);
    } // IO_REPARSE_TAG_APPEXECLINK
    let length = u16::from_le_bytes(data[4..6].try_into().unwrap()) as usize;
    ensure!(
        length >= 4 && length + 8 <= data.len() && length.is_multiple_of(2),
        "Invalid App Execution Alias payload"
    );
    ensure!(
        u32::from_le_bytes(data[8..12].try_into().unwrap()) == 3,
        "Unsupported App Execution Alias version"
    );
    let units: Vec<u16> = data[12..8 + length]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|bytes| u16::from_le_bytes(*bytes))
        .collect();
    let strings: Vec<_> = units.split(|unit| *unit == 0).collect();
    let target = strings
        .get(2)
        .context("Missing App Execution Alias target")?;
    ensure!(!target.is_empty(), "Empty App Execution Alias target");
    let path = PathBuf::from(OsString::from_wide(target));
    ensure!(
        path.is_absolute(),
        "App Execution Alias target must be absolute"
    );
    Ok(Some(path))
}

fn canonical_directory(path: &Path, label: &str) -> Result<PathBuf> {
    let canonical = std::fs::canonicalize(path)
        .with_context(|| format!("Cannot resolve {label}: {}", path.display()))?;
    ensure!(
        canonical.is_dir(),
        "The {label} is not a directory: {}",
        canonical.display()
    );
    Ok(canonical)
}

/// One stable capability SID per writable root, derived from a labelled hash
/// of the canonical root path. The workspace SID therefore recurs across
/// sessions (one permanent ACE per root, never an ever-growing list), while the
/// private temp SID is scoped to the session temp path and disappears with it.
/// The NUL device uses a constant SID for the same reason.
fn workspace_capability_sid(workspace: &Path) -> Result<OwnedSid> {
    capability_sid(b"workspace", workspace.as_os_str())
}

fn temp_capability_sid(temp: &Path) -> Result<OwnedSid> {
    capability_sid(b"temp", temp.as_os_str())
}

fn null_capability_sid() -> Result<OwnedSid> {
    capability_sid(b"null-device", OsStr::new(""))
}

fn capability_sid(role: &[u8], path: &OsStr) -> Result<OwnedSid> {
    let mut hasher = Sha256::new();
    hasher.update(b"sparrow/windows/write-sandbox/capability/v2\0");
    hasher.update((role.len() as u64).to_le_bytes());
    hasher.update(role);
    let units: Vec<u16> = path.encode_wide().collect();
    hasher.update((units.len() as u64).to_le_bytes());
    for unit in units {
        hasher.update(unit.to_le_bytes());
    }
    let digest = hasher.finalize();
    let mut sub_authorities = [0u32; 5];
    sub_authorities[0] = 21;
    for (index, chunk) in digest[..16].as_chunks::<4>().0.iter().enumerate() {
        sub_authorities[index + 1] = u32::from_le_bytes(*chunk);
    }
    allocate_sid(&SECURITY_NT_AUTHORITY, &sub_authorities)
}

fn low_integrity_sid() -> Result<OwnedSid> {
    allocate_sid(
        &SECURITY_MANDATORY_LABEL_AUTHORITY,
        &[SECURITY_MANDATORY_LOW_RID as u32],
    )
}

fn everyone_sid() -> Result<OwnedSid> {
    allocate_sid(&SECURITY_WORLD_SID_AUTHORITY, &[0])
}

fn allocate_sid(authority: &SID_IDENTIFIER_AUTHORITY, sub_authorities: &[u32]) -> Result<OwnedSid> {
    ensure!(
        !sub_authorities.is_empty() && sub_authorities.len() <= 8,
        "Invalid SID sub-authority count"
    );
    let mut values = [0u32; 8];
    values[..sub_authorities.len()].copy_from_slice(sub_authorities);
    let mut sid: PSID = null_mut();
    let ok = unsafe {
        AllocateAndInitializeSid(
            authority,
            sub_authorities.len() as u8,
            values[0],
            values[1],
            values[2],
            values[3],
            values[4],
            values[5],
            values[6],
            values[7],
            &mut sid,
        )
    };
    if ok == 0 {
        bail!(
            "AllocateAndInitializeSid failed: {}",
            io::Error::last_os_error()
        );
    }
    ensure!(
        !sid.is_null(),
        "AllocateAndInitializeSid returned a null SID"
    );
    Ok(OwnedSid(sid))
}

fn create_sandbox_token(restricting: &[PSID], low_integrity: PSID) -> Result<OwnedHandle> {
    ensure!(
        !restricting.is_empty(),
        "The sandbox token needs a write capability"
    );
    let mut base_raw: HANDLE = null_mut();
    // TOKEN_ADJUST_DEFAULT is required to set the duplicated token's integrity
    // level; CreateRestrictedToken hands back a token with TOKEN_ALL_ACCESS.
    let base_access = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT;
    if unsafe { OpenProcessToken(GetCurrentProcess(), base_access, &mut base_raw) } == 0 {
        bail!("OpenProcessToken failed: {}", io::Error::last_os_error());
    }
    let base = OwnedHandle::new(base_raw, "base process token")?;
    // The interactive logon SID is required by the inherited window station /
    // desktop. Everyone is required for ordinary system objects: without it,
    // PowerShell fails in DLL initialization loading BCrypt (STATUS_DLL_INIT_FAILED).
    // Those restricting SIDs mean the DACL no longer fences writes by itself;
    // the Low integrity mandatory label (write-up denied) is what keeps normal
    // user files outside the labelled roots unwritable. Any location that grants
    // Everyone write *and* does not enforce a Medium-or-higher integrity label
    // (for example a non-NTFS volume) is outside this boundary. See docs/sandbox.md.
    let mut group_bytes = 0u32;
    unsafe {
        GetTokenInformation(base.raw(), TokenLogonSid, null_mut(), 0, &mut group_bytes);
    }
    ensure!(
        group_bytes as usize >= size_of::<TOKEN_GROUPS>(),
        "Cannot size the logon SID: {}",
        io::Error::last_os_error()
    );
    let mut group_storage = vec![0u64; (group_bytes as usize).div_ceil(size_of::<u64>())];
    if unsafe {
        GetTokenInformation(
            base.raw(),
            TokenLogonSid,
            group_storage.as_mut_ptr().cast(),
            group_bytes,
            &mut group_bytes,
        )
    } == 0
    {
        bail!("Cannot read the logon SID: {}", io::Error::last_os_error());
    }
    let groups = unsafe { &*group_storage.as_ptr().cast::<TOKEN_GROUPS>() };
    ensure!(groups.GroupCount == 1, "Expected one interactive logon SID");
    let everyone = everyone_sid()?;
    let mut restricted_sids: Vec<SID_AND_ATTRIBUTES> = restricting
        .iter()
        .map(|sid| SID_AND_ATTRIBUTES {
            Sid: *sid,
            Attributes: 0,
        })
        .collect();
    restricted_sids.push(SID_AND_ATTRIBUTES {
        Sid: groups.Groups[0].Sid,
        Attributes: 0,
    });
    restricted_sids.push(SID_AND_ATTRIBUTES {
        Sid: everyone.as_ptr(),
        Attributes: 0,
    });
    let mut token_raw: HANDLE = null_mut();
    let flags = DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED;
    if unsafe {
        CreateRestrictedToken(
            base.raw(),
            flags,
            0,
            null(),
            0,
            null(),
            restricted_sids.len() as u32,
            restricted_sids.as_ptr(),
            &mut token_raw,
        )
    } == 0
    {
        bail!(
            "CreateRestrictedToken failed: {}",
            io::Error::last_os_error()
        );
    }
    let token = OwnedHandle::new(token_raw, "restricted sandbox token")?;
    // A restricted child must be able to initialize/access its own process,
    // threads and synchronization objects. Preserve the inherited default ACL
    // and add the logon SID (also in the restricting list); this is not a grant
    // on existing filesystem objects outside the writable roots.
    let mut acl_bytes = 0u32;
    unsafe {
        GetTokenInformation(token.raw(), TokenDefaultDacl, null_mut(), 0, &mut acl_bytes);
    }
    ensure!(
        acl_bytes as usize >= size_of::<TOKEN_DEFAULT_DACL>(),
        "Cannot size token default ACL"
    );
    let mut acl_storage = vec![0u64; (acl_bytes as usize).div_ceil(size_of::<u64>())];
    if unsafe {
        GetTokenInformation(
            token.raw(),
            TokenDefaultDacl,
            acl_storage.as_mut_ptr().cast(),
            acl_bytes,
            &mut acl_bytes,
        )
    } == 0
    {
        bail!(
            "Cannot read token default ACL: {}",
            io::Error::last_os_error()
        );
    }
    let old_acl = unsafe { &*acl_storage.as_ptr().cast::<TOKEN_DEFAULT_DACL>() };
    let entry = grant_entry(groups.Groups[0].Sid, 0x1000_0000, 0); // GENERIC_ALL
    let mut new_acl = null_mut();
    let code = unsafe { SetEntriesInAclW(1, &entry, old_acl.DefaultDacl, &mut new_acl) };
    ensure!(
        code == ERROR_SUCCESS && !new_acl.is_null(),
        "Cannot prepare token default ACL: {}",
        win32_error(code)
    );
    let new_acl = LocalMem::new(new_acl.cast(), "token default ACL");
    let info = TOKEN_DEFAULT_DACL {
        DefaultDacl: new_acl.ptr().cast(),
    };
    if unsafe {
        SetTokenInformation(
            token.raw(),
            TokenDefaultDacl,
            (&info as *const TOKEN_DEFAULT_DACL).cast(),
            size_of::<TOKEN_DEFAULT_DACL>() as u32,
        )
    } == 0
    {
        bail!(
            "Cannot set token default ACL: {}",
            io::Error::last_os_error()
        );
    }
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: low_integrity,
            Attributes: SE_GROUP_INTEGRITY as u32,
        },
    };
    if unsafe {
        SetTokenInformation(
            token.raw(),
            TokenIntegrityLevel,
            (&label as *const TOKEN_MANDATORY_LABEL).cast(),
            size_of::<TOKEN_MANDATORY_LABEL>() as u32,
        )
    } == 0
    {
        bail!(
            "SetTokenInformation(TokenIntegrityLevel) failed: {}",
            io::Error::last_os_error()
        );
    }
    Ok(token)
}

fn secure_writable_root(
    path: &Path,
    capability: PSID,
    everyone: PSID,
    low_integrity: PSID,
) -> Result<()> {
    let directory = OpenOptions::new()
        .access_mode(READ_CONTROL | WRITE_DAC | WRITE_OWNER | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .with_context(|| {
            format!(
                "Cannot open the sandbox directory for ACL setup: {}",
                path.display()
            )
        })?;
    let handle = directory.as_raw_handle() as HANDLE;
    inspect_writable_root(handle, path)?;
    verify_acl_capable_volume(handle, path)?;
    ensure_writable_root_security(handle, capability, everyone, low_integrity)
}

fn inspect_writable_root(handle: HANDLE, path: &Path) -> Result<()> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        bail!(
            "Cannot inspect sandbox directory {}: {}",
            path.display(),
            io::Error::last_os_error()
        );
    }
    ensure!(
        info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
        "The sandbox writable root is not a directory: {}",
        path.display()
    );
    ensure!(
        info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "The sandbox writable root is a reparse point; refusing to widen it: {}",
        path.display()
    );
    Ok(())
}

fn verify_acl_capable_volume(handle: HANDLE, path: &Path) -> Result<()> {
    let mut filesystem = [0u16; 32];
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            handle,
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            filesystem.as_mut_ptr(),
            filesystem.len() as u32,
        )
    };
    if ok == 0 {
        bail!(
            "Cannot verify the filesystem for sandbox root {}: {}",
            path.display(),
            io::Error::last_os_error()
        );
    }
    let filesystem = wide_to_string(&filesystem);
    ensure!(
        filesystem.eq_ignore_ascii_case("NTFS") || filesystem.eq_ignore_ascii_case("ReFS"),
        "The sandbox requires NTFS or ReFS for {}; found {}. Enable Full Access to run without confinement",
        path.display(),
        filesystem
    );
    reject_network_path(path)
}

fn reject_network_path(path: &Path) -> Result<()> {
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    if units.starts_with(&['\\' as u16, '\\' as u16])
        && !units.starts_with(&['\\' as u16, '\\' as u16, '?' as u16, '\\' as u16])
    {
        bail!(
            "The sandbox does not support UNC paths: {}. Enable Full Access to run without confinement",
            path.display()
        );
    }
    if units.len() >= 8
        && units[4] == 'U' as u16
        && units[5] == 'N' as u16
        && units[6] == 'C' as u16
    {
        bail!(
            "The sandbox does not support network paths: {}. Enable Full Access to run without confinement",
            path.display()
        );
    }
    if units.len() >= 7
        && (units[4] >= 'A' as u16 && units[4] <= 'Z' as u16
            || units[4] >= 'a' as u16 && units[4] <= 'z' as u16)
        && units[5] == ':' as u16
    {
        let root = [units[4], ':' as u16, '\\' as u16, 0];
        if unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOTE {
            bail!(
                "The sandbox does not support network drives: {}. Enable Full Access to run without confinement",
                path.display()
            );
        }
    }
    Ok(())
}

fn wide_to_string(buffer: &[u16]) -> String {
    let len = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..len])
}

fn ensure_low_label(
    handle: HANDLE,
    object_type: windows_sys::Win32::Security::Authorization::SE_OBJECT_TYPE,
    low_integrity: PSID,
) -> Result<()> {
    let mut sacl: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    let code = unsafe {
        GetSecurityInfo(
            handle,
            object_type,
            LABEL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sacl,
            &mut descriptor,
        )
    };
    if code != ERROR_SUCCESS {
        bail!(
            "GetSecurityInfo(mandatory label) failed: {}",
            win32_error(code)
        );
    }
    let descriptor = LocalMem::new(descriptor, "mandatory label descriptor");
    if !sacl.is_null()
        && acl_has(
            sacl,
            LOW_LABEL_ACE_TYPE,
            low_integrity,
            SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
            REQUIRED_INHERIT,
        )?
    {
        drop(descriptor);
        return Ok(());
    }

    let label_storage = low_label_acl(low_integrity)?;
    let label_acl = label_storage.as_ptr() as *const ACL;
    let code = unsafe {
        acl_recovery::set_security_info(
            handle,
            object_type,
            LABEL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null(),
            label_acl,
        )
    };
    if code != ERROR_SUCCESS {
        bail!(
            "SetSecurityInfo(mandatory label) failed: {}",
            win32_error(code)
        );
    }
    drop(descriptor);
    Ok(())
}

fn low_label_acl(low_integrity: PSID) -> Result<Vec<u64>> {
    let sid_len = unsafe { GetLengthSid(low_integrity) } as usize;
    let bytes = size_of::<ACL>() + size_of::<SYSTEM_MANDATORY_LABEL_ACE>() + sid_len;
    let mut storage = vec![0u64; bytes.div_ceil(size_of::<u64>())];
    let acl = storage.as_mut_ptr() as *mut ACL;
    let acl_size = (storage.len() * size_of::<u64>()) as u32;
    if unsafe { InitializeAcl(acl, acl_size, ACL_REVISION) } == 0 {
        bail!("InitializeAcl failed: {}", io::Error::last_os_error());
    }
    if unsafe {
        AddMandatoryAce(
            acl,
            ACL_REVISION,
            CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE,
            SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
            low_integrity,
        )
    } == 0
    {
        bail!("AddMandatoryAce failed: {}", io::Error::last_os_error());
    }
    Ok(storage)
}

fn ensure_writable_root_security(
    handle: HANDLE,
    capability: PSID,
    everyone: PSID,
    low_integrity: PSID,
) -> Result<()> {
    let mut dacl: *mut ACL = null_mut();
    let mut sacl: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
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
    if code != ERROR_SUCCESS {
        bail!(
            "GetSecurityInfo(writable root) failed: {}",
            win32_error(code)
        );
    }
    let descriptor = LocalMem::new(descriptor, "writable root security descriptor");
    ensure!(
        !dacl.is_null(),
        "The sandbox writable root has no DACL; refusing to replace it"
    );

    let has_label = !sacl.is_null()
        && acl_has(
            sacl,
            LOW_LABEL_ACE_TYPE,
            low_integrity,
            SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
            REQUIRED_INHERIT,
        )?;
    let has_grant = acl_has(
        dacl,
        ACCESS_ALLOWED_ACE_TYPE,
        capability,
        FILE_ALL_ACCESS,
        REQUIRED_INHERIT,
    )?;
    let has_deny = acl_has(
        dacl,
        ACCESS_DENIED_ACE_TYPE,
        everyone,
        FILE_DELETE_CHILD,
        REQUIRED_INHERIT,
    )?;
    if has_label && has_grant && has_deny {
        drop(descriptor);
        return Ok(());
    }

    let mut entries = Vec::with_capacity(2);
    if !has_grant {
        entries.push(grant_entry(
            capability,
            FILE_ALL_ACCESS,
            CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE,
        ));
    }
    if !has_deny {
        entries.push(deny_entry(
            everyone,
            FILE_DELETE_CHILD,
            CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE,
        ));
    }

    let merged_dacl = if entries.is_empty() {
        None
    } else {
        let mut new_dacl: *mut ACL = null_mut();
        let code = unsafe {
            SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), dacl, &mut new_dacl)
        };
        if code != ERROR_SUCCESS {
            bail!("SetEntriesInAclW failed: {}", win32_error(code));
        }
        ensure!(!new_dacl.is_null(), "SetEntriesInAclW returned a null DACL");
        Some(LocalMem::new(new_dacl.cast(), "new DACL"))
    };
    let dacl_ptr = merged_dacl
        .as_ref()
        .map_or(dacl as *const ACL, |mem| mem.ptr() as *const ACL);

    let label_storage = if has_label {
        None
    } else {
        Some(low_label_acl(low_integrity)?)
    };
    let label_ptr = label_storage
        .as_ref()
        .map_or(null(), |storage| storage.as_ptr() as *const ACL);

    // Always include DACL_SECURITY_INFORMATION alongside LABEL_SECURITY_INFORMATION:
    // Win32 SetSecurityInfo with LABEL_SECURITY_INFORMATION alone strips INHERITED_ACE
    // from the existing DACL.
    let flags = DACL_SECURITY_INFORMATION
        | if has_label {
            0
        } else {
            LABEL_SECURITY_INFORMATION
        };
    let code = unsafe {
        acl_recovery::set_security_info(
            handle,
            SE_FILE_OBJECT,
            flags,
            null_mut(),
            null_mut(),
            dacl_ptr,
            label_ptr,
        )
    };
    drop(descriptor);
    if code != ERROR_SUCCESS {
        bail!(
            "SetSecurityInfo(writable root) failed: {}",
            win32_error(code)
        );
    }
    Ok(())
}

fn allow_null_device(capability: PSID) {
    let path = to_wide(OsStr::new(r"\\.\NUL"));
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            READ_CONTROL | WRITE_DAC,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null_mut(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return;
    }
    let handle = OwnedHandle(handle);
    let mut dacl: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    let code = unsafe {
        GetSecurityInfo(
            handle.raw(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    };
    if code != ERROR_SUCCESS {
        return;
    }
    let descriptor = LocalMem::new(descriptor, "NUL DACL descriptor");
    if dacl.is_null() {
        return;
    }
    let mask = FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE;
    if let Ok(true) = acl_has(dacl, ACCESS_ALLOWED_ACE_TYPE, capability, mask, 0) {
        return;
    }
    let entries = [grant_entry(capability, mask, 0)];
    let _ = apply_dacl_entries(handle.raw(), SE_KERNEL_OBJECT, dacl, &entries);
    drop(descriptor);
}

fn grant_entry(sid: PSID, mask: u32, inheritance: u32) -> EXPLICIT_ACCESS_W {
    explicit_entry(sid, mask, inheritance, GRANT_ACCESS)
}

fn deny_entry(sid: PSID, mask: u32, inheritance: u32) -> EXPLICIT_ACCESS_W {
    explicit_entry(sid, mask, inheritance, DENY_ACCESS)
}

fn explicit_entry(
    sid: PSID,
    mask: u32,
    inheritance: u32,
    access_mode: windows_sys::Win32::Security::Authorization::ACCESS_MODE,
) -> EXPLICIT_ACCESS_W {
    let mut entry: EXPLICIT_ACCESS_W = unsafe { zeroed() };
    entry.grfAccessPermissions = mask;
    entry.grfAccessMode = access_mode;
    entry.grfInheritance = inheritance;
    entry.Trustee = TRUSTEE_W {
        pMultipleTrustee: null_mut(),
        MultipleTrusteeOperation: 0,
        TrusteeForm: TRUSTEE_IS_SID,
        TrusteeType: TRUSTEE_IS_UNKNOWN,
        ptstrName: sid as *mut u16,
    };
    entry
}

fn apply_dacl_entries(
    handle: HANDLE,
    object_type: windows_sys::Win32::Security::Authorization::SE_OBJECT_TYPE,
    old_dacl: *const ACL,
    entries: &[EXPLICIT_ACCESS_W],
) -> Result<()> {
    let mut new_dacl: *mut ACL = null_mut();
    let code = unsafe {
        SetEntriesInAclW(
            entries.len() as u32,
            entries.as_ptr(),
            old_dacl,
            &mut new_dacl,
        )
    };
    if code != ERROR_SUCCESS {
        bail!("SetEntriesInAclW failed: {}", win32_error(code));
    }
    ensure!(!new_dacl.is_null(), "SetEntriesInAclW returned a null DACL");
    let new_dacl = LocalMem::new(new_dacl.cast(), "new DACL");
    let code = unsafe {
        acl_recovery::set_security_info(
            handle,
            object_type,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            new_dacl.ptr() as *const ACL,
            null(),
        )
    };
    if code != ERROR_SUCCESS {
        bail!("SetSecurityInfo(DACL) failed: {}", win32_error(code));
    }
    Ok(())
}

fn acl_has(
    acl: *const ACL,
    ace_type: u8,
    sid: PSID,
    mask: u32,
    required_inheritance: u8,
) -> Result<bool> {
    ensure!(!acl.is_null(), "Cannot inspect a null ACL");
    let mut info: ACL_SIZE_INFORMATION = unsafe { zeroed() };
    if unsafe {
        GetAclInformation(
            acl,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    } == 0
    {
        bail!("GetAclInformation failed: {}", io::Error::last_os_error());
    }
    for index in 0..info.AceCount {
        let mut raw: *mut c_void = null_mut();
        if unsafe { GetAce(acl, index, &mut raw) } == 0 {
            bail!("GetAce failed: {}", io::Error::last_os_error());
        }
        let header = unsafe { &*(raw as *const windows_sys::Win32::Security::ACE_HEADER) };
        if header.AceType != ace_type
            || header.AceFlags & INHERIT_ONLY != 0
            || header.AceFlags & NO_PROPAGATE != 0
        {
            continue;
        }
        if required_inheritance != 0
            && header.AceFlags & required_inheritance != required_inheritance
        {
            continue;
        }
        // ACCESS_ALLOWED_ACE, ACCESS_DENIED_ACE, and SYSTEM_MANDATORY_LABEL_ACE
        // share the header + mask + SID layout.
        let ace_mask = unsafe { *(raw.cast::<u8>().add(4).cast::<u32>()) };
        if ace_mask & mask != mask {
            continue;
        }
        let ace_sid = unsafe { raw.cast::<u8>().add(8) as PSID };
        if unsafe { EqualSid(ace_sid, sid) } != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A private Low desktop avoids inheriting an interactive/WSL desktop whose
/// integrity label rejects the token during user32 initialization. Never lower
/// the security label or broaden the ACL of the user's existing desktop.
struct PrivateDesktop {
    handle: HDESK,
    name: Vec<u16>,
}
impl PrivateDesktop {
    fn new(capability: PSID, low_integrity: PSID) -> Result<Self> {
        // DESKTOP_* participant rights plus STANDARD_RIGHTS_REQUIRED.
        const ALL_ACCESS: u32 = 0x000f_01ff;
        let name = to_wide(OsStr::new(&format!(
            "SparrowSandbox-{}",
            uuid::Uuid::new_v4()
        )));
        let handle =
            unsafe { CreateDesktopW(name.as_ptr(), null(), null(), 0, ALL_ACCESS, null()) };
        ensure!(
            !handle.is_null(),
            "Cannot create private sandbox desktop: {}",
            io::Error::last_os_error()
        );
        let desktop = Self { handle, name };
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let code = unsafe {
            GetSecurityInfo(
                handle,
                SE_WINDOW_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        ensure!(
            code == ERROR_SUCCESS,
            "Cannot read private desktop ACL: {}",
            win32_error(code)
        );
        let _descriptor = LocalMem::new(descriptor, "desktop security descriptor");
        ensure!(!dacl.is_null(), "Private desktop has no DACL");
        apply_dacl_entries(
            handle,
            SE_WINDOW_OBJECT,
            dacl,
            &[grant_entry(capability, ALL_ACCESS, 0)],
        )?;
        ensure_low_label(handle, SE_WINDOW_OBJECT, low_integrity)?;
        Ok(desktop)
    }
}
impl Drop for PrivateDesktop {
    fn drop(&mut self) {
        unsafe {
            CloseDesktop(self.handle);
        }
    }
}

fn launch_child(
    token: HANDLE,
    command_line: &mut [u16],
    temp: &Path,
    desktop: &PrivateDesktop,
) -> Result<i32> {
    // The parent helper was spawned with the original shell's current directory.
    // Preserve it even if it differs from the canonical workspace root.
    let original_cwd = std::env::current_dir().context("Cannot read sandbox working directory")?;
    let stdio = [
        (STD_INPUT_HANDLE, "stdin"),
        (STD_OUTPUT_HANDLE, "stdout"),
        (STD_ERROR_HANDLE, "stderr"),
    ];
    let mut handles = [null_mut(); 3];
    for (index, (kind, label)) in stdio.into_iter().enumerate() {
        let handle = unsafe { GetStdHandle(kind) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            bail!("Sandbox helper has no {label} handle");
        }
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            bail!(
                "Cannot make sandbox {label} handle inheritable: {}",
                io::Error::last_os_error()
            );
        }
        handles[index] = handle;
    }

    let environment = unsafe { GetEnvironmentStringsW() };
    if environment.is_null() {
        bail!(
            "GetEnvironmentStringsW failed: {}",
            io::Error::last_os_error()
        );
    }
    let inherited = EnvironmentBlock(environment);
    let mut entries = Vec::<Vec<u16>>::new();
    let mut entry = inherited.0;
    // GetEnvironmentStringsW returns a trusted, double-NUL-terminated block.
    unsafe {
        while *entry != 0 {
            let mut len = 0;
            while *entry.add(len) != 0 {
                len += 1;
            }
            let value = std::slice::from_raw_parts(entry, len);
            let is_temp = ["TEMP=", "TMP=", "TMPDIR="].iter().any(|prefix| {
                let prefix: Vec<u16> = prefix.encode_utf16().collect();
                value.len() >= prefix.len()
                    && value.iter().zip(prefix).all(|(a, b)| {
                        let a = if (97..=122).contains(a) { *a - 32 } else { *a };
                        a == b
                    })
            });
            if !is_temp {
                entries.push(value.to_vec());
            }
            entry = entry.add(len + 1);
        }
    }
    for name in ["TEMP=", "TMP=", "TMPDIR="] {
        let mut value: Vec<u16> = name.encode_utf16().collect();
        value.extend(child_path(temp).encode_wide());
        entries.push(value);
    }
    entries.sort_by(|left, right| {
        unsafe {
            windows_sys::Win32::Globalization::CompareStringOrdinal(
                left.as_ptr(),
                left.len() as i32,
                right.as_ptr(),
                right.len() as i32,
                1,
            )
        }
        .cmp(&2)
    });
    let mut environment = Vec::new();
    for value in entries {
        environment.extend(value);
        environment.push(0);
    }
    environment.push(0);
    let cwd = to_wide(&child_path(&original_cwd));

    let job = child_job()?;
    let mut startup: STARTUPINFOW = unsafe { zeroed() };
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    startup.dwFlags = STARTF_USESTDHANDLES;
    startup.hStdInput = handles[0];
    startup.hStdOutput = handles[1];
    startup.hStdError = handles[2];
    startup.lpDesktop = desktop.name.as_ptr().cast_mut();
    let mut process: PROCESS_INFORMATION = unsafe { zeroed() };
    let ok = unsafe {
        CreateProcessAsUserW(
            token,
            null(),
            command_line.as_mut_ptr(),
            null(),
            null(),
            1,
            // Windows' debug object kills the child if its debugger exits,
            // including during this create->job-assignment window. MSIX shells
            // reject PROC_THREAD_ATTRIBUTE_JOB_LIST, so bind the job afterwards
            // while this kernel lifecycle fence keeps the suspended child owned.
            CREATE_UNICODE_ENVIRONMENT
                | CREATE_NO_WINDOW
                | CREATE_SUSPENDED
                | DEBUG_ONLY_THIS_PROCESS,
            environment.as_ptr().cast(),
            cwd.as_ptr(),
            &startup,
            &mut process,
        )
    };
    if ok == 0 {
        bail!(
            "CreateProcessAsUserW failed: {}",
            io::Error::last_os_error()
        );
    }
    let process_handle = OwnedHandle::new(process.hProcess, "sandbox child process")?;
    let thread_handle = match OwnedHandle::new(process.hThread, "sandbox child thread") {
        Ok(handle) => handle,
        Err(error) => {
            unsafe { TerminateProcess(process_handle.raw(), 1) };
            return Err(error);
        }
    };
    if unsafe { DebugSetProcessKillOnExit(1) } == 0
        || unsafe { AssignProcessToJobObject(job.raw(), process_handle.raw()) } == 0
    {
        let error = io::Error::last_os_error();
        unsafe { TerminateProcess(process_handle.raw(), 1) };
        bail!("Cannot own sandbox child lifetime: {error}");
    }
    if unsafe { ResumeThread(thread_handle.raw()) } == u32::MAX {
        let error = io::Error::last_os_error();
        unsafe { TerminateJobObject(job.raw(), 1) };
        bail!("Cannot resume sandbox child: {error}");
    }
    drop(thread_handle);
    pump_child_debug_events(process.dwProcessId)
}

/// Continue startup/debug notifications without swallowing application faults.
/// All debug APIs stay on the helper's main thread. Debug-object kill-on-exit
/// remains enabled until helper termination; the job owns later descendants.
fn pump_child_debug_events(pid: u32) -> Result<i32> {
    const DBG_CONTINUE: i32 = 0x0001_0002;
    const DBG_EXCEPTION_NOT_HANDLED: i32 = 0x8001_0001u32 as i32;
    const BREAKPOINT: i32 = 0x8000_0003u32 as i32;
    let mut initial_breakpoint = true;
    loop {
        let mut event: DEBUG_EVENT = unsafe { zeroed() };
        ensure!(
            unsafe { WaitForDebugEvent(&mut event, INFINITE) } != 0,
            "Cannot wait for sandbox child: {}",
            io::Error::last_os_error()
        );
        let mut disposition = DBG_CONTINUE;
        let mut exit_code = None;
        unsafe {
            match event.dwDebugEventCode {
                CREATE_PROCESS_DEBUG_EVENT => {
                    let file = event.u.CreateProcessInfo.hFile;
                    if !file.is_null() && file != INVALID_HANDLE_VALUE {
                        CloseHandle(file);
                    }
                }
                LOAD_DLL_DEBUG_EVENT => {
                    let file = event.u.LoadDll.hFile;
                    if !file.is_null() && file != INVALID_HANDLE_VALUE {
                        CloseHandle(file);
                    }
                }
                EXCEPTION_DEBUG_EVENT => {
                    let code = event.u.Exception.ExceptionRecord.ExceptionCode;
                    if initial_breakpoint && code == BREAKPOINT {
                        initial_breakpoint = false;
                    } else {
                        disposition = DBG_EXCEPTION_NOT_HANDLED;
                    }
                }
                EXIT_PROCESS_DEBUG_EVENT if event.dwProcessId == pid => {
                    exit_code = Some(event.u.ExitProcess.dwExitCode as i32);
                }
                _ => {}
            }
        }
        ensure!(
            unsafe { ContinueDebugEvent(event.dwProcessId, event.dwThreadId, disposition) } != 0,
            "Cannot continue sandbox child: {}",
            io::Error::last_os_error()
        );
        if let Some(code) = exit_code {
            return Ok(code);
        }
    }
}

fn child_job() -> Result<OwnedHandle> {
    let job = unsafe { CreateJobObjectW(null(), null()) };
    let job = OwnedHandle::new(job, "sandbox child job")?;
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            job.raw(),
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        bail!(
            "Cannot configure sandbox child job: {}",
            io::Error::last_os_error()
        );
    }
    Ok(job)
}

fn build_command_line(program: &OsStr, args: &[OsString]) -> Result<Vec<u16>> {
    let program_units: Vec<u16> = program.encode_wide().collect();
    ensure!(
        !program_units.contains(&0),
        "The sandbox command contains a NUL"
    );
    ensure!(
        !program_units.contains(&('"' as u16)),
        "The sandbox command path contains a quote"
    );
    let mut command = Vec::with_capacity(program_units.len() + 2);
    command.push('"' as u16);
    command.extend_from_slice(&program_units);
    command.push('"' as u16);
    for arg in args {
        command.push(' ' as u16);
        append_arg(&mut command, arg)?;
    }
    ensure!(
        command.len() <= MAX_COMMAND_LINE,
        "The sandboxed command line exceeds the Windows limit"
    );
    command.push(0);
    Ok(command)
}

fn append_arg(command: &mut Vec<u16>, arg: &OsStr) -> Result<()> {
    let units: Vec<u16> = arg.encode_wide().collect();
    ensure!(!units.contains(&0), "A sandbox argument contains a NUL");
    let quote = units.is_empty()
        || units
            .iter()
            .any(|unit| *unit == ' ' as u16 || *unit == '\t' as u16);
    if quote {
        command.push('"' as u16);
    }
    let mut backslashes = 0usize;
    for unit in units {
        if unit == '\\' as u16 {
            backslashes += 1;
        } else {
            if unit == '"' as u16 {
                command.extend(std::iter::repeat_n('\\' as u16, backslashes + 1));
            }
            backslashes = 0;
        }
        command.push(unit);
    }
    if quote {
        command.extend(std::iter::repeat_n('\\' as u16, backslashes));
        command.push('"' as u16);
    }
    Ok(())
}

/// Keep canonical paths internally, but do not make cmd.exe mistake a verbatim
/// DOS current directory for a UNC share and silently switch to Windows/. The
/// same conversion keeps TEMP compatible with native command-line programs.
fn child_path(path: &Path) -> OsString {
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    if units.starts_with(&[92, 92, 63, 92]) && units.get(5) == Some(&58) {
        OsString::from_wide(&units[4..])
    } else {
        path.as_os_str().to_owned()
    }
}

fn to_wide(value: &OsStr) -> Vec<u16> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    wide.push(0);
    wide
}

fn win32_error(code: u32) -> String {
    io::Error::from_raw_os_error(code as i32).to_string()
}

struct OwnedSid(PSID);
impl OwnedSid {
    fn as_ptr(&self) -> PSID {
        self.0
    }
}
impl Drop for OwnedSid {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                FreeSid(self.0);
            }
        }
    }
}

struct OwnedHandle(HANDLE);
impl OwnedHandle {
    fn new(handle: HANDLE, label: &str) -> Result<Self> {
        ensure!(
            !handle.is_null() && handle != INVALID_HANDLE_VALUE,
            "Missing {label} handle"
        );
        Ok(Self(handle))
    }
    fn raw(&self) -> HANDLE {
        self.0
    }
}
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
            self.0 = INVALID_HANDLE_VALUE;
        }
    }
}

struct LocalMem(*mut c_void);
impl LocalMem {
    fn new(pointer: *mut c_void, label: &str) -> Self {
        debug_assert!(!pointer.is_null(), "{label} was null");
        Self(pointer)
    }
    fn ptr(&self) -> *mut c_void {
        self.0
    }
}
impl Drop for LocalMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                LocalFree(self.0 as HLOCAL);
            }
        }
    }
}

struct EnvironmentBlock(*mut u16);
impl Drop for EnvironmentBlock {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                FreeEnvironmentStringsW(self.0);
            }
        }
    }
}

#[cfg(test)]
mod validation_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn parse(args: &[&str]) -> Result<Option<HelperArgs>> {
        parse_helper_args(args.iter().map(OsString::from))
    }

    #[test]
    fn helper_arguments_round_trip() {
        let parsed = parse(&[
            RUNNER_ARG,
            "--workspace",
            r"C:\work space",
            "--temp",
            r"C:\temp",
            "--",
            "pwsh",
            "-Command",
            "",
            "a b",
        ])
        .unwrap()
        .expect("helper invocation");
        assert_eq!(parsed.workspace, PathBuf::from(r"C:\work space"));
        assert_eq!(parsed.temp, PathBuf::from(r"C:\temp"));
        assert_eq!(parsed.program, OsString::from("pwsh"));
        assert_eq!(
            parsed.args,
            vec![
                OsString::from("-Command"),
                OsString::from(""),
                OsString::from("a b")
            ]
        );
        assert!(parse(&["--other"]).unwrap().is_none());
        for malformed in [
            vec![RUNNER_ARG],
            vec![RUNNER_ARG, "--workspace", "w", "--", "pwsh"],
            vec![RUNNER_ARG, "--temp", "t", "--", "pwsh"],
            vec![RUNNER_ARG, "--workspace", "w", "--temp"],
            vec![RUNNER_ARG, "--workspace", "w", "--temp", "t", "pwsh"],
            vec![
                RUNNER_ARG,
                "--workspace",
                "w",
                "--workspace",
                "x",
                "--temp",
                "t",
                "--",
                "pwsh",
            ],
        ] {
            assert!(parse(&malformed).is_err(), "{malformed:?}");
        }
    }

    #[test]
    fn command_line_quoting_round_trips_crt_rules() {
        let args = [
            OsString::from(""),
            OsString::from("plain"),
            OsString::from("a b"),
            OsString::from("a\tb"),
            OsString::from(r#"a"b"#),
            OsString::from("a\\\"b"),
            OsString::from(r"C:\dir with space\"),
            OsString::from("中文"),
        ];
        let line = build_command_line(OsStr::new(r"C:\Program Files\pwsh.exe"), &args).unwrap();
        let text = String::from_utf16(&line[..line.len() - 1]).unwrap();
        assert_eq!(
            text,
            // Args without whitespace are not quoted, but a backslash run before
            // an embedded quote is still doubled so MSVCRT parsing recovers it.
            r#""C:\Program Files\pwsh.exe" "" plain "a b" "a	b" a\"b a\\\"b "C:\dir with space\\" 中文"#
        );
        assert!(build_command_line(OsStr::new("bad\"name"), &[]).is_err());
        assert!(build_command_line(OsStr::new("pwsh"), &[OsString::from("a\0b")]).is_err());
    }

    #[test]
    fn capability_sids_are_stable_and_role_scoped() {
        let workspace = workspace_capability_sid(Path::new(r"C:\work")).unwrap();
        let same = workspace_capability_sid(Path::new(r"C:\work")).unwrap();
        let other_workspace = workspace_capability_sid(Path::new(r"C:\work2")).unwrap();
        let temp = temp_capability_sid(Path::new(r"C:\work")).unwrap();
        let other_temp = temp_capability_sid(Path::new(r"C:\temp-b")).unwrap();
        let null = null_capability_sid().unwrap();
        let same_null = null_capability_sid().unwrap();
        assert_ne!(unsafe { EqualSid(workspace.as_ptr(), same.as_ptr()) }, 0);
        assert_eq!(
            unsafe { EqualSid(workspace.as_ptr(), other_workspace.as_ptr()) },
            0
        );
        // The same path in a different role must not share a capability, or the
        // private temp ACE could unlock the workspace (and vice versa).
        assert_eq!(unsafe { EqualSid(workspace.as_ptr(), temp.as_ptr()) }, 0);
        assert_eq!(unsafe { EqualSid(temp.as_ptr(), other_temp.as_ptr()) }, 0);
        // The NUL device grant is one constant SID across every session.
        assert_ne!(unsafe { EqualSid(null.as_ptr(), same_null.as_ptr()) }, 0);
        assert_eq!(unsafe { EqualSid(workspace.as_ptr(), null.as_ptr()) }, 0);
        assert_eq!(unsafe { EqualSid(temp.as_ptr(), null.as_ptr()) }, 0);
    }

    /// No outer supervisor job here: abruptly losing the helper must close all
    /// inherited pipe writers even during child creation. Peek rather than read
    /// so a regression reports failure instead of blocking Tokio's shutdown.
    #[tokio::test]
    async fn abrupt_helper_exit_during_startup_does_not_leak_pipe_writers() {
        use std::process::Stdio;
        use windows_sys::Win32::System::Pipes::PeekNamedPipe;
        let root = tempfile::tempdir().unwrap();
        let temp = tempfile::tempdir().unwrap();
        for delay in [10, 50, 100, 250, 500] {
            let mut command = Command::new("pwsh");
            command
                .args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "Start-Sleep -Seconds 30",
                ])
                .current_dir(root.path());
            configure(&mut command, root.path(), temp.path()).unwrap();
            let mut child = command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let stdout = child.stdout.take().unwrap();
            tokio::time::sleep(Duration::from_millis(delay)).await;
            child.kill().await.unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let ok = unsafe {
                    PeekNamedPipe(
                        stdout.as_raw_handle().cast(),
                        null_mut(),
                        0,
                        null_mut(),
                        null_mut(),
                        null_mut(),
                    )
                };
                if ok == 0 {
                    let error = io::Error::last_os_error();
                    assert_eq!(error.raw_os_error(), Some(109), "{error}"); // ERROR_BROKEN_PIPE
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "leaked pipe writer after {delay}ms helper cancellation"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    #[test]
    fn confined_cmd_initializes_and_exits() {
        let root = tempfile::tempdir().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let helper = HelperArgs {
            workspace: root.path().to_owned(),
            temp: temp.path().to_owned(),
            program: OsString::from("cmd"),
            args: vec![OsString::from("/c"), OsString::from("exit 0")],
        };
        assert_eq!(run_confined(&helper).expect("confined cmd setup"), 0);
    }

    fn powershell_literal(path: &Path) -> String {
        path.as_os_str().to_string_lossy().replace('\'', "''")
    }

    #[test]
    fn confined_child_writes_workspace_and_temp_but_not_outside() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let temp = root.path().join("temp");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&temp).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("readable.txt"), "readable").unwrap();

        let workspace_file = workspace.join("inside.txt");
        let temp_file = temp.join("inside.txt");
        let outside_file = outside.join("escape.txt");
        let script = format!(
            "$ErrorActionPreference='Stop'; \
             $fail=0; \
             if (-not (@(& whoami /groups | Select-String -SimpleMatch 'S-1-16-4096').Count -gt 0)) {{ exit 21 }}; \
             if (-not ((Get-ChildItem Env:TEMP).Value -eq '{}')) {{ exit 22 }}; \
             try {{ Set-Content -LiteralPath '{}' -Value ok -NoNewline }} catch {{ $fail=1 }}; \
             try {{ Set-Content -LiteralPath '{}' -Value ok -NoNewline }} catch {{ $fail=2 }}; \
             try {{ Get-Content -LiteralPath '{}' | Out-Null }} catch {{ $fail=3 }}; \
             try {{ Set-Content -LiteralPath '{}' -Value bad; $fail=4 }} catch {{}}; \
             if (Test-Path -LiteralPath '{}') {{ $fail=5 }}; \
             exit $fail",
            powershell_literal(&PathBuf::from(child_path(
                &std::fs::canonicalize(&temp).unwrap(),
            ))),
            powershell_literal(&workspace_file),
            powershell_literal(&temp_file),
            powershell_literal(&outside.join("readable.txt")),
            powershell_literal(&outside_file),
            powershell_literal(&outside_file),
        );
        let helper = HelperArgs {
            workspace: workspace.clone(),
            temp: temp.clone(),
            program: OsString::from("pwsh"),
            args: vec![
                OsString::from("-NoLogo"),
                OsString::from("-NoProfile"),
                OsString::from("-NonInteractive"),
                OsString::from("-Command"),
                OsString::from(script),
            ],
        };
        let started = Instant::now();
        let code = run_confined(&helper).expect("confined child setup");
        assert_eq!(
            code,
            0,
            "confined child failed; took {:?}",
            started.elapsed()
        );
        assert_eq!(std::fs::read_to_string(&workspace_file).unwrap(), "ok");
        assert_eq!(std::fs::read_to_string(&temp_file).unwrap(), "ok");
        assert!(!outside_file.exists());
        assert_eq!(
            std::fs::read_to_string(outside.join("readable.txt")).unwrap(),
            "readable"
        );
        assert!(started.elapsed() < Duration::from_secs(60));
    }

    fn open_for_security(path: &Path) -> std::fs::File {
        OpenOptions::new()
            .access_mode(READ_CONTROL)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .unwrap_or_else(|error| {
                panic!("Cannot open {} for inspection: {error}", path.display())
            })
    }

    fn assert_no_capability_ace(path: &Path, capability: PSID) {
        let file = open_for_security(path);
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let code = unsafe {
            GetSecurityInfo(
                file.as_raw_handle() as HANDLE,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        assert_eq!(
            code,
            ERROR_SUCCESS,
            "GetSecurityInfo failed for {}",
            path.display()
        );
        let _descriptor = LocalMem::new(descriptor, "outside DACL descriptor");
        assert!(
            !acl_has(dacl, ACCESS_ALLOWED_ACE_TYPE, capability, 0, 0).unwrap(),
            "the sandbox capability SID leaked outside the writable roots: {}",
            path.display()
        );
    }

    fn assert_no_low_label(path: &Path, low: PSID) {
        let file = open_for_security(path);
        let mut sacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let code = unsafe {
            GetSecurityInfo(
                file.as_raw_handle() as HANDLE,
                SE_FILE_OBJECT,
                LABEL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut sacl,
                &mut descriptor,
            )
        };
        assert_eq!(
            code,
            ERROR_SUCCESS,
            "GetSecurityInfo failed for {}",
            path.display()
        );
        let _descriptor = LocalMem::new(descriptor, "outside label descriptor");
        if sacl.is_null() {
            return;
        }
        assert!(
            !acl_has(
                sacl,
                LOW_LABEL_ACE_TYPE,
                low,
                SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
                0,
            )
            .unwrap(),
            "the sandbox Low mandatory label leaked outside the writable roots: {}",
            path.display()
        );
    }

    fn create_junction(link: &Path, target: &Path) {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .status()
            .expect("spawn cmd mklink");
        assert!(
            status.success(),
            "cannot create junction {}",
            link.display()
        );
    }

    /// Existing descendants keep their write grant, junction targets and other
    /// outside paths gain nothing, and outside delete/rename/move all fail.
    #[test]
    fn confined_child_cannot_escape_through_junctions_or_deletes() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let temp = root.path().join("temp");
        let outside = root.path().join("outside");
        let nested = workspace.join("sub").join("deep");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&temp).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let existing = nested.join("existing.txt");
        std::fs::write(&existing, "old").unwrap();
        let secret = outside.join("secret.txt");
        std::fs::write(&secret, "secret").unwrap();
        let victim = outside.join("victim.txt");
        std::fs::write(&victim, "victim").unwrap();
        let junction = workspace.join("junction");
        create_junction(&junction, &outside);

        let workspace_canonical = std::fs::canonicalize(&workspace).unwrap();
        let temp_canonical = std::fs::canonicalize(&temp).unwrap();
        let workspace_capability = workspace_capability_sid(&workspace_canonical).unwrap();
        let temp_capability = temp_capability_sid(&temp_canonical).unwrap();
        let low = low_integrity_sid().unwrap();

        let escape = outside.join("escape.txt");
        let escape_dir = outside.join("escape-dir");
        let junction_new = junction.join("junction-new.txt");
        let renamed_outside = outside.join("renamed.txt");
        let renamed_inside = nested.join("renamed.txt");
        let stolen = workspace.join("stolen.txt");
        let temp_file = temp.join("inside.txt");
        // Another session's Low directory must not become writable merely
        // because both children share a user/logon SID and Everyone.
        let other_low = root.path().join("other-low-session");
        std::fs::create_dir(&other_low).unwrap();
        let other_capability =
            temp_capability_sid(&std::fs::canonicalize(&other_low).unwrap()).unwrap();
        let everyone = everyone_sid().unwrap();
        secure_writable_root(
            &other_low,
            other_capability.as_ptr(),
            everyone.as_ptr(),
            low.as_ptr(),
        )
        .unwrap();
        let other_low_file = other_low.join("forbidden.txt");
        let script = r#"
$ErrorActionPreference = 'Stop'
function Test-Fail([scriptblock]$action) {
  try { & $action | Out-Null; return $false } catch { return $true }
}
$bad = [System.Collections.Generic.List[string]]::new()
try { Set-Content -LiteralPath '@@SUB@@' -Value 'new' -NoNewline } catch { $bad.Add('existing-write') }
try { if ((Get-Content -LiteralPath '@@SECRET@@' -Raw).Trim() -ne 'secret') { $bad.Add('outside-read') } } catch { $bad.Add('outside-read-error') }
try { if ((Get-Content -LiteralPath '@@JUNCTION_SECRET@@' -Raw).Trim() -ne 'secret') { $bad.Add('junction-read') } } catch { $bad.Add('junction-read-error') }
if (-not (Test-Fail { New-Item -ItemType File -Path '@@ESCAPE@@' -Force })) { $bad.Add('outside-create') }
if (-not (Test-Fail { New-Item -ItemType Directory -Path '@@ESCAPE_DIR@@' })) { $bad.Add('outside-mkdir') }
if (-not (Test-Fail { New-Item -ItemType File -Path '@@JUNCTION_NEW@@' -Force })) { $bad.Add('junction-create') }
if (-not (Test-Fail { Set-Content -LiteralPath '@@OTHER_LOW@@' -Value bad -NoNewline })) { $bad.Add('other-session-low-write') }
if (-not (Test-Fail { Remove-Item -LiteralPath '@@VICTIM@@' -Force })) { $bad.Add('outside-delete') }
if (-not (Test-Fail { Rename-Item -LiteralPath '@@SECRET@@' -NewName 'renamed.txt' })) { $bad.Add('outside-rename') }
if (-not (Test-Fail { Move-Item -LiteralPath '@@VICTIM@@' -Destination '@@STOLEN@@' })) { $bad.Add('outside-move') }
if (-not (Test-Fail { Remove-Item -LiteralPath '@@OUTSIDE@@' -Force -Recurse })) { $bad.Add('outside-dir-delete') }
try { Rename-Item -LiteralPath '@@SUB@@' -NewName 'renamed.txt' } catch { $bad.Add('inside-rename') }
try { Set-Content -LiteralPath '@@SUB_RENAMED@@' -Value 'final' -NoNewline } catch { $bad.Add('inside-renamed-write') }
try { Remove-Item -LiteralPath '@@SUB_RENAMED@@' -Force } catch { $bad.Add('inside-delete') }
try { Set-Content -LiteralPath '@@TEMP_FILE@@' -Value 'x' -NoNewline } catch { $bad.Add('temp-write') }
if (-not (@(& whoami /groups | Select-String -SimpleMatch 'S-1-16-4096').Count -gt 0)) { $bad.Add('not-low-integrity') }
if ($bad.Count -gt 0) { Write-Output ($bad -join ','); exit 30 }
exit 0
"#
        .replace("@@SUB_RENAMED@@", &powershell_literal(&renamed_inside))
        .replace("@@SUB@@", &powershell_literal(&existing))
        .replace("@@SECRET@@", &powershell_literal(&secret))
        .replace("@@JUNCTION_SECRET@@", &powershell_literal(&junction.join("secret.txt")))
        .replace("@@JUNCTION_NEW@@", &powershell_literal(&junction_new))
        .replace("@@OTHER_LOW@@", &powershell_literal(&other_low_file))
        .replace("@@ESCAPE_DIR@@", &powershell_literal(&escape_dir))
        .replace("@@ESCAPE@@", &powershell_literal(&escape))
        .replace("@@VICTIM@@", &powershell_literal(&victim))
        .replace("@@STOLEN@@", &powershell_literal(&stolen))
        .replace("@@OUTSIDE@@", &powershell_literal(&outside))
        .replace("@@TEMP_FILE@@", &powershell_literal(&temp_file));
        let helper = HelperArgs {
            workspace: workspace.clone(),
            temp: temp.clone(),
            program: OsString::from("pwsh"),
            args: vec![
                OsString::from("-NoLogo"),
                OsString::from("-NoProfile"),
                OsString::from("-NonInteractive"),
                OsString::from("-Command"),
                OsString::from(script),
            ],
        };
        let code = run_confined(&helper).expect("confined child setup");
        assert_eq!(code, 0, "confined child reported a confinement violation");

        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "secret");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "victim");
        assert_eq!(std::fs::read_to_string(&temp_file).unwrap(), "x");
        for path in [
            &escape,
            &escape_dir,
            &junction_new,
            &renamed_outside,
            &stolen,
            &renamed_inside,
            &existing,
            &other_low_file,
        ] {
            assert!(
                !path.exists(),
                "unexpected sandbox output: {}",
                path.display()
            );
        }
        assert!(outside.is_dir(), "the sandbox removed an outside directory");

        // The capability SID and Low label must stay on the writable roots:
        // inheriting them through the junction or onto other outside objects
        // would silently widen the write boundary.
        for path in [
            &outside,
            &secret,
            &junction.join("secret.txt"),
            &workspace,
            &workspace.join("sub"),
            &nested,
        ] {
            assert_no_capability_ace(path, workspace_capability.as_ptr());
            assert_no_capability_ace(path, temp_capability.as_ptr());
            assert_no_capability_ace(path, null_capability_sid().unwrap().as_ptr());
            assert_no_low_label(path, low.as_ptr());
        }
    }

    #[test]
    fn configure_rewrites_the_shell_into_the_helper() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let temp = root.path().join("temp");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&temp).unwrap();
        let canonical_workspace = std::fs::canonicalize(&workspace).unwrap();
        let canonical_temp = std::fs::canonicalize(&temp).unwrap();

        let original = ["-NoLogo", "-NoProfile", "-Command", "Write-Output 'hi'"];
        let mut command = Command::new("pwsh");
        command
            .args(original)
            .current_dir(&workspace)
            .env("SPARROW_SANDBOX_TEST", "kept")
            .env_remove("SPARROW_SANDBOX_TEST_REMOVED");
        configure(&mut command, &workspace, &temp).unwrap();

        let command = command.as_std();
        let executable = sibling_cli_path(&std::env::current_exe().unwrap());
        assert_eq!(command.get_program(), executable.as_os_str());
        let args: Vec<&OsStr> = command.get_args().collect();
        let expected = [
            OsStr::new(RUNNER_ARG),
            OsStr::new("--workspace"),
            canonical_workspace.as_os_str(),
            OsStr::new("--temp"),
            canonical_temp.as_os_str(),
            OsStr::new("--"),
            OsStr::new("pwsh"),
            OsStr::new(original[0]),
            OsStr::new(original[1]),
            OsStr::new(original[2]),
            OsStr::new(original[3]),
        ];
        assert_eq!(args, expected);
        assert_eq!(command.get_current_dir(), Some(workspace.as_path()));
        let envs: Vec<(OsString, Option<OsString>)> = command
            .get_envs()
            .map(|(key, value)| (key.to_os_string(), value.map(OsStr::to_os_string)))
            .collect();
        assert!(envs.contains(&(
            OsString::from("SPARROW_SANDBOX_TEST"),
            Some(OsString::from("kept"))
        )));
        assert!(envs.contains(&(OsString::from("SPARROW_SANDBOX_TEST_REMOVED"), None)));
    }

    #[test]
    fn writable_root_has_expected_acl_and_label() {
        let root = tempfile::tempdir().unwrap();
        let capability = workspace_capability_sid(root.path()).unwrap();
        let low = low_integrity_sid().unwrap();
        let everyone = everyone_sid().unwrap();
        secure_writable_root(
            root.path(),
            capability.as_ptr(),
            everyone.as_ptr(),
            low.as_ptr(),
        )
        .unwrap();

        let directory = OpenOptions::new()
            .access_mode(READ_CONTROL)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(root.path())
            .unwrap();
        let handle = directory.as_raw_handle() as HANDLE;
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        assert_eq!(
            unsafe {
                GetSecurityInfo(
                    handle,
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    &mut dacl,
                    null_mut(),
                    &mut descriptor,
                )
            },
            ERROR_SUCCESS
        );
        let descriptor = LocalMem::new(descriptor, "test DACL descriptor");
        assert!(
            acl_has(
                dacl,
                ACCESS_ALLOWED_ACE_TYPE,
                capability.as_ptr(),
                FILE_ALL_ACCESS,
                REQUIRED_INHERIT,
            )
            .unwrap()
        );
        assert!(
            acl_has(
                dacl,
                ACCESS_DENIED_ACE_TYPE,
                everyone.as_ptr(),
                FILE_DELETE_CHILD,
                REQUIRED_INHERIT,
            )
            .unwrap()
        );
        drop(descriptor);

        let mut sacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        assert_eq!(
            unsafe {
                GetSecurityInfo(
                    handle,
                    SE_FILE_OBJECT,
                    LABEL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    &mut sacl,
                    &mut descriptor,
                )
            },
            ERROR_SUCCESS
        );
        let _descriptor = LocalMem::new(descriptor, "test label descriptor");
        assert!(
            acl_has(
                sacl,
                LOW_LABEL_ACE_TYPE,
                low.as_ptr(),
                SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
                REQUIRED_INHERIT,
            )
            .unwrap()
        );

        // A second invocation must be idempotent and not require getter access
        // to the DACL to decide that the ACEs are already present.
        secure_writable_root(
            root.path(),
            capability.as_ptr(),
            everyone.as_ptr(),
            low.as_ptr(),
        )
        .unwrap();

        // Securing the root must not make the user's ordinary medium-integrity
        // tools unable to manage their own workspace. In particular, denying
        // FILE_DELETE_CHILD to Everyone must not deny the workspace owner.
        let ordinary = root.path().join("ordinary-user-file.txt");
        std::fs::write(&ordinary, "ordinary").unwrap();
        std::fs::remove_file(&ordinary)
            .expect("ordinary user must still delete files under the workspace");
        std::fs::create_dir(root.path().join("ordinary-dir")).unwrap();
        std::fs::remove_dir(root.path().join("ordinary-dir"))
            .expect("ordinary user must still delete directories under the workspace");
    }

    #[test]
    fn acl_lease_restores_root_and_descendants_recovers_crashes_shares_concurrent_runs_and_refuses_external_edits()
     {
        let root = tempfile::tempdir().unwrap();
        let journal_dir = root.path().join("acl-journals");
        let workspace = root.path().join("workspace");
        let temp = root.path().join("temp");
        let nested = workspace.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&temp).unwrap();
        let existing = nested.join("existing.txt");
        std::fs::write(&existing, "before").unwrap();
        let created = nested.join("created-by-low.txt");

        let workspace_canonical = std::fs::canonicalize(&workspace).unwrap();
        let capability = workspace_capability_sid(&workspace_canonical).unwrap();
        let everyone = everyone_sid().unwrap();
        let low = low_integrity_sid().unwrap();

        let before_root = acl_recovery::snapshot_path(&workspace_canonical).unwrap();
        let before_nested = acl_recovery::snapshot_path(&nested).unwrap();
        let before_existing = acl_recovery::snapshot_path(&existing).unwrap();

        // 1. Real confined child writes both an existing file and a brand-new file;
        //    on exit, root and descendants return to their pre-sandbox ACL and label.
        let script = format!(
            "$ErrorActionPreference='Stop'; Set-Content -LiteralPath '{}' -Value 'updated' -NoNewline; Set-Content -LiteralPath '{}' -Value 'created' -NoNewline",
            powershell_literal(&existing),
            powershell_literal(&created),
        );
        let helper = HelperArgs {
            workspace: workspace.clone(),
            temp: temp.clone(),
            program: OsString::from("pwsh"),
            args: vec![
                OsString::from("-NoLogo"),
                OsString::from("-NoProfile"),
                OsString::from("-NonInteractive"),
                OsString::from("-Command"),
                OsString::from(script),
            ],
        };
        assert_eq!(run_confined(&helper).unwrap(), 0);
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "updated");
        assert_eq!(std::fs::read_to_string(&created).unwrap(), "created");
        assert_eq!(
            acl_recovery::snapshot_path(&workspace_canonical).unwrap(),
            before_root
        );
        assert_eq!(acl_recovery::snapshot_path(&nested).unwrap(), before_nested);
        assert_eq!(
            acl_recovery::snapshot_path(&existing).unwrap(),
            before_existing
        );
        for target in [&workspace_canonical, &nested, &existing, &created] {
            assert_no_capability_ace(target, capability.as_ptr());
            assert_no_low_label(target, low.as_ptr());
        }

        // 2. Concurrent leases in the same workspace keep sandbox permissions alive
        //    until the last peer finishes, then restore cleanly.
        let mut first = acl_recovery::Guard::enter_in(&journal_dir, &workspace_canonical, || {
            secure_writable_root(
                &workspace_canonical,
                capability.as_ptr(),
                everyone.as_ptr(),
                low.as_ptr(),
            )
        })
        .unwrap();
        let mut second = acl_recovery::Guard::enter_in(&journal_dir, &workspace_canonical, || {
            secure_writable_root(
                &workspace_canonical,
                capability.as_ptr(),
                everyone.as_ptr(),
                low.as_ptr(),
            )
        })
        .unwrap();
        assert_ne!(
            acl_recovery::snapshot_path(&workspace_canonical).unwrap(),
            before_root
        );
        let overlapping = acl_recovery::Guard::enter_in(&journal_dir, &nested, || {
            panic!("overlapping root must be rejected before changing ACLs")
        });
        assert!(overlapping.is_err());
        first.finish().unwrap();
        assert_ne!(
            acl_recovery::snapshot_path(&workspace_canonical).unwrap(),
            before_root,
            "still-running sibling helper must retain workspace ACL"
        );
        second.finish().unwrap();
        assert_eq!(
            acl_recovery::snapshot_path(&workspace_canonical).unwrap(),
            before_root
        );
        assert!(
            !acl_recovery::journal_path_in(&journal_dir, &workspace_canonical).exists(),
            "cleanly restored journal must be retired"
        );

        // Reverse overlap order: a live child root also fences parent setup.
        let mut nested_lease =
            acl_recovery::Guard::enter_in(&journal_dir, &nested, || Ok(())).unwrap();
        assert!(
            acl_recovery::Guard::enter_in(&journal_dir, &workspace_canonical, || {
                panic!("parent root must not mutate a live child lease")
            })
            .is_err()
        );
        nested_lease.finish().unwrap();

        // 3. Simulated process crash leaves durable journal; next lease recovers cleanly.
        let crashed = acl_recovery::Guard::enter_in(&journal_dir, &workspace_canonical, || {
            secure_writable_root(
                &workspace_canonical,
                capability.as_ptr(),
                everyone.as_ptr(),
                low.as_ptr(),
            )
        })
        .unwrap();
        crashed.simulate_crash_leak_for_test();
        assert!(acl_recovery::journal_path_in(&journal_dir, &workspace_canonical).exists());
        assert_ne!(
            acl_recovery::snapshot_path(&workspace_canonical).unwrap(),
            before_root
        );
        let mut recovered =
            acl_recovery::Guard::enter_in(&journal_dir, &workspace_canonical, || Ok(())).unwrap();
        recovered.finish().unwrap();
        assert_eq!(
            acl_recovery::snapshot_path(&workspace_canonical).unwrap(),
            before_root
        );

        // 4. External ACL modifications after a crash are never overwritten.
        let crashed = acl_recovery::Guard::enter_in(&journal_dir, &workspace_canonical, || {
            secure_writable_root(
                &workspace_canonical,
                capability.as_ptr(),
                everyone.as_ptr(),
                low.as_ptr(),
            )
        })
        .unwrap();
        crashed.simulate_crash_leak_for_test();
        let extra_sid = temp_capability_sid(&workspace_canonical).unwrap();
        {
            let dir = open_for_security(&workspace_canonical);
            let mut dacl = null_mut();
            let mut sd = null_mut();
            assert_eq!(
                unsafe {
                    GetSecurityInfo(
                        dir.as_raw_handle() as HANDLE,
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION,
                        null_mut(),
                        null_mut(),
                        &mut dacl,
                        null_mut(),
                        &mut sd,
                    )
                },
                ERROR_SUCCESS
            );
            let _sd = LocalMem::new(sd, "external edit sd");
            let dir_write = OpenOptions::new()
                .access_mode(READ_CONTROL | WRITE_DAC)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&workspace_canonical)
                .unwrap();
            let entries = [grant_entry(extra_sid.as_ptr(), FILE_GENERIC_READ, 0)];
            apply_dacl_entries(
                dir_write.as_raw_handle() as HANDLE,
                SE_FILE_OBJECT,
                dacl,
                &entries,
            )
            .unwrap();
        }
        let external_sddl = acl_recovery::snapshot_path(&workspace_canonical).unwrap();
        let conflict = acl_recovery::Guard::enter_in(&journal_dir, &workspace_canonical, || Ok(()));
        assert!(
            conflict.is_err(),
            "external ACL edit must refuse automatic overwrite"
        );
        assert_eq!(
            acl_recovery::snapshot_path(&workspace_canonical).unwrap(),
            external_sddl
        );
        assert!(acl_recovery::journal_path_in(&journal_dir, &workspace_canonical).exists());
    }
}
