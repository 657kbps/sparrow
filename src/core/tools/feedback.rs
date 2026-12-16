//! Small, typed recovery hints. Failed calls are evidence, not permission grants
//! or instructions to retry unchanged operations (especially opaque side effects).
use super::*;

impl ToolOutput {
    pub(crate) fn failure(_tool: &str, phase: &str, error: &anyhow::Error) -> Self {
        let message = crate::logging::redact(&error.to_string());
        let (code, next) = if error.chain().any(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        }) {
            (
                "path_not_found",
                "Verify the working directory and exact path before retrying. Do not repeatedly guess paths.",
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
                SHELL_TOOL,
                anyhow::anyhow!(std::io::Error::from(std::io::ErrorKind::NotFound))
                    .context("Cannot start shell"),
                "path_not_found",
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
