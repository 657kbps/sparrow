//! Runtime facts and shell guidance for the system prompt.
//! Only platform constants and the presence of WSL markers are exposed, never
//! arbitrary environment-variable values or the user's interactive shell.
use std::sync::LazyLock;

static PROMPT: LazyLock<String> = LazyLock::new(|| {
    let os = std::env::consts::OS;
    describe(
        os,
        std::env::consts::ARCH,
        is_wsl(
            os,
            std::env::var_os("WSL_INTEROP").is_some(),
            std::env::var_os("WSL_DISTRO_NAME").is_some(),
        ),
    )
});

pub(super) fn prompt() -> &'static str {
    &PROMPT
}

fn is_wsl(os: &str, interop_present: bool, distro_present: bool) -> bool {
    os == "linux" && (interop_present || distro_present)
}

fn describe(os: &str, arch: &str, wsl: bool) -> String {
    let mut text =
        format!("## Runtime environment\n\n- Operating system: {os}\n- Architecture: {arch}\n");
    if os == "windows" {
        text.push_str(
            "- Shell tool: `pwsh`\n- Shell language: PowerShell 7+\n\n\
             This is a native Windows process. Use the `pwsh` tool to execute PowerShell commands, \
             with Windows paths and PowerShell quoting and environment-variable syntax (for example, `$env:NAME`). \
             Use `Get-Command` for command discovery. Do not assume Bash, Unix utilities, or cmd.exe syntax is available. \
             The `bash` tool is not available on Windows.",
        );
    } else {
        text.push_str("- Shell tool: `bash`\n- Shell language: Bash\n");
        if os == "linux" && wsl {
            text.push_str(
                "- Execution environment: WSL (Linux on a Windows host)\n\n\
                 This Sparrow process runs on Linux inside WSL, not native Windows. \
                 Use the `bash` tool with Bash syntax and Linux paths. \
                 Windows executables reachable through WSL interoperability do not change the selected shell; \
                 invoke them only when the task requires Windows-specific commands. \
                 The Windows-only `pwsh` tool is not available in this Linux process.",
            );
        } else {
            text.push_str(
                "\nUse the `bash` tool with Bash syntax and Unix-style paths. \
                 Do not use PowerShell syntax by default. The Windows-only `pwsh` tool is not available on this platform.",
            );
        }
    }
    text.push_str("\nAdapt command examples from workspace instructions or earlier messages to this runtime environment. Tool availability and permissions still apply: do not call tools absent from the available tool list.");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_prompt_guides_powershell_not_bash() {
        let text = describe("windows", "x86_64", false);
        assert!(text.contains("Operating system: windows"));
        assert!(text.contains("Architecture: x86_64"));
        assert!(text.contains("Shell tool: `pwsh`"));
        assert!(text.contains("Shell language: PowerShell 7+"));
        assert!(text.contains("Use the `pwsh` tool"));
        assert!(text.contains("$env:NAME"));
        assert!(text.contains("`Get-Command`"));
        assert!(text.contains("The `bash` tool is not available"));
        assert!(!text.contains("Use the `bash` tool"));
    }

    #[test]
    fn unix_prompts_guide_bash_and_report_architecture() {
        for os in ["linux", "macos", "freebsd"] {
            let text = describe(os, "aarch64", false);
            assert!(text.contains(&format!("Operating system: {os}")));
            assert!(text.contains("Architecture: aarch64"));
            assert!(text.contains("Shell tool: `bash`"));
            assert!(text.contains("Use the `bash` tool"));
            assert!(text.contains("Unix-style paths"));
            assert!(!text.contains("Use the `pwsh` tool"));
            assert!(!text.contains("Execution environment: WSL"));
        }
    }

    #[test]
    fn wsl_is_linux_even_when_windows_executables_are_reachable() {
        let text = describe("linux", "x86_64", true);
        assert!(text.contains("Operating system: linux"));
        assert!(text.contains("Execution environment: WSL (Linux on a Windows host)"));
        assert!(text.contains("Use the `bash` tool with Bash syntax and Linux paths"));
        assert!(text.contains("do not change the selected shell"));
        assert!(!text.contains("Use the `pwsh` tool"));
    }

    #[test]
    fn wsl_markers_only_apply_to_linux() {
        for (interop, distro) in [(true, false), (false, true), (true, true)] {
            assert!(is_wsl("linux", interop, distro));
            assert!(!is_wsl("windows", interop, distro));
            assert!(!is_wsl("macos", interop, distro));
        }
        assert!(!is_wsl("linux", false, false));
    }

    #[test]
    fn runtime_prompt_agrees_with_the_enabled_shell_tool() {
        let text = prompt();
        assert!(text.contains(&format!("Operating system: {}", std::env::consts::OS)));
        assert!(text.contains(&format!("Architecture: {}", std::env::consts::ARCH)));
        assert!(text.contains(&format!("Shell tool: `{}`", crate::core::tools::SHELL_TOOL)));
    }
}
