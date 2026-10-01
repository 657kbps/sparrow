use std::path::PathBuf;

use clap::Parser;

#[derive(Parser)]
#[command(version, about = "Sparrow — a minimal terminal coding agent")]
pub(crate) struct Options {
    /// Resume the latest session for this directory. Default: start a new session.
    #[arg(long)]
    resume: bool,
    /// Explicitly start a new session (also the default; kept for compatibility).
    #[arg(long = "new", conflicts_with = "resume")]
    new_session: bool,
    /// Use a Sparrow source checkout instead of the bundled core.
    #[arg(long)]
    pub(crate) core_dir: Option<PathBuf>,
}

impl Options {
    pub(crate) fn resume_session(&self) -> bool {
        self.resume && !self.new_session
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[test]
    fn starts_new_sessions_by_default_and_resumes_only_when_requested() {
        assert!(
            !Options::try_parse_from(["sparrow"])
                .unwrap()
                .resume_session()
        );
        assert!(
            !Options::try_parse_from(["sparrow", "--new"])
                .unwrap()
                .resume_session()
        );
        assert!(
            Options::try_parse_from(["sparrow", "--resume"])
                .unwrap()
                .resume_session()
        );
    }

    #[test]
    fn selects_default_core_unless_a_source_checkout_is_provided() {
        assert!(
            Options::try_parse_from(["sparrow"])
                .unwrap()
                .core_dir
                .is_none()
        );
        assert_eq!(
            Options::try_parse_from(["sparrow", "--core-dir", "/tmp/source"])
                .unwrap()
                .core_dir,
            Some(PathBuf::from("/tmp/source"))
        );
    }

    #[test]
    fn rejects_conflicting_session_flags() {
        assert!(Options::try_parse_from(["sparrow", "--new", "--resume"]).is_err());
    }
}
