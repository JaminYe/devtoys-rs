//! Headless async hash & checksum coordination module.
//!
//! Encapsulates synchronous text hashing, background streaming file hashing,
//! cooperative cancellation, generation fencing, panic/disconnect recovery,
//! and expected-checksum matching behind a small pure-data interface with no
//! GUI framework dependency.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use super::helper::{
    checksum_matches_input, stream_hash_source, ByteSource, HashAlgorithm, HashError, HashProgress,
    ReadSource,
};

/// Private internal seam isolating filesystem inspection, streaming byte sources,
/// and background worker execution from the session state machine.
trait HashBackend: Send + Sync {
    fn is_file(&self, input: &str) -> bool;
    fn open_file(&self, path: &Path) -> Result<Box<dyn ByteSource + Send>, HashError>;
    fn spawn(&self, task: Box<dyn FnOnce() + Send>) -> std::io::Result<()>;
}

struct SystemHashBackend;

impl HashBackend for SystemHashBackend {
    fn is_file(&self, input: &str) -> bool {
        Path::new(input).is_file()
    }

    fn open_file(&self, path: &Path) -> Result<Box<dyn ByteSource + Send>, HashError> {
        let file = fs::File::open(path).map_err(|_| HashError::FileRead)?;
        let total = file.metadata().ok().map(|meta| meta.len());
        Ok(Box::new(ReadSource::new(file, total)))
    }

    fn spawn(&self, task: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("devtoys-hash".into())
            .spawn(task)
            .map(|_| ())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HashSnapshot<'a> {
    pub input: &'a str,
    pub hmac_key: &'a str,
    pub expected: &'a str,
    pub digest: &'a str,
    pub busy: bool,
    pub cancelling: bool,
    pub progress: Option<HashProgress>,
    pub error: Option<&'a str>,
    pub match_state: Option<bool>,
}

impl<'a> HashSnapshot<'a> {
    pub fn copyable_digest(&self) -> Option<&'a str> {
        (!self.busy && self.error.is_none() && !self.digest.is_empty()).then_some(self.digest)
    }
}

enum WorkerEvent {
    Progress {
        generation: u64,
        progress: HashProgress,
    },
    Finished {
        generation: u64,
        outcome: Result<String, HashError>,
    },
    Aborted {
        generation: u64,
    },
}

/// Ensures every spawned (or dropped) worker closure delivers a terminal event
/// even if it panics or is dropped before executing.
struct WorkerGuard {
    generation: u64,
    tx: Sender<WorkerEvent>,
    finished: bool,
}

impl WorkerGuard {
    fn new(generation: u64, tx: Sender<WorkerEvent>) -> Self {
        Self {
            generation,
            tx,
            finished: false,
        }
    }

    fn send_progress(&self, progress: HashProgress) {
        let _ = self.tx.send(WorkerEvent::Progress {
            generation: self.generation,
            progress,
        });
    }

    fn finish(mut self, outcome: Result<String, HashError>) {
        self.finished = true;
        let _ = self.tx.send(WorkerEvent::Finished {
            generation: self.generation,
            outcome,
        });
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.tx.send(WorkerEvent::Aborted {
                generation: self.generation,
            });
        }
    }
}

struct ActiveTask {
    generation: u64,
    cancel_flag: Arc<AtomicBool>,
    cancelling: bool,
    progress: HashProgress,
}

pub struct HashChecksumSession {
    backend: Arc<dyn HashBackend>,
    tx: Sender<WorkerEvent>,
    rx: Receiver<WorkerEvent>,
    generation: u64,
    input: String,
    explicit_file: bool,
    hmac_key: String,
    expected: String,
    algorithm: HashAlgorithm,
    uppercase: bool,
    digest: String,
    error: Option<String>,
    match_state: Option<bool>,
    active: Option<ActiveTask>,
}

impl Default for HashChecksumSession {
    fn default() -> Self {
        Self::new()
    }
}

impl HashChecksumSession {
    pub fn new() -> Self {
        Self::with_backend(Arc::new(SystemHashBackend))
    }

    fn with_backend(backend: Arc<dyn HashBackend>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            backend,
            tx,
            rx,
            generation: 0,
            input: String::new(),
            explicit_file: false,
            hmac_key: String::new(),
            expected: String::new(),
            algorithm: HashAlgorithm::Md5,
            uppercase: false,
            digest: String::new(),
            error: None,
            match_state: None,
            active: None,
        }
    }

    pub fn snapshot(&self) -> HashSnapshot<'_> {
        HashSnapshot {
            input: &self.input,
            hmac_key: &self.hmac_key,
            expected: &self.expected,
            digest: &self.digest,
            busy: self.active.is_some(),
            cancelling: self.active.as_ref().is_some_and(|task| task.cancelling),
            progress: self.active.as_ref().map(|task| task.progress),
            error: self.error.as_deref(),
            match_state: self.match_state,
        }
    }

    pub fn set_input(&mut self, input: impl Into<String>) {
        self.input = input.into();
        self.explicit_file = false;
        self.start_compute();
    }

    pub fn select_file(&mut self, path: impl AsRef<Path>) {
        self.input = path.as_ref().to_string_lossy().into_owned();
        self.explicit_file = true;
        self.start_compute();
    }

    pub fn set_options(&mut self, algorithm: HashAlgorithm, uppercase: bool) {
        if self.algorithm == algorithm && self.uppercase == uppercase {
            return;
        }
        self.algorithm = algorithm;
        self.uppercase = uppercase;
        self.start_compute();
    }

    pub fn restore_options(&mut self, algorithm: HashAlgorithm, uppercase: bool) {
        self.algorithm = algorithm;
        self.uppercase = uppercase;
    }

    pub fn set_hmac_key(&mut self, key: impl Into<String>) {
        self.hmac_key = key.into();
        self.start_compute();
    }

    pub fn set_expected(&mut self, expected: impl Into<String>) {
        self.expected = expected.into();
        self.refresh_match();
    }

    pub fn cancel(&mut self) {
        if let Some(active) = self.active.as_mut() {
            active.cancel_flag.store(true, Ordering::SeqCst);
            active.cancelling = true;
        }
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(event) = self.rx.try_recv() {
            match event {
                WorkerEvent::Progress {
                    generation,
                    progress,
                } => {
                    if let Some(active) = self.active.as_mut() {
                        if active.generation == generation
                            && !active.cancelling
                            && active.progress != progress
                        {
                            active.progress = progress;
                            changed = true;
                        }
                    }
                }
                WorkerEvent::Finished {
                    generation,
                    outcome,
                } => {
                    let Some(active) = self.active.as_ref() else {
                        continue;
                    };
                    if active.generation != generation {
                        continue;
                    }
                    let was_cancelling = self.active.take().is_some_and(|task| task.cancelling);
                    changed = true;
                    if was_cancelling {
                        self.clear_result();
                    } else {
                        match outcome {
                            Ok(hex) => self.apply_digest(hex),
                            Err(HashError::Cancelled) => self.clear_result(),
                            Err(err) => self.apply_error(&err),
                        }
                    }
                }
                WorkerEvent::Aborted { generation } => {
                    let Some(active) = self.active.as_ref() else {
                        continue;
                    };
                    if active.generation != generation {
                        continue;
                    }
                    let was_cancelling = self.active.take().is_some_and(|task| task.cancelling);
                    changed = true;
                    if was_cancelling {
                        self.clear_result();
                    } else {
                        self.apply_error_message("后台哈希任务异常中断");
                    }
                }
            }
        }
        changed
    }

    fn hmac_key_opt(&self) -> Option<&str> {
        if self.hmac_key.is_empty() {
            None
        } else {
            Some(self.hmac_key.as_str())
        }
    }

    fn clear_result(&mut self) {
        self.digest.clear();
        self.match_state = None;
        self.error = None;
    }

    fn apply_digest(&mut self, hex: String) {
        self.error = None;
        self.digest = hex;
        self.refresh_match();
    }

    fn apply_error(&mut self, err: &HashError) {
        self.apply_error_message(&err.to_string());
    }

    fn apply_error_message(&mut self, msg: &str) {
        self.error = Some(msg.to_owned());
        self.digest.clear();
        self.match_state = None;
    }

    fn refresh_match(&mut self) {
        if self.active.is_some()
            || self.error.is_some()
            || self.digest.is_empty()
            || self.expected.trim().is_empty()
        {
            self.match_state = None;
            return;
        }
        self.match_state = Some(checksum_matches_input(&self.digest, &self.expected));
    }

    fn cancel_active_worker(&mut self) {
        if let Some(active) = self.active.take() {
            active.cancel_flag.store(true, Ordering::SeqCst);
        }
    }

    fn start_compute(&mut self) {
        self.cancel_active_worker();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;

        if !self.explicit_file && !self.backend.is_file(&self.input) {
            let bytes = self.input.as_bytes();
            let outcome = stream_hash_source(
                ReadSource::new(std::io::Cursor::new(bytes), Some(bytes.len() as u64)),
                self.algorithm,
                self.hmac_key_opt().map(str::as_bytes),
                self.uppercase,
                || false,
                |_| {},
            );
            match outcome {
                Ok(hex) => self.apply_digest(hex),
                Err(err) => self.apply_error(&err),
            }
            return;
        }

        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.active = Some(ActiveTask {
            generation,
            cancel_flag: Arc::clone(&cancel_flag),
            cancelling: false,
            progress: HashProgress::default(),
        });
        self.clear_result();

        let backend = Arc::clone(&self.backend);
        let guard = WorkerGuard::new(generation, self.tx.clone());
        let path = PathBuf::from(&self.input);
        let algorithm = self.algorithm;
        let hmac_key = self.hmac_key_opt().map(|s| s.as_bytes().to_vec());
        let uppercase = self.uppercase;

        let task = Box::new(move || {
            let outcome = if cancel_flag.load(Ordering::SeqCst) {
                Err(HashError::Cancelled)
            } else {
                backend.open_file(&path).and_then(|source| {
                    stream_hash_source(
                        source,
                        algorithm,
                        hmac_key.as_deref(),
                        uppercase,
                        || cancel_flag.load(Ordering::SeqCst),
                        |progress| guard.send_progress(progress),
                    )
                })
            };
            guard.finish(outcome);
        });

        if self.backend.spawn(task).is_err() {
            self.active = None;
            self.apply_error_message("无法启动后台哈希任务");
        }
    }
}

impl Drop for HashChecksumSession {
    fn drop(&mut self) {
        self.cancel_active_worker();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{mpsc, Mutex};
    use std::thread::JoinHandle;

    /// Independent RFC/NIST test vectors.
    const MD5_EMPTY: &str = "d41d8cd98f00b204e9800998ecf8427e";
    const MD5_ABC: &str = "900150983cd24fb0d6963f7d28e17f72";
    const SHA1_ABC: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";
    const SHA256_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const SHA384_ABC: &str = "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7";
    const SHA512_ABC: &str = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";
    const HMAC_SHA256_ABC_KEY: &str =
        "9c196e32dc0175f86f4b1cb89289d6619de6bee699e4c378e68309ed97a1a6ab";
    /// Independent .NET MD5 of 200_000 ASCII 'a' bytes.
    const MD5_200K_A: &str = "561b1994f6baacd6e5eaf4baaa12849f";

    type SourceFactory = Box<dyn FnOnce() -> Result<Box<dyn ByteSource + Send>, HashError> + Send>;
    type Spawner = Box<dyn Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()> + Send>;

    struct FakeHashBackend {
        virtual_files: Mutex<HashSet<PathBuf>>,
        sources: Mutex<HashMap<PathBuf, VecDeque<SourceFactory>>>,
        handles: Mutex<Vec<Option<JoinHandle<()>>>>,
        spawner: Mutex<Option<Spawner>>,
    }

    impl FakeHashBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                virtual_files: Mutex::new(HashSet::new()),
                sources: Mutex::new(HashMap::new()),
                handles: Mutex::new(Vec::new()),
                spawner: Mutex::new(None),
            })
        }

        fn register_source(
            &self,
            path: impl AsRef<Path>,
            source: impl ByteSource + Send + 'static,
        ) {
            let mut boxed = Some(Box::new(source) as Box<dyn ByteSource + Send>);
            self.register_factory(path, move || Ok(boxed.take().unwrap()));
        }

        fn register_factory(
            &self,
            path: impl AsRef<Path>,
            factory: impl FnOnce() -> Result<Box<dyn ByteSource + Send>, HashError> + Send + 'static,
        ) {
            let path = path.as_ref().to_path_buf();
            self.virtual_files.lock().unwrap().insert(path.clone());
            self.sources
                .lock()
                .unwrap()
                .entry(path)
                .or_default()
                .push_back(Box::new(factory));
        }

        fn set_spawner(
            &self,
            spawner: Option<
                impl Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()> + Send + 'static,
            >,
        ) {
            *self.spawner.lock().unwrap() = spawner.map(|f| Box::new(f) as Spawner);
        }

        fn join_task(&self, index: usize) -> std::thread::Result<()> {
            let handle = self.handles.lock().unwrap()[index]
                .take()
                .expect("task handle already joined");
            handle.join()
        }
    }

    impl HashBackend for FakeHashBackend {
        fn is_file(&self, input: &str) -> bool {
            self.virtual_files
                .lock()
                .unwrap()
                .contains(Path::new(input))
                || Path::new(input).is_file()
        }

        fn open_file(&self, path: &Path) -> Result<Box<dyn ByteSource + Send>, HashError> {
            let factory = self
                .sources
                .lock()
                .unwrap()
                .get_mut(path)
                .and_then(VecDeque::pop_front);
            match factory {
                Some(factory) => factory(),
                None => Err(HashError::FileRead),
            }
        }

        fn spawn(&self, task: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
            if let Some(spawner) = self.spawner.lock().unwrap().as_ref() {
                return spawner(task);
            }
            let handle = std::thread::spawn(task);
            self.handles.lock().unwrap().push(Some(handle));
            Ok(())
        }
    }

    struct GatedSource {
        chunks: VecDeque<Vec<u8>>,
        total_len: Option<u64>,
        entered_tx: mpsc::Sender<usize>,
        release_rx: mpsc::Receiver<()>,
        reads: Arc<AtomicUsize>,
        dropped: Arc<AtomicBool>,
    }

    struct GateController {
        entered_rx: mpsc::Receiver<usize>,
        release_tx: mpsc::Sender<()>,
        reads: Arc<AtomicUsize>,
        dropped: Arc<AtomicBool>,
    }

    impl GateController {
        fn wait_entered(&self) -> usize {
            self.entered_rx
                .recv()
                .expect("worker stopped before entering next read")
        }

        fn allow_next(&self) {
            let _ = self.release_tx.send(());
        }

        fn reads(&self) -> usize {
            self.reads.load(Ordering::SeqCst)
        }

        fn is_dropped(&self) -> bool {
            self.dropped.load(Ordering::SeqCst)
        }
    }

    impl GatedSource {
        fn new(chunks: Vec<Vec<u8>>) -> (Self, GateController) {
            let total = chunks.iter().map(|c| c.len() as u64).sum();
            Self::with_total(chunks, Some(total))
        }

        fn with_total(chunks: Vec<Vec<u8>>, total_len: Option<u64>) -> (Self, GateController) {
            let (entered_tx, entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let reads = Arc::new(AtomicUsize::new(0));
            let dropped = Arc::new(AtomicBool::new(false));
            let source = Self {
                chunks: chunks.into(),
                total_len,
                entered_tx,
                release_rx,
                reads: reads.clone(),
                dropped: dropped.clone(),
            };
            let controller = GateController {
                entered_rx,
                release_tx,
                reads,
                dropped,
            };
            (source, controller)
        }
    }

    impl ByteSource for GatedSource {
        fn total_len(&self) -> Option<u64> {
            self.total_len
        }

        fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, HashError> {
            let Some(chunk) = self.chunks.pop_front() else {
                return Ok(0);
            };
            let idx = self.reads.fetch_add(1, Ordering::SeqCst);
            let _ = self.entered_tx.send(idx);
            let _ = self.release_rx.recv();
            let n = chunk.len().min(buf.len());
            buf[..n].copy_from_slice(&chunk[..n]);
            Ok(n)
        }
    }

    impl Drop for GatedSource {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    struct FailingAfterFirst {
        sent: bool,
    }

    impl ByteSource for FailingAfterFirst {
        fn total_len(&self) -> Option<u64> {
            Some(8)
        }

        fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, HashError> {
            if self.sent {
                return Err(HashError::FileRead);
            }
            buf[..4].copy_from_slice(b"part");
            self.sent = true;
            Ok(4)
        }
    }

    /// Completes all reads normally (so hashing succeeds with `Ok(digest)`), then
    /// pauses in `Drop` before the worker sends `Finished`, deterministically
    /// reproducing a late `Ok` result racing past a newer task.
    struct DropGateSource {
        data: Vec<u8>,
        sent: bool,
        computed_tx: mpsc::Sender<()>,
        allow_send_rx: mpsc::Receiver<()>,
    }

    struct DropGateController {
        computed_rx: mpsc::Receiver<()>,
        allow_send_tx: mpsc::Sender<()>,
    }

    impl DropGateSource {
        fn new(data: Vec<u8>) -> (Self, DropGateController) {
            let (computed_tx, computed_rx) = mpsc::channel();
            let (allow_send_tx, allow_send_rx) = mpsc::channel();
            (
                Self {
                    data,
                    sent: false,
                    computed_tx,
                    allow_send_rx,
                },
                DropGateController {
                    computed_rx,
                    allow_send_tx,
                },
            )
        }
    }

    impl ByteSource for DropGateSource {
        fn total_len(&self) -> Option<u64> {
            Some(self.data.len() as u64)
        }

        fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, HashError> {
            if self.sent {
                return Ok(0);
            }
            let n = self.data.len().min(buf.len());
            buf[..n].copy_from_slice(&self.data[..n]);
            self.sent = true;
            Ok(n)
        }
    }

    impl Drop for DropGateSource {
        fn drop(&mut self) {
            let _ = self.computed_tx.send(());
            let _ = self.allow_send_rx.recv();
        }
    }

    struct SliceSource {
        data: Vec<u8>,
        pos: usize,
    }

    impl SliceSource {
        fn new(data: &[u8]) -> Self {
            Self {
                data: data.to_vec(),
                pos: 0,
            }
        }
    }

    impl ByteSource for SliceSource {
        fn total_len(&self) -> Option<u64> {
            Some(self.data.len() as u64)
        }

        fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, HashError> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let n = (self.data.len() - self.pos).min(buf.len());
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    struct PanickingAfterFirst {
        sent: bool,
    }

    impl ByteSource for PanickingAfterFirst {
        fn total_len(&self) -> Option<u64> {
            Some(8)
        }

        fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, HashError> {
            if self.sent {
                panic!("simulated worker panic");
            }
            buf[..2].copy_from_slice(b"hi");
            self.sent = true;
            Ok(2)
        }
    }

    #[test]
    fn sync_text_supports_all_algorithms_uppercase_and_hmac() {
        let mut session = HashChecksumSession::new();
        assert_eq!(session.snapshot().digest, "");
        assert!(!session.snapshot().busy);
        assert_eq!(session.snapshot().copyable_digest(), None);

        session.set_input("abc");
        let snap = session.snapshot();
        assert!(!snap.busy);
        assert_eq!(snap.digest, MD5_ABC);
        assert_eq!(snap.copyable_digest(), Some(MD5_ABC));
        assert_eq!(snap.error, None);

        session.set_options(HashAlgorithm::Sha1, false);
        assert_eq!(session.snapshot().digest, SHA1_ABC);

        session.set_options(HashAlgorithm::Sha256, true);
        assert_eq!(session.snapshot().digest, SHA256_ABC.to_ascii_uppercase());

        session.set_hmac_key("key");
        assert_eq!(
            session.snapshot().digest,
            HMAC_SHA256_ABC_KEY.to_ascii_uppercase()
        );

        session.set_hmac_key("");
        session.set_options(HashAlgorithm::Sha384, false);
        assert_eq!(session.snapshot().digest, SHA384_ABC);

        session.set_options(HashAlgorithm::Sha512, false);
        assert_eq!(session.snapshot().digest, SHA512_ABC);

        session.set_options(HashAlgorithm::Md5, false);
        session.set_input("");
        assert_eq!(session.snapshot().digest, MD5_EMPTY);
    }

    #[test]
    fn expected_checksum_updates_match_state_immediately_including_case_and_file() {
        let mut session = HashChecksumSession::new();
        session.set_input("abc");
        assert_eq!(session.snapshot().match_state, None);

        // Case-insensitive + whitespace trimmed
        session.set_expected(format!("  {}  ", MD5_ABC.to_ascii_uppercase()));
        assert_eq!(session.snapshot().match_state, Some(true));

        session.set_expected("deadbeef");
        assert_eq!(session.snapshot().match_state, Some(false));

        // Clearing expected clears match_state
        session.set_expected("   ");
        assert_eq!(session.snapshot().match_state, None);

        // Expected checksum stored inside a file
        let temp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            temp.path(),
            format!("\t{}\r\n", MD5_ABC.to_ascii_uppercase()),
        )
        .unwrap();
        session.set_expected(temp.path().to_string_lossy().into_owned());
        assert_eq!(session.snapshot().match_state, Some(true));

        // Switching algorithm updates digest and re-evaluates match_state
        session.set_options(HashAlgorithm::Sha256, false);
        assert_eq!(session.snapshot().digest, SHA256_ABC);
        assert_eq!(session.snapshot().match_state, Some(false));
    }

    #[test]
    fn restore_options_updates_config_without_recomputing_immediately() {
        let mut session = HashChecksumSession::new();
        session.restore_options(HashAlgorithm::Sha256, true);
        assert_eq!(session.snapshot().digest, "");

        session.set_input("abc");
        assert_eq!(session.snapshot().digest, SHA256_ABC.to_ascii_uppercase());
    }

    #[test]
    fn streaming_file_reports_monotonic_progress_and_final_digest() {
        let backend = FakeHashBackend::new();
        let (source, gate) = GatedSource::new(vec![
            vec![b'a'; 60_000],
            vec![b'a'; 60_000],
            vec![b'a'; 60_000],
            vec![b'a'; 20_000],
        ]);
        backend.register_source("large.bin", source);

        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.select_file("large.bin");

        let snap0 = session.snapshot();
        assert!(snap0.busy);
        assert_eq!(snap0.input, "large.bin");
        assert_eq!(snap0.digest, "");
        assert_eq!(snap0.copyable_digest(), None);
        assert_eq!(snap0.progress, Some(HashProgress::default()));

        // Chunk 0 -> worker enters chunk 1 only after sending chunk 0 progress
        assert_eq!(gate.wait_entered(), 0);
        gate.allow_next();
        assert_eq!(gate.wait_entered(), 1);
        assert!(session.poll());
        assert_eq!(
            session.snapshot().progress,
            Some(HashProgress {
                bytes_read: 60_000,
                total_bytes: Some(200_000),
            })
        );

        // Chunk 1 -> worker enters chunk 2
        gate.allow_next();
        assert_eq!(gate.wait_entered(), 2);
        assert!(session.poll());
        assert_eq!(
            session.snapshot().progress,
            Some(HashProgress {
                bytes_read: 120_000,
                total_bytes: Some(200_000),
            })
        );

        // Update expected checksum mid-flight: must NOT cancel or mark matched yet
        session.set_expected(MD5_200K_A.to_ascii_uppercase());
        assert!(session.snapshot().busy);
        assert_eq!(session.snapshot().match_state, None);

        // Finish remaining chunks
        gate.allow_next();
        assert_eq!(gate.wait_entered(), 3);
        gate.allow_next();
        backend.join_task(0).unwrap();

        assert!(session.poll());
        let done = session.snapshot();
        assert!(!done.busy);
        assert_eq!(done.progress, None);
        assert_eq!(done.error, None);
        assert_eq!(done.digest, MD5_200K_A);
        assert_eq!(done.copyable_digest(), Some(MD5_200K_A));
        assert_eq!(done.match_state, Some(true));
        assert_eq!(gate.reads(), 4);
        assert!(gate.is_dropped());
    }

    #[test]
    fn mid_stream_file_read_error_exits_busy_and_recovers() {
        let backend = FakeHashBackend::new();
        backend.register_source("broken.bin", FailingAfterFirst { sent: false });

        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.set_expected(MD5_ABC);
        session.select_file("broken.bin");
        assert!(session.snapshot().busy);

        backend.join_task(0).unwrap();
        assert!(session.poll());
        let failed = session.snapshot();
        assert!(!failed.busy);
        assert_eq!(failed.progress, None);
        assert_eq!(failed.digest, "");
        assert_eq!(failed.match_state, None);
        assert_eq!(failed.error, Some("无法读取文件"));
        assert_eq!(failed.copyable_digest(), None);

        // Subsequent computation recovers cleanly
        session.set_input("abc");
        let ok = session.snapshot();
        assert!(!ok.busy);
        assert_eq!(ok.error, None);
        assert_eq!(ok.digest, MD5_ABC);
        assert_eq!(ok.match_state, Some(true));
    }

    #[test]
    fn real_temp_file_streams_via_default_system_backend() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(temp.path(), vec![b'a'; 200_000]).unwrap();

        let mut session = HashChecksumSession::new();
        session.set_input(temp.path().to_string_lossy().into_owned());
        assert!(session.snapshot().busy);

        // Production backend runs on an OS thread; wait deterministically via yield loop
        // with bounded iterations (200KB takes <2ms).
        while session.snapshot().busy {
            session.poll();
            std::thread::yield_now();
        }
        assert_eq!(session.snapshot().digest, MD5_200K_A);
        assert_eq!(session.snapshot().error, None);
    }

    #[test]
    fn cancel_mid_stream_stops_reads_releases_source_and_clears_busy() {
        let backend = FakeHashBackend::new();
        let (source, gate) = GatedSource::new(vec![b"ab".to_vec(), b"cd".to_vec(), b"ef".to_vec()]);
        backend.register_source("cancel.bin", source);

        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.select_file("cancel.bin");

        assert_eq!(gate.wait_entered(), 0);
        gate.allow_next();
        assert_eq!(gate.wait_entered(), 1);
        assert!(session.poll());
        assert_eq!(
            session.snapshot().progress,
            Some(HashProgress {
                bytes_read: 2,
                total_bytes: Some(6),
            })
        );

        session.cancel();
        assert!(session.snapshot().busy);
        assert!(session.snapshot().cancelling);

        // Unblock chunk 1 (and provide an extra permit so a buggy non-cancelling
        // worker fails the read-count assertion immediately instead of blocking).
        gate.allow_next();
        gate.allow_next();
        backend.join_task(0).unwrap();

        assert!(session.poll());
        let snap = session.snapshot();
        assert!(!snap.busy);
        assert!(!snap.cancelling);
        assert_eq!(snap.progress, None);
        assert_eq!(snap.digest, "");
        assert_eq!(snap.error, None);
        assert_eq!(snap.match_state, None);
        assert!(gate.is_dropped());
        assert_eq!(gate.reads(), 2);

        // Session stays healthy after cancel
        session.set_input("abc");
        assert_eq!(session.snapshot().digest, MD5_ABC);
    }

    #[test]
    fn cancel_after_worker_finished_still_discards_result() {
        let backend = FakeHashBackend::new();
        let (source, gate) = GatedSource::new(vec![b"abc".to_vec()]);
        backend.register_source("fast.bin", source);

        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.select_file("fast.bin");

        assert_eq!(gate.wait_entered(), 0);
        gate.allow_next();
        // Worker finishes and queues Ok(MD5_ABC) before caller polls.
        backend.join_task(0).unwrap();

        session.cancel();
        assert!(session.poll());
        let snap = session.snapshot();
        assert!(!snap.busy);
        assert!(!snap.cancelling);
        assert_eq!(snap.digest, "");
        assert_eq!(snap.error, None);
        assert_eq!(snap.match_state, None);
    }

    #[test]
    fn drop_session_cancels_inflight_task_and_releases_source() {
        let backend = FakeHashBackend::new();
        let (source, gate) = GatedSource::new(vec![b"ab".to_vec(), b"cd".to_vec(), b"ef".to_vec()]);
        backend.register_source("drop.bin", source);

        {
            let mut session = HashChecksumSession::with_backend(backend.clone());
            session.select_file("drop.bin");
            assert_eq!(gate.wait_entered(), 0);
            gate.allow_next();
            assert_eq!(gate.wait_entered(), 1);
        }

        // Unblock chunk 1 (plus an extra permit so non-cancelling code fails cleanly instead of blocking).
        gate.allow_next();
        gate.allow_next();
        backend.join_task(0).unwrap();
        assert!(gate.is_dropped());
        assert_eq!(gate.reads(), 2);
    }

    #[test]
    fn generation_preemption_discards_late_ok_result_from_old_file_task() {
        let backend = FakeHashBackend::new();
        let (stale_source, stale_gate) = DropGateSource::new(b"zzz".to_vec());
        backend.register_source("file_a.bin", stale_source);
        backend.register_source("file_b.bin", SliceSource::new(b"abc"));

        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.select_file("file_a.bin");
        // Wait until Task A has already hashed "zzz" to Ok(MD5("zzz")) and paused before send.
        stale_gate.computed_rx.recv().unwrap();

        // Start Task B and let it complete and render.
        session.select_file("file_b.bin");
        backend.join_task(1).unwrap();
        assert!(session.poll());
        assert!(!session.snapshot().busy);
        assert_eq!(session.snapshot().digest, MD5_ABC);

        // Now let Task A finish sending its stale Ok(MD5("zzz")).
        let _ = stale_gate.allow_send_tx.send(());
        backend.join_task(0).unwrap();

        assert!(!session.poll());
        assert!(!session.snapshot().busy);
        assert_eq!(session.snapshot().digest, MD5_ABC);
        assert_eq!(session.snapshot().error, None);
    }

    #[test]
    fn generation_preemption_discards_late_file_result_after_sync_text_input() {
        let backend = FakeHashBackend::new();
        let (stale_source, stale_gate) = DropGateSource::new(b"zzz".to_vec());
        backend.register_source("file_a.bin", stale_source);

        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.select_file("file_a.bin");
        stale_gate.computed_rx.recv().unwrap();

        // Switch to synchronous text input while Task A is still finishing.
        session.set_input("abc");
        assert!(!session.snapshot().busy);
        assert_eq!(session.snapshot().digest, MD5_ABC);

        let _ = stale_gate.allow_send_tx.send(());
        backend.join_task(0).unwrap();

        assert!(!session.poll());
        assert_eq!(session.snapshot().digest, MD5_ABC);
        assert_eq!(session.snapshot().error, None);
    }

    #[test]
    fn switching_algorithm_mid_flight_cancels_old_task_and_keeps_new_digest() {
        let backend = FakeHashBackend::new();
        let (old_source, old_gate) =
            GatedSource::new(vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec()]);
        let (new_source, new_gate) = GatedSource::new(vec![b"abc".to_vec()]);
        backend.register_source("file.bin", old_source);
        backend.register_source("file.bin", new_source);

        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.select_file("file.bin");
        assert_eq!(old_gate.wait_entered(), 0);
        old_gate.allow_next();
        assert_eq!(old_gate.wait_entered(), 1);
        assert!(session.poll());

        // Switch algorithm + uppercase mid-flight: cancels MD5 task and starts SHA256 task.
        session.set_options(HashAlgorithm::Sha256, true);
        assert!(session.snapshot().busy);

        // Unblock old MD5 worker while SHA256 is still gated: polling must discard old Cancelled
        // event and keep SHA256 busy.
        old_gate.allow_next();
        old_gate.allow_next();
        backend.join_task(0).unwrap();
        assert!(!session.poll());
        assert!(session.snapshot().busy);

        // Now complete SHA256 task.
        assert_eq!(new_gate.wait_entered(), 0);
        new_gate.allow_next();
        backend.join_task(1).unwrap();
        assert!(session.poll());
        let snap = session.snapshot();
        assert!(!snap.busy);
        assert_eq!(snap.error, None);
        assert_eq!(snap.digest, SHA256_ABC.to_ascii_uppercase());
        assert!(old_gate.is_dropped());
        assert_eq!(old_gate.reads(), 2);
    }

    #[test]
    fn worker_panic_exits_busy_with_error_and_allows_recovery() {
        let backend = FakeHashBackend::new();
        backend.register_source("crash.bin", PanickingAfterFirst { sent: false });
        backend.register_source("good.bin", SliceSource::new(b"abc"));

        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.set_expected(MD5_ABC);
        session.select_file("crash.bin");
        assert!(session.snapshot().busy);

        assert!(backend.join_task(0).is_err());
        assert!(session.poll());

        let failed = session.snapshot();
        assert!(!failed.busy);
        assert!(!failed.cancelling);
        assert_eq!(failed.progress, None);
        assert_eq!(failed.digest, "");
        assert_eq!(failed.match_state, None);
        assert!(failed.error.is_some_and(|msg| !msg.is_empty()));

        // Recover with synchronous text input
        session.set_input("abc");
        assert_eq!(session.snapshot().error, None);
        assert_eq!(session.snapshot().digest, MD5_ABC);
        assert_eq!(session.snapshot().match_state, Some(true));

        // Recover with another background file task
        session.select_file("good.bin");
        backend.join_task(1).unwrap();
        assert!(session.poll());
        assert!(!session.snapshot().busy);
        assert_eq!(session.snapshot().error, None);
        assert_eq!(session.snapshot().digest, MD5_ABC);
        assert_eq!(session.snapshot().match_state, Some(true));
    }

    #[test]
    fn worker_dropped_without_running_exits_busy_with_error_and_recovers() {
        let backend = FakeHashBackend::new();
        backend.register_source("dropped.bin", SliceSource::new(b"abc"));
        backend.register_source("good.bin", SliceSource::new(b"abc"));
        backend.set_spawner(Some(|task: Box<dyn FnOnce() + Send>| {
            drop(task);
            Ok(())
        }));

        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.select_file("dropped.bin");
        assert!(session.poll());

        let failed = session.snapshot();
        assert!(!failed.busy);
        assert_eq!(failed.progress, None);
        assert_eq!(failed.digest, "");
        assert!(failed.error.is_some_and(|msg| !msg.is_empty()));

        // Restore default spawner and confirm normal execution resumes
        backend.set_spawner(None::<fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>>);
        session.select_file("good.bin");
        backend.join_task(0).unwrap();
        assert!(session.poll());
        assert!(!session.snapshot().busy);
        assert_eq!(session.snapshot().error, None);
        assert_eq!(session.snapshot().digest, MD5_ABC);
    }

    #[test]
    fn spawn_failure_exits_busy_immediately_with_error_and_recovers() {
        let backend = FakeHashBackend::new();
        backend.register_source("spawn_fail.bin", SliceSource::new(b"abc"));
        backend.set_spawner(Some(|_task: Box<dyn FnOnce() + Send>| {
            Err(std::io::Error::other("thread creation failed"))
        }));

        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.select_file("spawn_fail.bin");

        let failed = session.snapshot();
        assert!(!failed.busy);
        assert_eq!(failed.progress, None);
        assert_eq!(failed.digest, "");
        assert!(failed.error.is_some_and(|msg| !msg.is_empty()));

        backend.set_spawner(None::<fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>>);
        session.set_input("abc");
        assert_eq!(session.snapshot().error, None);
        assert_eq!(session.snapshot().digest, MD5_ABC);
    }

    #[test]
    fn streaming_hmac_with_unknown_total_length_reports_bytes_and_digest() {
        let backend = FakeHashBackend::new();
        let (source, gate) = GatedSource::with_total(vec![b"ab".to_vec(), b"c".to_vec()], None);
        backend.register_source("stream.bin", source);

        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.restore_options(HashAlgorithm::Sha256, false);
        session.set_hmac_key("key");
        session.select_file("stream.bin");

        assert_eq!(gate.wait_entered(), 0);
        gate.allow_next();
        assert_eq!(gate.wait_entered(), 1);
        assert!(session.poll());
        let progress = session.snapshot().progress.expect("active progress");
        assert_eq!(progress.bytes_read, 2);
        assert_eq!(progress.total_bytes, None);
        assert_eq!(progress.fraction(), None);

        gate.allow_next();
        backend.join_task(0).unwrap();
        assert!(session.poll());
        assert!(!session.snapshot().busy);
        assert_eq!(session.snapshot().digest, HMAC_SHA256_ABC_KEY);
    }

    #[test]
    fn stale_worker_panic_after_preemption_does_not_corrupt_newer_task() {
        let backend = FakeHashBackend::new();
        struct GatedPanicSource {
            entered_tx: mpsc::Sender<()>,
            release_rx: mpsc::Receiver<()>,
        }
        impl ByteSource for GatedPanicSource {
            fn total_len(&self) -> Option<u64> {
                Some(4)
            }
            fn read_chunk(&mut self, _buf: &mut [u8]) -> Result<usize, HashError> {
                let _ = self.entered_tx.send(());
                let _ = self.release_rx.recv();
                panic!("late panic from stale task");
            }
        }

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        backend.register_source(
            "stale_panic.bin",
            GatedPanicSource {
                entered_tx,
                release_rx,
            },
        );
        backend.register_source("fresh.bin", SliceSource::new(b"abc"));

        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.select_file("stale_panic.bin");
        entered_rx.recv().unwrap();

        // Preempt with a fresh file task and let it complete.
        session.select_file("fresh.bin");
        backend.join_task(1).unwrap();
        assert!(session.poll());
        assert_eq!(session.snapshot().digest, MD5_ABC);
        assert_eq!(session.snapshot().error, None);

        // Now let the stale task panic; its Aborted event must be discarded.
        let _ = release_tx.send(());
        assert!(backend.join_task(0).is_err());
        assert!(!session.poll());
        assert_eq!(session.snapshot().digest, MD5_ABC);
        assert_eq!(session.snapshot().error, None);
    }

    #[test]
    fn explicit_missing_file_remains_file_error_across_option_changes() {
        let backend = FakeHashBackend::new();
        let mut session = HashChecksumSession::with_backend(backend.clone());
        session.select_file("does_not_exist.bin");
        backend.join_task(0).unwrap();
        assert!(session.poll());
        assert_eq!(session.snapshot().error, Some("无法读取文件"));
        assert_eq!(session.snapshot().digest, "");

        // Switching algorithm keeps file mode instead of hashing the path string as literal text.
        session.set_options(HashAlgorithm::Sha256, true);
        backend.join_task(1).unwrap();
        assert!(session.poll());
        assert_eq!(session.snapshot().error, Some("无法读取文件"));
        assert_eq!(session.snapshot().digest, "");
    }
}
