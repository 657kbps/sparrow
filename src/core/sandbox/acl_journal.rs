//! Durable compare-before-restore protocol, independent of Windows API bindings.
//! Control locks serialize cooperating helpers; active shared locks track live
//! sandboxed children so concurrent runs never strip a sibling's workspace ACL
//! and crashed runs recover automatically once the kernel drops their handles.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    identity: String,
    mutation: Option<Mutation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mutation {
    pub before: String,
    pub after: Option<String>,
    #[serde(default)]
    pub in_flight: bool,
}

pub(super) struct ControlLease {
    path: PathBuf,
    _control_lock: File,
    record: Record,
}

impl ControlLease {
    pub fn open(path: PathBuf, identity: String) -> Result<Self> {
        let parent = path.parent().context("Missing ACL journal directory")?;
        std::fs::create_dir_all(parent)?;
        let control_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("ctl.lock"))?;
        control_lock
            .lock()
            .context("Cannot acquire workspace ACL control lease")?;
        let record = match File::open(&path) {
            Ok(file) => {
                let record: Record = serde_json::from_reader(file)
                    .context("Corrupt ACL recovery journal; refusing to modify permissions")?;
                ensure!(
                    record.version == 1,
                    "Unsupported ACL recovery journal version {}",
                    record.version
                );
                if record.mutation.is_some() {
                    ensure!(
                        record.identity == identity,
                        "ACL journal object identity changed while recovery was pending; manual recovery required: {}",
                        path.display()
                    );
                }
                Record {
                    version: 1,
                    identity,
                    mutation: record.mutation,
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Record {
                version: 1,
                identity,
                mutation: None,
            },
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path,
            _control_lock: control_lock,
            record,
        })
    }

    pub fn has_pending_changes(&self) -> bool {
        self.record.mutation.is_some()
    }

    fn save(&self) -> Result<()> {
        let parent = self
            .path
            .parent()
            .context("Missing ACL journal directory")?;
        if self.record.mutation.is_none() {
            match std::fs::remove_file(&self.path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            #[cfg(unix)]
            File::open(parent)?.sync_all()?;
            return Ok(());
        }
        let mut stage = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut stage, &self.record)?;
        stage.write_all(b"\n")?;
        stage.as_file().sync_all()?;
        stage.persist(&self.path).map_err(|error| error.error)?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        Ok(())
    }

    /// Persist `before` BEFORE the OS mutation runs. Consecutive mutations within
    /// the same lease preserve the original pre-sandbox `before` image and verify
    /// that no external actor modified the descriptor since the previous commit.
    pub fn begin_mutation(&mut self, before: String) -> Result<()> {
        match &mut self.record.mutation {
            None => {
                self.record.mutation = Some(Mutation {
                    before,
                    after: None,
                    in_flight: true,
                });
            }
            Some(existing) => {
                ensure!(
                    !existing.in_flight && existing.after.as_deref() == Some(before.as_str()),
                    "ACL changed outside this lease before setup mutation; refusing to overwrite concurrent permissions. Journal retained for manual recovery: {}",
                    self.path.display()
                );
                existing.in_flight = true;
            }
        }
        self.save()
    }

    /// Record the kernel-canonicalized `after` descriptor immediately after the OS mutation succeeds.
    pub fn commit_mutation(&mut self, after: String) -> Result<()> {
        let existing = self
            .record
            .mutation
            .as_mut()
            .context("Missing pending ACL mutation")?;
        if existing.before == after {
            self.record.mutation = None;
        } else {
            existing.after = Some(after);
            existing.in_flight = false;
        }
        self.save()
    }

    /// Clear `in_flight` (or retire an untouched entry) when the OS mutation itself returned an error.
    pub fn abort_unapplied(&mut self, current: &str) -> Result<()> {
        if let Some(existing) = &mut self.record.mutation
            && existing.in_flight
        {
            if existing.after.is_none() && existing.before == current {
                self.record.mutation = None;
                self.save()?;
            } else if existing.after.as_deref() == Some(current) {
                existing.in_flight = false;
                self.save()?;
            }
        }
        Ok(())
    }

    pub fn recover(
        &mut self,
        mut read: impl FnMut() -> Result<String>,
        mut allow_uncommitted: impl FnMut(&str, &str) -> Result<bool>,
        mut restore: impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        let Some(mutation) = self.record.mutation.clone() else {
            return Ok(());
        };
        let current = read()?;
        if current != mutation.before {
            let matches_committed = mutation.after.as_deref() == Some(current.as_str());
            let matches_uncommitted =
                mutation.in_flight && allow_uncommitted(&mutation.before, &current)?;
            ensure!(
                matches_committed || matches_uncommitted,
                "ACL changed outside this lease; refusing to overwrite concurrent permissions. Journal retained for manual recovery: {}",
                self.path.display()
            );
            restore(&mutation.before)?;
            let restored = read()?;
            ensure!(
                restored == mutation.before,
                "ACL restoration could not be verified (got={restored}, expected={}); journal retained: {}",
                mutation.before,
                self.path.display()
            );
        }
        self.record.mutation = None;
        self.save()
    }
}

pub(super) struct ActiveShare {
    file: File,
}

impl ActiveShare {
    fn open_file(journal_path: &Path) -> Result<File> {
        Ok(OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(journal_path.with_extension("active.lock"))?)
    }

    /// Must be called while holding `ControlLease`. Returns `(share, was_sole_holder)`.
    pub fn acquire_under_control(journal_path: &Path) -> Result<(Self, bool)> {
        let probe = Self::open_file(journal_path)?;
        let no_live_peers = match probe.try_lock() {
            Ok(()) => {
                probe.unlock()?;
                true
            }
            Err(std::fs::TryLockError::WouldBlock) => false,
            Err(error) => return Err(error.into()),
        };
        drop(probe);
        let shared = Self::open_file(journal_path)?;
        shared
            .lock_shared()
            .context("Cannot acquire shared active ACL lease")?;
        Ok((Self { file: shared }, no_live_peers))
    }

    /// Must be called while holding `ControlLease` after dropping this runner's `ActiveShare`.
    pub fn no_live_peers_under_control(journal_path: &Path) -> Result<bool> {
        let probe = Self::open_file(journal_path)?;
        match probe.try_lock() {
            Ok(()) => {
                probe.unlock()?;
                Ok(true)
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub fn release(self) -> Result<()> {
        self.file.unlock()?;
        Ok(())
    }
}

/// Serialize topology checks with setup/cleanup. Different nested roots cannot
/// hold independent restoring leases: restoring either can rewrite inherited ACLs
/// belonging to the other. Root records also fence unrecovered crashed leases.
pub(super) fn coordinate_root(
    directory: &Path,
    workspace: &Path,
    journal_path: &Path,
) -> Result<File> {
    std::fs::create_dir_all(directory)?;
    let coordination = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("roots.lock"))?;
    coordination
        .lock()
        .context("Cannot coordinate ACL workspace roots")?;
    let normalized = |path: &Path| {
        // A canonical Windows path carries the \\?\ prefix, while a caller
        // can supply the same root without it. Compare resolved paths so a
        // nested lease cannot bypass coordination using the other spelling.
        let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let text = resolved.to_string_lossy().into_owned();
        PathBuf::from(if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        })
    };
    let root = normalized(workspace);
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().ends_with(".root.json") {
            continue;
        }
        let other: PathBuf = serde_json::from_reader(File::open(entry.path())?)
            .context("Corrupt ACL workspace root record")?;
        let other = normalized(&other);
        if other == root || (!other.starts_with(&root) && !root.starts_with(&other)) {
            continue;
        }
        let other_journal = entry.path().with_extension("").with_extension("json");
        ensure!(
            !other_journal.exists() && ActiveShare::no_live_peers_under_control(&other_journal)?,
            "Overlapping workspace ACL lease requires cleanup before running this root: {}",
            other.display()
        );
    }
    let record = journal_path.with_extension("root.json");
    if !record.exists() {
        let mut stage = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut stage, workspace)?;
        stage.as_file().sync_all()?;
        stage.persist(record).map_err(|error| error.error)?;
        #[cfg(unix)]
        File::open(directory)?.sync_all()?;
    }
    Ok(coordination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crash_intents_recover_external_changes_refuse_overwrite_and_clean_journals_retire() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acl.json");
        {
            let mut lease = ControlLease::open(path.clone(), "volume:file".into()).unwrap();
            assert!(!lease.has_pending_changes());
            lease.begin_mutation("original".into()).unwrap();
            assert!(lease.has_pending_changes());
            lease.abort_unapplied("original").unwrap();
            assert!(!lease.has_pending_changes());
            lease.begin_mutation("original".into()).unwrap();
            lease.commit_mutation("low".into()).unwrap();
            assert!(lease.has_pending_changes());
        }
        assert!(path.exists());
        let value = std::cell::RefCell::new("low".to_owned());
        {
            let mut lease = ControlLease::open(path.clone(), "volume:file".into()).unwrap();
            lease
                .recover(
                    || Ok(value.borrow().clone()),
                    |_, _| Ok(false),
                    |before| {
                        *value.borrow_mut() = before.into();
                        Ok(())
                    },
                )
                .unwrap();
        }
        assert_eq!(&*value.borrow(), "original");
        assert!(
            !path.exists(),
            "cleanly recovered journal should be retired so recreated directories do not collide"
        );

        // Recreating a directory after clean retirement is permitted.
        {
            let mut lease = ControlLease::open(path.clone(), "different-file".into()).unwrap();
            lease.begin_mutation("original".into()).unwrap();
            lease.commit_mutation("low".into()).unwrap();
        }
        // While pending changes exist, object-identity mismatch fails closed.
        assert!(ControlLease::open(path.clone(), "another-file".into()).is_err());

        // External admin/user permission changes are never overwritten.
        *value.borrow_mut() = "external-admin-change".into();
        let mut lease = ControlLease::open(path.clone(), "different-file".into()).unwrap();
        assert!(
            lease
                .recover(
                    || Ok(value.borrow().clone()),
                    |_, _| Ok(false),
                    |_| panic!("must not overwrite external ACL"),
                )
                .is_err()
        );
        assert!(
            path.exists(),
            "conflicting journal must remain for manual inspection"
        );
    }

    #[test]
    fn overlapping_roots_are_rejected_until_live_and_crashed_leases_are_cleaned_up() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("workspace");
        let child = root.join("child");
        let journals = directory.path().join("journals");
        let parent_journal = journals.join("parent.json");
        let child_journal = journals.join("child.json");
        let topology = coordinate_root(&journals, &root, &parent_journal).unwrap();
        let mut control = ControlLease::open(parent_journal.clone(), "parent".into()).unwrap();
        let (share, _) = ActiveShare::acquire_under_control(&parent_journal).unwrap();
        drop(topology);
        assert!(coordinate_root(&journals, &child, &child_journal).is_err());
        // Same-root helpers remain permitted.
        drop(coordinate_root(&journals, &root, &parent_journal).unwrap());
        control.begin_mutation("before".into()).unwrap();
        control.commit_mutation("after".into()).unwrap();
        share.release().unwrap();
        assert!(coordinate_root(&journals, &child, &child_journal).is_err());
        control
            .recover(|| Ok("before".into()), |_, _| Ok(false), |_| Ok(()))
            .unwrap();
        drop(control);
        let topology = coordinate_root(&journals, &child, &child_journal).unwrap();
        let _control = ControlLease::open(child_journal.clone(), "child".into()).unwrap();
        let (share, _) = ActiveShare::acquire_under_control(&child_journal).unwrap();
        drop(topology);
        assert!(coordinate_root(&journals, &root, &parent_journal).is_err());
        share.release().unwrap();
        drop(coordinate_root(&journals, &root, &parent_journal).unwrap());
    }

    #[test]
    fn shared_active_leases_restore_only_when_the_last_peer_exits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acl.json");
        let _ctl = ControlLease::open(path.clone(), "vol:1".into()).unwrap();
        let (first, first_alone) = ActiveShare::acquire_under_control(&path).unwrap();
        assert!(first_alone);
        let (second, second_alone) = ActiveShare::acquire_under_control(&path).unwrap();
        assert!(!second_alone);

        first.release().unwrap();
        assert!(!ActiveShare::no_live_peers_under_control(&path).unwrap());
        second.release().unwrap();
        assert!(ActiveShare::no_live_peers_under_control(&path).unwrap());
    }
}
