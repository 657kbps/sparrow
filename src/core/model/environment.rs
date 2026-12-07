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
    let mut text = format!(
        "## Runtime environment\n\n- Operating system: {os}\n- Architecture: {arch}\n- Shell tool: `bash`\n- Shell language: Bash"
    );
    if os == "linux" && wsl {
        text.push_str(
            "\n- Execution environment: WSL (Linux on a Windows host)\n\n\
             This Sparrow process runs on Linux inside WSL, not native Windows. \
             Use the `bash` tool with Bash syntax and Linux paths. \
             Windows executables reachable through WSL interoperability do not change the selected shell; \
             invoke them only when the task requires Windows-specific commands.",
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_prompts_report_os_architecture_and_bash_shell() {
        for os in ["linux", "macos", "freebsd"] {
            let text = describe(os, "aarch64", false);
            assert!(text.contains(&format!("Operating system: {os}")));
            assert!(text.contains("Architecture: aarch64"));
            assert!(text.contains("Shell tool: `bash`"));
            assert!(text.contains("Shell language: Bash"));
            assert!(!text.contains("Use the `pwsh` tool"));
            assert!(!text.contains("Execution environment: WSL"));
            assert!(!text.ends_with('\n'));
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
