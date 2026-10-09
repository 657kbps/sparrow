use clap::Parser;

#[derive(Parser)]
#[command(version, about = "Sparrow — a native Rust coding agent")]
pub(crate) struct Options {
    /// Serve Agent Client Protocol v1 over stdin/stdout, without the terminal UI.
    #[arg(long, conflicts_with_all = ["resume", "new_session"])]
    pub(crate) acp: bool,
    /// Resume the latest session for this directory.
    #[arg(long)]
    resume: bool,
    /// Explicitly start a new session (also the default).
    #[arg(long = "new", conflicts_with = "resume")]
    new_session: bool,
}
impl Options {
    pub(crate) fn resume_session(&self) -> bool {
        self.resume && !self.new_session
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_modes_and_conflicts() {
        assert!(
            !Options::try_parse_from(["sparrow"])
                .unwrap()
                .resume_session()
        );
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
}
