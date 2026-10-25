use clap::Parser;

#[derive(Parser)]
#[command(version, about = "Sparrow — a native Rust coding agent")]
pub(crate) struct Options {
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
        assert!(Options::try_parse_from(["sparrow", "--new", "--resume"]).is_err());
        assert!(Options::try_parse_from(["sparrow", "--acp", "--resume"]).is_err());
        assert!(Options::try_parse_from(["sparrow", "--port", "1234"]).is_err());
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
