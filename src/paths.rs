//! One home-directory policy for configuration, logs and the terminal UI.
use anyhow::{Context, Result};
use std::path::PathBuf;

pub(crate) fn home() -> Result<PathBuf> {
    dirs::home_dir().context("Cannot determine home directory")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_is_available_in_the_test_environment() {
        assert!(home().is_ok());
    }
}
