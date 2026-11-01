//! Fsynced, checksummed redo records. A new base epoch makes old WAL records
//! harmless if a crash happens between base replacement and WAL retirement.
use super::*;
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    sync::Mutex,
};

const MAX_RECORDS: u64 = 64;
const MAX_WAL_BYTES: u64 = 8 * 1024 * 1024;
const MAX_FRAME_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Journal(Mutex<HashMap<String, Head>>);

struct Head {
    epoch: String,
    sequence: u64,
    digest: String,
    session: Session,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    epoch: String,
    sequence: u64,
    previous: String,
    digest: String,
    header: SessionHeader,
    payload: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    length: usize,
    indices: Vec<usize>,
    carrier: storage::StoredSession,
}

pub(super) fn sidecar(path: &Path, extension: &str) -> PathBuf {
    path.with_extension(extension)
}

fn feed(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

fn frame_digest(
    epoch: &str,
    sequence: u64,
    previous: &str,
    header: &SessionHeader,
    payload: &str,
) -> Result<String> {
    let mut hash = Sha256::new();
    feed(&mut hash, epoch.as_bytes());
    hash.update(sequence.to_le_bytes());
    feed(&mut hash, previous.as_bytes());
    feed(&mut hash, &serde_json::to_vec(header)?);
    feed(&mut hash, payload.as_bytes());
    Ok(format!("{:x}", hash.finalize()))
}

fn private_options() -> OpenOptions {
    #[cfg_attr(not(unix), expect(unused_mut, reason = "Mode bits are Unix-only"))]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn check(cancel: Option<&CancellationToken>, shutdown: Option<&CancellationToken>) -> Result<()> {
    ensure!(
        shutdown.is_none_or(|token| !token.is_cancelled()),
        "Session writer stopped for exit"
    );
    ensure!(
        cancel.is_none_or(|token| !token.is_cancelled()),
        "Operation cancelled before session commit"
    );
    Ok(())
}

fn atomic(
    path: &Path,
    write: impl FnOnce(&mut dyn Write) -> Result<()>,
    cancel: Option<&CancellationToken>,
    shutdown: Option<&CancellationToken>,
) -> Result<()> {
    let parent = path.parent().context("Missing snapshot parent")?;
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut writer = std::io::BufWriter::new(&mut stage);
        write(&mut writer)?;
        writer.flush()?;
    }
    stage.as_file().sync_all()?;
    check(cancel, shutdown)?;
    // `NamedTempFile::persist` replaces through MoveFileExW on Windows, which
    // fails while a reader still holds the base open. `fs::rename` replaces the
    // destination by handle, so concurrent readers keep working.
    let (file, staged) = stage.keep()?;
    drop(file);
    if let Err(error) = std::fs::rename(&staged, path) {
        let _ = std::fs::remove_file(&staged);
        return Err(error.into());
    }
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn checkpoints_unchanged(previous: &Session, current: &Session) -> bool {
    previous.context_generation == current.context_generation
        && previous.checkpoints.len() == current.checkpoints.len()
        && previous
            .checkpoints
            .iter()
            .zip(&current.checkpoints)
            .all(|(old, new)| {
                old.id == new.id
                    && old.generation == new.generation
                    && old.estimated_context_tokens == new.estimated_context_tokens
            })
}

/// Validates existing WAL frames under the file lock and truncates a torn final
/// append before appending a new frame in the same epoch.
fn prepare_wal_for_append(wal: &Path, session_id: &str, epoch: &str) -> Result<(u64, String, u64)> {
    let file = match private_options().read(true).write(true).open(wal) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((0, String::new(), 0));
        }
        Err(error) => return Err(error.into()),
    };
    let mut reader = std::io::BufReader::new(&file);
    let mut valid_len = 0u64;
    let mut sequence = 0u64;
    let mut previous = String::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let bytes = reader
            .by_ref()
            .take(MAX_FRAME_BYTES)
            .read_until(b'\n', &mut line)?;
        if bytes == 0 {
            break;
        }
        if !line.ends_with(b"\n") {
            ensure!(
                reader.fill_buf()?.is_empty(),
                "Oversized session WAL record"
            );
            drop(reader);
            file.set_len(valid_len)?;
            file.sync_all()?;
            break;
        }
        let frame: Frame = serde_json::from_slice(&line).context("Corrupt session WAL record")?;
        if frame.epoch == epoch {
            let expected = frame_digest(
                epoch,
                frame.sequence,
                &frame.previous,
                &frame.header,
                &frame.payload,
            )?;
            ensure!(
                frame.sequence == sequence + 1
                    && frame.previous == previous
                    && frame.digest == expected
                    && frame.header.id == session_id
                    && frame.header.journal_epoch.as_deref() == Some(epoch),
                "Session WAL sequence/checksum mismatch"
            );
            sequence = frame.sequence;
            previous = frame.digest;
        }
        valid_len = valid_len.saturating_add(bytes as u64);
    }
    Ok((sequence, previous, valid_len))
}

impl Journal {
    pub fn forget(&self, id: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    }

    pub fn commit(
        &self,
        path: &Path,
        session: Session,
        force: bool,
        cancel: Option<&CancellationToken>,
        shutdown: Option<&CancellationToken>,
    ) -> Result<()> {
        check(cancel, shutdown)?;
        let lock = private_options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(sidecar(path, "lock"))?;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    check(cancel, shutdown)?;
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => return Err(error.into()),
            }
        }
        let wal = sidecar(path, "wal");
        let mut heads = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let started = std::time::Instant::now();
        let append_candidate = heads.get(&session.id).and_then(|head| {
            if force
                || head.sequence >= MAX_RECORDS
                || !checkpoints_unchanged(&head.session, &session)
            {
                return None;
            }
            if read_header(path).ok()?.journal_epoch.as_deref() != Some(head.epoch.as_str()) {
                return None;
            }
            let (seq, digest, wal_len) =
                prepare_wal_for_append(&wal, &session.id, &head.epoch).ok()?;
            (seq == head.sequence && digest == head.digest && wal_len < MAX_WAL_BYTES)
                .then_some(wal_len)
        });

        let next = if let Some(wal_len) = append_candidate {
            let head = heads.get(&session.id).expect("verified head");
            let mut indices = Vec::new();
            let mut changed = Vec::new();
            for (index, cell) in session.messages.cells().iter().enumerate() {
                if head
                    .session
                    .messages
                    .cells()
                    .get(index)
                    .is_none_or(|old| !old.same(cell))
                {
                    indices.push(index);
                    changed.push((**cell).clone());
                }
            }
            let mut carrier = session.clone();
            carrier.checkpoints.clear();
            carrier.messages = changed.into();
            // Always pass through StoredSession::encode so WAL frames enforce the
            // same depth bounds and ProviderState invariants as base snapshots.
            let encoded_carrier = storage::StoredSession::encode(carrier)?;
            let payload = serde_json::to_string(&Delta {
                length: session.messages.len(),
                indices,
                carrier: encoded_carrier,
            })?;
            let sequence = head.sequence + 1;
            let mut header = SessionHeader::of(&session);
            header.journal_epoch = Some(head.epoch.clone());
            let digest = frame_digest(&head.epoch, sequence, &head.digest, &header, &payload)?;
            let frame = Frame {
                epoch: head.epoch.clone(),
                sequence,
                previous: head.digest.clone(),
                digest: digest.clone(),
                header,
                payload,
            };
            let encoded = serde_json::to_vec(&frame)?;
            if encoded.len() as u64 <= MAX_WAL_BYTES
                && wal_len + encoded.len() as u64 <= MAX_WAL_BYTES * 2
            {
                check(cancel, shutdown)?;
                let mut file = private_options()
                    .read(true)
                    .write(true)
                    .create(true)
                    .open(&wal)?;
                file.seek(SeekFrom::End(0))?;
                file.write_all(&encoded)?;
                file.write_all(b"\n")?;
                let syncing = std::time::Instant::now();
                file.sync_all()?;
                // fsync(file) alone does not make a newly created WAL name
                // durable. Acknowledged tool results must survive system crashes.
                #[cfg(unix)]
                File::open(path.parent().context("Missing snapshot parent")?)?.sync_all()?;
                crate::logging::log(
                    crate::logging::Level::Debug,
                    "Session WAL committed",
                    json!({
                        "sequence": sequence,
                        "bytes": encoded.len(),
                        "encodeWriteMs": started.elapsed().as_millis().saturating_sub(syncing.elapsed().as_millis()),
                        "fsyncMs": syncing.elapsed().as_millis(),
                    }),
                );
                Some((head.epoch.clone(), sequence, digest))
            } else {
                None
            }
        } else {
            None
        };

        let next = match next {
            Some((epoch, sequence, digest)) => Head {
                epoch,
                sequence,
                digest,
                session,
            },
            None => {
                let epoch = uuid::Uuid::new_v4().to_string();
                let mut header = SessionHeader::of(&session);
                header.journal_epoch = Some(epoch.clone());
                let encoded = storage::StoredSession::encode(session.clone())?;
                atomic(
                    path,
                    |writer| {
                        serde_json::to_writer(&mut *writer, &header)?;
                        writer.write_all(b"\n")?;
                        serde_json::to_writer(&mut *writer, &encoded)?;
                        writer.write_all(b"\n")?;
                        Ok(())
                    },
                    cancel,
                    shutdown,
                )?;
                // A crash before removal leaves only records from the retired epoch.
                match std::fs::remove_file(&wal) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
                crate::logging::log(
                    crate::logging::Level::Debug,
                    "Session base compacted",
                    json!({"durationMs": started.elapsed().as_millis()}),
                );
                Head {
                    epoch,
                    sequence: 0,
                    digest: String::new(),
                    session,
                }
            }
        };
        heads.insert(next.session.id.clone(), next);
        Ok(())
    }
}

fn visit_wal_frames(
    path: &Path,
    header: &SessionHeader,
    mut on_frame: impl FnMut(Frame) -> Result<()>,
) -> Result<()> {
    let Some(epoch) = &header.journal_epoch else {
        return Ok(());
    };
    let file = match File::open(sidecar(path, "wal")) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let mut reader = std::io::BufReader::new(file);
    let mut sequence = 0u64;
    let mut previous = String::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader
            .by_ref()
            .take(MAX_FRAME_BYTES)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        // Only a torn final append is recoverable; malformed complete records fail closed.
        if !line.ends_with(b"\n") {
            ensure!(
                reader.fill_buf()?.is_empty(),
                "Oversized session WAL record"
            );
            break;
        }
        let frame: Frame = serde_json::from_slice(&line).context("Corrupt session WAL record")?;
        if &frame.epoch != epoch {
            continue;
        }
        let expected = frame_digest(
            epoch,
            frame.sequence,
            &frame.previous,
            &frame.header,
            &frame.payload,
        )?;
        ensure!(
            frame.sequence == sequence + 1
                && frame.previous == previous
                && frame.digest == expected
                && frame.header.id == header.id
                && frame.header.journal_epoch.as_deref() == Some(epoch.as_str()),
            "Session WAL sequence/checksum mismatch"
        );
        sequence = frame.sequence;
        previous = frame.digest.clone();
        on_frame(frame)?;
    }
    Ok(())
}

pub(super) fn replay(path: &Path, header: &SessionHeader, mut session: Session) -> Result<Session> {
    visit_wal_frames(path, header, |frame| {
        let delta: Delta =
            serde_json::from_str(&frame.payload).context("Corrupt session WAL delta")?;
        ensure!(
            delta.indices.windows(2).all(|pair| pair[0] < pair[1]),
            "Invalid session WAL message index order"
        );
        let mut carrier = delta
            .carrier
            .decode()
            .context("Invalid session WAL payload")?;
        ensure!(
            carrier.id == session.id
                && carrier.owner == session.owner
                && carrier.checkpoints.is_empty()
                && carrier.messages.len() == delta.indices.len(),
            "Session WAL identity mismatch"
        );
        let mut messages = std::mem::take(&mut session.messages);
        messages.truncate(delta.length);
        let changed: Vec<Message> = std::mem::take(&mut carrier.messages).into_iter().collect();
        for (index, message) in delta.indices.into_iter().zip(changed) {
            ensure!(
                index <= messages.len() && index < delta.length,
                "Invalid session WAL message index"
            );
            if index == messages.len() {
                messages.push(message);
            } else {
                messages[index] = message;
            }
        }
        ensure!(
            messages.len() == delta.length,
            "Incomplete session WAL delta"
        );
        let checkpoints = std::mem::take(&mut session.checkpoints);
        carrier.messages = messages;
        carrier.checkpoints = checkpoints;
        session = carrier;
        Ok(())
    })?;
    Ok(session)
}

/// Base replacement and WAL retirement are separate operations. Recheck the
/// epoch after reading both so a reader never returns an old base without its WAL.
/// Optimistic retries keep read-only inspection independent of writer lock files.
pub(super) fn consistent_read<T>(
    path: &Path,
    mut read: impl FnMut(std::io::BufReader<File>, &SessionHeader) -> Result<T>,
) -> Result<T> {
    for _ in 0..8 {
        let mut reader = std::io::BufReader::new(File::open(path)?);
        let header = read_header_line(&mut reader)?;
        let result = read(reader, &header);
        let current = read_header(path)?;
        if current.id == header.id && current.journal_epoch == header.journal_epoch {
            return result;
        }
    }
    anyhow::bail!("Session snapshot kept changing during read; retry inspection")
}

pub(super) fn catalog_header(path: &Path) -> Result<SessionHeader> {
    consistent_read(path, |_, base| {
        let mut header = base.clone();
        if !matches!(header.format_version, 3 | SESSION_FORMAT_VERSION)
            || header.journal_epoch.is_none()
        {
            return Ok(header);
        }
        visit_wal_frames(path, base, |frame| {
            header = frame.header;
            Ok(())
        })?;
        Ok(header)
    })
}
