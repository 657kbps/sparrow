//! Small, typed recovery hints. Failed calls are evidence, not permission grants
//! or instructions to retry unchanged operations (especially opaque side effects).
use super::*;

impl ToolOutput {
    pub(crate) fn failure(tool: &str, phase: &str, error: &anyhow::Error) -> Self {
        let message = crate::logging::redact(&error.to_string());
        let (code, next) = if message.starts_with("SANDBOX_UNAVAILABLE") {
            (
                "sandbox_unavailable",
                "The write sandbox could not be enforced, so the command was not run. Report the blocker, or explicitly request one-call escalation with sandbox_permissions and justification; never silently run unconfined.",
            )
        } else if message.starts_with("FS_SANDBOX_DENIED") {
            (
                "sandbox_denied",
                "The prepared call is no longer allowed by the live write sandbox. Submit a new exact operation for approval only if still necessary; do not bypass the boundary with another tool.",
            )
        } else if message.starts_with("Permission confirmation timed out") {
            (
                "permission_timeout",
                "The approval expired and the call was denied. Ask the user only if this operation is still necessary; do not retry unchanged in a loop.",
            )
        } else if message.starts_with("Permission denied")
            || message.contains("outside the subagent")
        {
            (
                "permission_denied",
                "Respect the denial and task scope. Use an allowed alternative, or report the blocker; do not bypass the policy using another tool.",
            )
        } else if message.starts_with("Wait for the active operation") {
            (
                "agent_busy",
                "Use wait_agent for this subagent, or explicitly request interrupt=true when interruption is intended. Do not assume the current turn finished.",
            )
        } else if message.starts_with("Subagent is closed")
            || message.starts_with("Unknown id")
            || message.starts_with("Unknown archived agent ID")
        {
            (
                "invalid_handle",
                "Inspect the session's current agents or background commands with the matching view tool. Closed agents cannot be prompted; do not guess or reuse a handle from another session.",
            )
        } else if tool == "edit"
            && (message.contains("oldText") || message == "Replacements overlap")
        {
            (
                "edit_conflict",
                "Read the current file, then supply unique exact non-overlapping replacements. No fuzzy replacement is permitted.",
            )
        } else if error.chain().any(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        }) {
            (
                "path_not_found",
                "Verify the working directory and exact path. For file discovery, read an allowed parent directory; do not repeatedly guess paths.",
            )
        } else if error.downcast_ref::<serde_json::Error>().is_some()
            || message.starts_with("Invalid ")
        {
            (
                "invalid_arguments",
                "Inspect the advertised tool schema and correct the arguments before trying again.",
            )
        } else {
            (
                "tool_error",
                "Inspect the failure and current state before retrying. An execution error does not prove that an opaque command or external write had no side effects.",
            )
        };
        Self {
            text: message,
            structured: Some(
                json!({"errorCode":code,"phase":phase,"retryable":false,"nextAction":next}),
            ),
            is_error: true,
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedback_preserves_errors_and_never_infers_retry_or_authority() {
        for (tool, error, expected) in [
            (
                "bash",
                anyhow::anyhow!("SANDBOX_UNAVAILABLE: no runner"),
                "sandbox_unavailable",
            ),
            (
                "write",
                anyhow::anyhow!("FS_SANDBOX_DENIED: access changed"),
                "sandbox_denied",
            ),
            (
                "read",
                anyhow::anyhow!(std::io::Error::from(std::io::ErrorKind::NotFound))
                    .context("Cannot read file"),
                "path_not_found",
            ),
            (
                "read",
                anyhow::anyhow!("Permission denied by user"),
                "permission_denied",
            ),
            (
                "edit",
                anyhow::anyhow!("Could not find exact oldText"),
                "edit_conflict",
            ),
            (
                "prompt_agent",
                anyhow::anyhow!("Wait for the active operation to finish"),
                "agent_busy",
            ),
            (
                "mcp",
                anyhow::anyhow!("External write failed after dispatch"),
                "tool_error",
            ),
        ] {
            let output = ToolOutput::failure(tool, "execution", &error);
            assert!(output.is_error);
            assert_eq!(output.text, error.to_string());
            let details = output.structured.unwrap();
            assert_eq!(details["errorCode"], expected);
            assert_eq!(details["retryable"], false);
            assert_eq!(details["phase"], "execution");
            assert!(details["nextAction"].as_str().unwrap().len() < 512);
        }
    }
}
