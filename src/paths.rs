//! One home-directory policy for configuration, logs and the terminal UI.
use anyhow::{Context, Result, ensure};
use std::{ffi::OsString, path::PathBuf};

pub(crate) fn home() -> Result<PathBuf> {
    resolve_home(
        cfg!(windows),
        std::env::var_os("USERPROFILE"),
        dirs::home_dir,
    )
}

fn resolve_home(
    windows: bool,
    profile: Option<OsString>,
    fallback: impl FnOnce() -> Option<PathBuf>,
) -> Result<PathBuf> {
    // Windows Known Folder APIs ignore environment overrides. Honor an explicit
    // native profile consistently, including isolated ACP and TUI processes.
    if windows && let Some(profile) = profile.filter(|value| !value.is_empty()) {
        let profile = PathBuf::from(profile);
        ensure!(
            profile.is_absolute(),
            "USERPROFILE must be an absolute path"
        );
        return Ok(profile);
    }
    fallback().context("Cannot determine home directory")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_absolute_override_does_not_consult_known_folders() {
        let profile = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve_home(
                true,
                Some(profile.path().as_os_str().to_owned()),
                || panic!("override must win")
            )
            .unwrap(),
            profile.path(),
        );
        assert!(
            resolve_home(true, Some("relative-profile".into()), || None)
                .unwrap_err()
                .to_string()
                .contains("absolute")
        );
    }

    #[test]
    fn missing_empty_and_unix_profiles_use_the_platform_home() {
        let home = tempfile::tempdir().unwrap();
        for profile in [None, Some(OsString::new())] {
            assert_eq!(
                resolve_home(true, profile, || Some(home.path().into())).unwrap(),
                home.path()
            );
        }
        assert_eq!(
            resolve_home(false, Some("ignored".into()), || Some(home.path().into())).unwrap(),
            home.path()
        );
        assert!(resolve_home(false, None, || None).is_err());
    }
}
