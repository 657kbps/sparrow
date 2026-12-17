use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    version,
    about = "Sparrow — a native Rust coding agent",
    args_conflicts_with_subcommands = true
)]
pub(crate) struct Options {
    #[command(subcommand)]
    pub(crate) command: Option<Subcommands>,
    /// Serve Agent Client Protocol v1 over stdin/stdout, without the terminal UI.
    #[arg(long, conflicts_with_all = ["resume", "new_session"])]
    pub(crate) acp: bool,
    /// Resume the latest session for this directory, or the given session ID.
    #[arg(long, num_args = 0..=1, value_name = "SESSION_ID")]
    resume: Option<Option<String>>,
    /// Explicitly start a new session (also the default).
    #[arg(long = "new", conflicts_with = "resume")]
    new_session: bool,
}
#[derive(Subcommand)]
pub(crate) enum Subcommands {
    /// Inspect a local snapshot without restoring it or printing the full conversation.
    Inspect {
        path: std::path::PathBuf,
        /// Zero-based message index; omit for statistics only.
        #[arg(long)]
        offset: Option<usize>,
        /// Maximum page size (1..=50); text excerpts are limited to 512 characters.
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u8).range(1..=50))]
        limit: u8,
        /// Optional bounded regex over message text and tool names/arguments.
        #[arg(long, requires = "offset")]
        pattern: Option<String>,
    },
    /// Manage authentication for configured MCP servers (no model setup needed).
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// Remove cached files.
    Clean {
        /// Remove cached pasted images.
        #[arg(long)]
        images: bool,
        /// Remove log files.
        #[arg(long)]
        logs: bool,
    },
}
#[derive(Subcommand)]
pub(crate) enum McpAction {
    /// Log in using OAuth authorization code + PKCE and a loopback callback.
    Login {
        server: String,
        /// Print the authorization URL without opening a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Delete locally cached OAuth credentials (does not revoke remote tokens).
    Logout { server: String },
}
impl Options {
    pub(crate) fn resume_session(&self) -> bool {
        self.resume.is_some() && !self.new_session
    }

    pub(crate) fn resume_id(&self) -> Option<&str> {
        self.resume.as_ref().and_then(|id| id.as_deref())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inspection_is_read_only_statistics_by_default_and_bounds_pages() {
        let options = Options::try_parse_from(["sparrow", "inspect", "snapshot.jsonl"]).unwrap();
        assert!(matches!(
            options.command,
            Some(Subcommands::Inspect {
                offset: None,
                limit: 10,
                ..
            })
        ));
        for arguments in [
            vec!["sparrow", "inspect", "snapshot.jsonl", "--limit", "51"],
            vec![
                "sparrow",
                "inspect",
                "snapshot.jsonl",
                "--pattern",
                "secret",
            ],
            vec!["sparrow", "--acp", "inspect", "snapshot.jsonl"],
        ] {
            assert!(Options::try_parse_from(arguments).is_err());
        }
    }

    #[test]
    fn startup_modes_and_conflicts() {
        let options = Options::try_parse_from(["sparrow"]).unwrap();
        assert!(!options.resume_session());
        assert!(options.resume_id().is_none());
        assert!(
            Options::try_parse_from(["sparrow", "--resume"])
                .unwrap()
                .resume_session()
        );
        assert!(Options::try_parse_from(["sparrow", "--acp"]).unwrap().acp);
        assert!(Options::try_parse_from(["sparrow", "--rpc"]).is_err());
        assert!(Options::try_parse_from(["sparrow", "--sparrow-sandbox-runner"]).is_err());
        assert!(Options::try_parse_from(["sparrow", "--new", "--resume"]).is_err());
        assert!(Options::try_parse_from(["sparrow", "--acp", "--resume"]).is_err());
        assert!(Options::try_parse_from(["sparrow", "--port", "1234"]).is_err());
    }

    #[test]
    fn mcp_auth_commands_are_explicit_and_exclude_session_modes() {
        let options =
            Options::try_parse_from(["sparrow", "mcp", "login", "remote", "--no-browser"]).unwrap();
        assert!(
            matches!(options.command, Some(Subcommands::Mcp { action: McpAction::Login { server, no_browser: true } }) if server == "remote")
        );
        assert!(matches!(
            Options::try_parse_from(["sparrow", "mcp", "logout", "remote"])
                .unwrap()
                .command,
            Some(Subcommands::Mcp {
                action: McpAction::Logout { .. }
            })
        ));
        for args in [
            vec!["sparrow", "mcp", "login"],
            vec!["sparrow", "--acp", "mcp", "login", "remote"],
            vec!["sparrow", "--resume", "mcp", "logout", "remote"],
            vec!["sparrow", "--new", "mcp", "logout", "remote"],
            vec!["sparrow", "mcp", "logout", "remote", "--no-browser"],
        ] {
            assert!(Options::try_parse_from(args).is_err());
        }
    }

    #[test]
    fn bare_resume_still_selects_the_latest_session() {
        let options = Options::try_parse_from(["sparrow", "--resume"]).unwrap();
        assert!(options.resume_session());
        assert!(options.resume_id().is_none());
    }

    #[test]
    fn explicit_session_id_is_kept_verbatim() {
        let id = "3f8a1d6e-0b7c-4a51-9f2e-6d3c8a4b7e10";
        let spaced = Options::try_parse_from(["sparrow", "--resume", id]).unwrap();
        let joined = Options::try_parse_from(["sparrow", &format!("--resume={id}")]).unwrap();
        for options in [spaced, joined] {
            assert!(options.resume_session());
            assert_eq!(options.resume_id(), Some(id));
            assert!(!options.new_session);
        }
    }

    #[test]
    fn explicit_session_id_keeps_the_startup_conflicts() {
        let id = "3f8a1d6e-0b7c-4a51-9f2e-6d3c8a4b7e10";
        assert!(Options::try_parse_from(["sparrow", "--new", "--resume", id]).is_err());
        assert!(Options::try_parse_from(["sparrow", "--acp", "--resume", id]).is_err());
    }
}
