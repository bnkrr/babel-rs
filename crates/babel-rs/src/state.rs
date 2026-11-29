use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use babel_protocol::RouterId;
use babel_router::SequenceStore;
use serde::{Deserialize, Serialize};
use thiserror::Error;

const STATE_VERSION: u8 = 3;
const BLOCK_SIZE: u16 = 32;
static TEMPORARY_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct LoadedState {
    pub router_id: RouterId,
    pub sequence_number: u16,
    pub store: StateStore,
}

#[derive(Clone, Debug)]
pub struct StateStore {
    sender: mpsc::Sender<WriteRequest>,
    pending: Arc<Reservation>,
}

#[derive(Debug)]
struct Reservation {
    resume: AtomicU16,
    queued: AtomicBool,
}

#[derive(Debug)]
enum WriteRequest {
    Reserve,
    Final(u16, tokio::sync::oneshot::Sender<Result<(), StateError>>),
}

// One number before the boundary, ask the writer to reserve the next block.
// This also covers a clean restart on the last number of a block.
fn next_resume(seqno: u16) -> u16 {
    (seqno.wrapping_add(1) | (BLOCK_SIZE - 1)).wrapping_add(1)
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DiskState {
    version: u8,
    router_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sequence_number: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resume_seqno: Option<u16>,
}

#[derive(Debug, Error)]
pub enum StateError {
    #[error("invalid router-id; expected 16 hexadecimal digits, optionally separated by colons")]
    InvalidRouterId,
    #[error("unsupported state version {0}")]
    UnsupportedVersion(u8),
    #[error("sequence fields do not match state version {0}")]
    InvalidSequenceFields(u8),
    #[error("invalid state: {0}")]
    InvalidState(#[from] toml::de::Error),
    #[error("encode state: {0}")]
    Encode(#[from] toml::ser::Error),
    #[error("state I/O: {0}")]
    Io(#[from] std::io::Error),
}

pub fn load_or_create(
    explicit: Option<&str>,
    path: &Path,
    ownership: Option<Arc<crate::ownership::ProtocolOwnership>>,
) -> Result<LoadedState, StateError> {
    let configured_id = explicit.map(parse_router_id).transpose()?;
    let existing = match fs::read_to_string(path) {
        Ok(value) => Some(parse_disk_state(&value)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let router_id = match configured_id.or_else(|| existing.as_ref().map(|state| state.router_id)) {
        Some(id) => id,
        None => random_router_id()?,
    };
    let sequence_number =
        initial_sequence_number(router_id, existing.as_ref(), random_sequence_number)?;
    let resume = next_resume(sequence_number);
    let path = path.to_owned();
    // A newly generated identity has no other durable source. Once the ID is
    // known, even startup reservation I/O can run alongside routing.
    let new_identity = configured_id.is_none() && existing.is_none();
    if new_identity {
        write_state(&path, router_id, resume)?;
    }
    let pending = Arc::new(Reservation {
        resume: AtomicU16::new(resume),
        queued: AtomicBool::new(false),
    });
    let (sender, receiver) = mpsc::channel();
    let worker_pending = pending.clone();
    std::thread::Builder::new()
        .name("babel-checkpoint".into())
        .spawn(move || {
            // An outstanding write may outlive the bounded shutdown wait.
            let _ownership = ownership;
            run_writer(
                receiver,
                &worker_pending,
                new_identity.then_some(resume),
                |value| write_state(&path, router_id, value),
            );
        })?;
    let store = StateStore { sender, pending };
    if !new_identity {
        store.notify();
    }
    Ok(LoadedState {
        router_id,
        sequence_number,
        store,
    })
}

fn write_state(path: &Path, router_id: RouterId, resume_seqno: u16) -> Result<(), StateError> {
    let state = DiskState {
        version: STATE_VERSION,
        router_id: format_router_id(router_id),
        sequence_number: None,
        resume_seqno: Some(resume_seqno),
    };
    write_atomic(path, &toml::to_string(&state)?)?;
    Ok(())
}

fn run_writer(
    receiver: mpsc::Receiver<WriteRequest>,
    pending: &Reservation,
    mut saved: Option<u16>,
    mut write: impl FnMut(u16) -> Result<(), StateError>,
) {
    let mut retry_at: Option<Instant> = None;
    loop {
        let message = match retry_at {
            Some(deadline) => {
                match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(message) => message,
                    Err(mpsc::RecvTimeoutError::Timeout) => WriteRequest::Reserve,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            None => match receiver.recv() {
                Ok(message) => message,
                Err(_) => return,
            },
        };
        let value = match message {
            WriteRequest::Final(value, answer) => {
                // No more sequence updates follow the orderly checkpoint.
                let result = if saved == Some(value) {
                    Ok(())
                } else {
                    write(value)
                };
                let _ = answer.send(result);
                return;
            }
            WriteRequest::Reserve => {
                pending.queued.store(false, Ordering::SeqCst);
                if retry_at.is_some_and(|deadline| Instant::now() < deadline) {
                    continue;
                }
                pending.resume.load(Ordering::SeqCst)
            }
        };
        if saved == Some(value) {
            retry_at = None;
            continue;
        }
        match write(value) {
            Ok(()) => {
                saved = Some(value);
                retry_at = None;
            }
            Err(error) => {
                // A failed parent fsync can follow a successful rename.
                saved = None;
                if retry_at.is_none() {
                    tracing::warn!(%error, "sequence reservation failed; routing continues, retrying in background");
                }
                retry_at = Some(Instant::now() + Duration::from_secs(5));
            }
        }
    }
}

impl StateStore {
    fn notify(&self) {
        if !self.pending.queued.swap(true, Ordering::SeqCst) {
            let _ = self.sender.send(WriteRequest::Reserve);
        }
    }
}

#[async_trait]
impl SequenceStore for StateStore {
    fn sequence_changed(&self, sequence_number: u16) {
        let resume = next_resume(sequence_number);
        if self.pending.resume.swap(resume, Ordering::SeqCst) != resume {
            self.notify();
        }
    }

    async fn persist(
        &self,
        sequence_number: u16,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let (send, receive) = tokio::sync::oneshot::channel();
        self.sender
            .send(WriteRequest::Final(sequence_number.wrapping_add(1), send))?;
        receive.await??;
        Ok(())
    }
}

fn parse_disk_state(value: &str) -> Result<LoadedDiskState, StateError> {
    // Accept the pre-v0.1 single-line Router-ID once and rewrite it immediately.
    if !value.contains('=') {
        return Ok(LoadedDiskState {
            router_id: parse_router_id(value.trim())?,
            resume_seqno: None,
        });
    }
    let state: DiskState = toml::from_str(value)?;
    let resume_seqno = match (state.version, state.sequence_number, state.resume_seqno) {
        (1 | 2, Some(last), None) => Some(last.wrapping_add(1)),
        (2, None, None) => None,
        (STATE_VERSION, None, Some(resume)) => Some(resume),
        (version @ 1..=STATE_VERSION, _, _) => {
            return Err(StateError::InvalidSequenceFields(version));
        }
        (version, _, _) => return Err(StateError::UnsupportedVersion(version)),
    };
    Ok(LoadedDiskState {
        router_id: parse_router_id(&state.router_id)?,
        resume_seqno,
    })
}

struct LoadedDiskState {
    router_id: RouterId,
    resume_seqno: Option<u16>,
}

fn initial_sequence_number(
    router_id: RouterId,
    existing: Option<&LoadedDiskState>,
    random: impl FnOnce() -> Result<u16, StateError>,
) -> Result<u16, StateError> {
    match existing
        .filter(|state| state.router_id == router_id)
        .and_then(|state| state.resume_seqno)
    {
        Some(sequence_number) => Ok(sequence_number),
        None => random(),
    }
}

pub fn parse_router_id(value: &str) -> Result<RouterId, StateError> {
    let compact: String = value.chars().filter(|value| *value != ':').collect();
    if compact.len() != 16 || !compact.is_ascii() {
        return Err(StateError::InvalidRouterId);
    }
    let mut raw = [0u8; 8];
    for (index, byte) in raw.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&compact[index * 2..index * 2 + 2], 16)
            .map_err(|_| StateError::InvalidRouterId)?;
    }
    RouterId::new(raw).ok_or(StateError::InvalidRouterId)
}

fn random_router_id() -> Result<RouterId, StateError> {
    loop {
        let mut raw = [0u8; 8];
        File::open("/dev/urandom")?.read_exact(&mut raw)?;
        if let Some(id) = RouterId::new(raw) {
            return Ok(id);
        }
    }
}

fn random_sequence_number() -> Result<u16, StateError> {
    let mut raw = [0u8; 2];
    File::open("/dev/urandom")?.read_exact(&mut raw)?;
    Ok(u16::from_be_bytes(raw))
}

fn format_router_id(id: RouterId) -> String {
    id.octets()
        .iter()
        .map(|value| format!("{value:02x}"))
        .collect()
}

pub(crate) fn write_atomic(path: &Path, value: &str) -> Result<(), std::io::Error> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let temporary = loop {
        let id = TEMPORARY_ID.fetch_add(1, Ordering::Relaxed);
        let mut candidate = PathBuf::from(path);
        candidate.set_extension(format!("tmp.{}.{id}", std::process::id()));
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let (temporary_path, mut file) = temporary;
    let result = (|| {
        file.write_all(value.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary_path, path)?;
        File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "babel-rs-state-test-{}-{}",
                std::process::id(),
                TEMPORARY_ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn state_path(&self) -> PathBuf {
            self.0.join("state.toml")
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn on_disk(path: &Path) -> DiskState {
        toml::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn parses_colon_form() {
        assert_eq!(
            parse_router_id("01:02:03:04:05:06:07:08").unwrap().octets(),
            [1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    fn reserved(path: &Path, expected: u16) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if fs::read_to_string(path)
                .ok()
                .and_then(|s| toml::from_str::<DiskState>(&s).ok())
                .is_some_and(|state| {
                    state.version == STATE_VERSION && state.resume_seqno == Some(expected)
                })
            {
                return;
            }
            assert!(Instant::now() < deadline, "reservation {expected} missing");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[tokio::test]
    async fn upgrades_checkpoints_reserves_across_wrap_and_restarts() {
        let directory = TestDirectory::new();
        let path = directory.state_path();
        for version in [1, 2] {
            fs::write(&path, format!("version = {version}\nrouter_id = \"0102030405060708\"\nsequence_number = 65532\n")).unwrap();
            let loaded = load_or_create(None, &path, None).unwrap();
            assert_eq!(loaded.sequence_number, 65533);
            reserved(&path, 0);
            loaded.store.sequence_changed(65535);
            reserved(&path, 32);
            loaded.store.sequence_changed(0);
            loaded.store.persist(0).await.unwrap();
            assert_eq!(on_disk(&path).resume_seqno, Some(1));
            for (start, resume) in [(1, 32), (32, 64), (64, 96)] {
                let next = load_or_create(None, &path, None).unwrap();
                assert_eq!(next.sequence_number, start);
                reserved(&path, resume);
            }
        }
    }

    #[test]
    fn identity_only_and_changed_identity_use_fresh_sequence() {
        let id = parse_router_id("0102030405060708").unwrap();
        let other = parse_router_id("0807060504030201").unwrap();
        for text in [
            "0102030405060708",
            "version = 2\nrouter_id = \"0102030405060708\"",
        ] {
            let saved = parse_disk_state(text).unwrap();
            assert_eq!(
                initial_sequence_number(id, Some(&saved), || Ok(42)).unwrap(),
                42
            );
        }
        let saved = LoadedDiskState {
            router_id: other,
            resume_seqno: Some(123),
        };
        assert_eq!(
            initial_sequence_number(id, Some(&saved), || Ok(42)).unwrap(),
            42
        );
    }

    #[test]
    fn failed_reservations_retry_the_latest_block_without_another_sequence_change() {
        let (sender, receiver) = mpsc::channel();
        let (attempt, observed) = mpsc::channel();
        let store = StateStore {
            sender,
            pending: Arc::new(Reservation {
                resume: AtomicU16::new(32),
                queued: AtomicBool::new(false),
            }),
        };
        let pending = store.pending.clone();
        let writer = std::thread::spawn(move || {
            let mut first = true;
            run_writer(receiver, &pending, None, |value| {
                attempt.send(value).unwrap();
                if std::mem::take(&mut first) {
                    return Err(std::io::Error::other("disk full").into());
                }
                Ok(())
            });
        });
        store.notify();
        assert_eq!(observed.recv_timeout(Duration::from_secs(2)).unwrap(), 32);
        store.sequence_changed(63);
        store.sequence_changed(95);
        assert_eq!(observed.recv_timeout(Duration::from_secs(8)).unwrap(), 128);
        drop(store);
        writer.join().unwrap();
    }

    #[test]
    fn invalid_state_cannot_be_silently_replaced() {
        let directory = TestDirectory::new();
        let path = directory.state_path();
        for value in [
            "version = 1\nrouter_id = \"0102030405060708\"\n",
            "version = 3\nrouter_id = \"0102030405060708\"\n",
            "version = 3\nrouter_id = \"0102030405060708\"\nresume_seqno = 32\nsequence_number = 2\n",
            "version = 4\nrouter_id = \"0102030405060708\"\nresume_seqno = 32\n",
            "version = 2\nrouter_id = \"0102030405060708\"\nsequence_number = 65536\n",
            "version = 2\nrouter_id = \"0102030405060708\"\nunknown = 1\n",
            "version = 2\nrouter_id = \"invalid\"\n",
        ] {
            fs::write(&path, value).unwrap();
            assert!(load_or_create(None, &path, None).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), value);
        }
    }

    #[test]
    fn failed_write_does_not_leave_a_temporary_file() {
        let directory = TestDirectory::new();
        let path = directory.state_path();
        // Renaming a file over a directory fails even in privileged test runs.
        fs::create_dir(&path).unwrap();
        assert!(write_atomic(&path, "checkpoint").is_err());
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
        assert!(load_or_create(None, &path, None).is_err());
    }
}
