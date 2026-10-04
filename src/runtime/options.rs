use clap::Parser;

#[derive(Parser)]
#[command(version, about = "Sparrow — a native Rust coding agent")]
pub(crate) struct Options {
    /// Start only the authenticated JSON-RPC core service, without the terminal UI.
    #[arg(long,conflicts_with_all=["resume","new_session"])]
    pub(crate) rpc: bool,
    /// RPC listen port. Zero (the default) asks the OS for an available port.
    #[arg(long, default_value_t = 0, requires = "rpc")]
    pub(crate) port: u16,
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
        assert!(Options::try_parse_from(["sparrow", "--rpc"]).unwrap().rpc);
        assert_eq!(
            Options::try_parse_from(["sparrow", "--rpc", "--port", "1234"])
                .unwrap()
                .port,
            1234
        );
        assert!(Options::try_parse_from(["sparrow", "--new", "--resume"]).is_err());
        assert!(Options::try_parse_from(["sparrow", "--rpc", "--resume"]).is_err());
        assert!(Options::try_parse_from(["sparrow", "--port", "1234"]).is_err());
    }
}
