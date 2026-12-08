//! Resumable HTTP pack downloads for client sessions.

mod http;
mod storage;
#[cfg(test)]
mod tests;

use qf_content::sha256::{Sha256, format_hex};

use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, TryLockError, mpsc};
use std::thread;
use std::time::Duration;

const MAX_DOWNLOAD_SIZE: u64 = 256 * 1024 * 1024;
const NETWORK_TIMEOUT: Duration = Duration::from_secs(5);
const HEADER_LIMIT: usize = 64 * 1024;
use http::{
    ParsedUrl, connect, ensure_no_extra_bytes, header_values, parse_content_length,
    parse_content_range, parse_url, read_headers, report_progress, send_request, stream_body,
};
use storage::{
    TargetCandidate, choose_target, hash_file, hash_part_prefix, publish_no_clobber, remove_part,
    validate_directory, validate_pak_name,
};

/// A single pack download request.

#[derive(Clone, Debug)]

pub struct DownloadRequest {
    pub request_id: u64,

    pub base_url: String,

    pub pak: qf_protocol::PakDescriptor,

    pub client_id: qf_protocol::ClientId,

    pub token: qf_protocol::SessionToken,

    pub directory: PathBuf,
}

/// Progress in bytes for an active download.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]

pub struct DownloadProgress {
    pub bytes_done: u64,

    pub bytes_total: u64,
}

/// Nonblocking state returned by a pack download worker.

#[derive(Clone, Debug, Eq, PartialEq)]

pub(crate) enum DownloadPoll {
    Pending(DownloadProgress),

    Complete(PathBuf),

    Failed(DownloadError),
}

/// Owned failure produced while validating or downloading a pack.

#[derive(Clone, Debug, Eq, PartialEq)]

pub enum DownloadError {
    InvalidRequest(String),

    InvalidUrl(String),

    InvalidDirectory(String),

    InvalidPakName(String),

    HttpStatus(u16),

    HttpHeader(String),

    SizeMismatch {
        expected: u64,

        actual: u64,
    },

    RangeMismatch(String),

    HashMismatch {
        expected: [u8; 32],

        actual: [u8; 32],
    },

    ContentLengthMismatch(String),

    EarlyEof,

    ExtraBytes,

    TooLarge,

    FileCollision(String),

    Cancelled,

    Canceled,

    Timeout,

    Io(String),

    TerminalResultConsumed,

    AlreadyConsumed,
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(v) => write!(f, "invalid download request: {v}"),

            Self::InvalidUrl(v) => write!(f, "invalid download URL: {v}"),

            Self::InvalidDirectory(v) => write!(f, "invalid download directory: {v}"),

            Self::InvalidPakName(v) => write!(f, "invalid pack name: {v}"),

            Self::HttpStatus(v) => write!(f, "HTTP status {v}"),

            Self::HttpHeader(v) => write!(f, "invalid HTTP header: {v}"),

            Self::SizeMismatch { expected, actual } => {
                write!(
                    f,
                    "download size mismatch: expected {expected}, got {actual}"
                )
            }

            Self::RangeMismatch(v) => write!(f, "invalid HTTP range: {v}"),

            Self::HashMismatch { expected, actual } => write!(
                f,
                "download hash mismatch: expected {}, got {}",
                format_hex(expected),
                format_hex(actual)
            ),

            Self::ContentLengthMismatch(v) => write!(f, "invalid Content-Length: {v}"),

            Self::EarlyEof => f.write_str("download ended before the declared body length"),

            Self::ExtraBytes => {
                f.write_str("HTTP response contained bytes after the declared body")
            }

            Self::TooLarge => f.write_str("pack size exceeds 256 MiB"),

            Self::FileCollision(v) => write!(f, "pack file collision: {v}"),

            Self::Cancelled | Self::Canceled => f.write_str("download cancelled"),

            Self::Timeout => f.write_str("download timed out"),

            Self::Io(v) => write!(f, "download I/O failure: {v}"),

            Self::TerminalResultConsumed | Self::AlreadyConsumed => {
                f.write_str("terminal download result was already consumed")
            }
        }
    }
}

impl Error for DownloadError {}
struct LifecycleState {
    terminal: Option<DownloadPoll>,

    consumed: bool,

    socket: Option<TcpStream>,
}

#[cfg(test)]
#[derive(Clone, Copy, Eq, PartialEq)]
enum CommitBarrierPhase {
    DuringDiscovery,
    BeforeGuard,
    WhileGuard,
}

#[cfg(test)]
struct CommitBarrier {
    phase: CommitBarrierPhase,
    reached: Mutex<bool>,
    reached_cv: std::sync::Condvar,
    release: Mutex<bool>,
    release_cv: std::sync::Condvar,
}

#[cfg(test)]
impl CommitBarrier {
    fn new(phase: CommitBarrierPhase) -> Self {
        Self {
            phase,
            reached: Mutex::new(false),
            reached_cv: std::sync::Condvar::new(),
            release: Mutex::new(false),
            release_cv: std::sync::Condvar::new(),
        }
    }

    fn pause(&self) {
        *self.reached.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.reached_cv.notify_all();

        let mut release = self.release.lock().unwrap_or_else(|p| p.into_inner());
        while !*release {
            release = self
                .release_cv
                .wait(release)
                .unwrap_or_else(|p| p.into_inner());
        }
    }

    fn wait_reached(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut reached = self.reached.lock().unwrap_or_else(|p| p.into_inner());
        while !*reached {
            let remaining = deadline
                .checked_duration_since(std::time::Instant::now())
                .unwrap_or_default();
            assert!(!remaining.is_zero(), "commit barrier was not reached");
            let (next, _) = self
                .reached_cv
                .wait_timeout(reached, remaining)
                .unwrap_or_else(|p| p.into_inner());
            reached = next;
        }
    }

    fn release(&self) {
        *self.release.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.release_cv.notify_all();
    }
}

struct CancelState {
    cancelled: AtomicBool,

    progress_done: AtomicU64,

    progress_total: AtomicU64,

    state: Mutex<LifecycleState>,

    #[cfg(test)]
    commit_barrier: Mutex<Option<Arc<CommitBarrier>>>,
}

impl CancelState {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);

        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::WouldBlock) => return,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        };

        if state.terminal.is_none() {
            state.terminal = Some(DownloadPoll::Failed(DownloadError::Canceled));
        }

        if let Some(stream) = state.socket.as_ref() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn set_socket(&self, stream: TcpStream) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());

        if self.is_cancelled() {
            let _ = stream.shutdown(Shutdown::Both);
        } else {
            state.socket = Some(stream);
        }
    }

    fn finish_error(&self, error: DownloadError) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());

        if state.terminal.is_none() {
            let poll = if self.is_cancelled()
                || matches!(error, DownloadError::Cancelled | DownloadError::Canceled)
            {
                DownloadPoll::Failed(DownloadError::Canceled)
            } else {
                DownloadPoll::Failed(error)
            };
            state.terminal = Some(poll);
        }
    }

    fn complete_if_active(&self, path: PathBuf) -> Result<PathBuf, DownloadError> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());

        if self.is_cancelled() || state.terminal.is_some() {
            Err(DownloadError::Canceled)
        } else {
            state.terminal = Some(DownloadPoll::Complete(path.clone()));
            Ok(path)
        }
    }

    fn record_progress(&self, progress: DownloadProgress) {
        self.progress_done
            .store(progress.bytes_done, Ordering::Relaxed);
        self.progress_total
            .store(progress.bytes_total, Ordering::Relaxed);
    }

    fn atomic_progress(&self) -> DownloadProgress {
        DownloadProgress {
            bytes_done: self.progress_done.load(Ordering::Relaxed),
            bytes_total: self.progress_total.load(Ordering::Relaxed),
        }
    }

    #[cfg(test)]
    fn pause_commit(&self, phase: CommitBarrierPhase) {
        let barrier = self
            .commit_barrier
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(barrier) = barrier
            && barrier.phase == phase
        {
            barrier.pause();
        }
    }
}
/// Nonblocking background pack download worker.
pub(crate) struct PackDownloadWorker {
    cancel_state: Arc<CancelState>,

    progress: mpsc::Receiver<DownloadProgress>,

    cancel_fallback_consumed: bool,
}

impl PackDownloadWorker {
    pub(crate) fn start(request: DownloadRequest) -> Result<Self, DownloadError> {
        validate_pak_name(&request.pak.pak_name)?;

        if request.pak.size_bytes > MAX_DOWNLOAD_SIZE {
            return Err(DownloadError::TooLarge);
        }

        let url = parse_url(&request.base_url)?;

        let directory = validate_directory(&request.directory)?;

        let (progress_tx, progress_rx) = mpsc::channel();

        let cancel_state = Arc::new(CancelState {
            cancelled: AtomicBool::new(false),
            progress_done: AtomicU64::new(0),
            progress_total: AtomicU64::new(0),
            state: Mutex::new(LifecycleState {
                terminal: None,
                consumed: false,
                socket: None,
            }),

            #[cfg(test)]
            commit_barrier: Mutex::new(None),
        });

        let thread_cancel = Arc::clone(&cancel_state);

        thread::spawn(move || {
            let result = download_request(request, directory, url, &progress_tx, &thread_cancel);

            if let Err(error) = result {
                thread_cancel.finish_error(error);
            }
        });

        Ok(Self {
            cancel_state,
            progress: progress_rx,
            cancel_fallback_consumed: false,
        })
    }

    pub(crate) fn poll(&mut self) -> DownloadPoll {
        if self.cancel_fallback_consumed {
            return DownloadPoll::Failed(DownloadError::TerminalResultConsumed);
        }

        match self.cancel_state.state.try_lock() {
            Ok(mut state) => {
                if let Some(poll) = state.terminal.clone() {
                    if state.consumed {
                        return DownloadPoll::Failed(DownloadError::TerminalResultConsumed);
                    }

                    state.consumed = true;
                    return poll;
                }
                if self.cancel_state.is_cancelled() {
                    self.cancel_fallback_consumed = true;
                    return DownloadPoll::Failed(DownloadError::Canceled);
                }
            }
            Err(TryLockError::WouldBlock) => {
                if self.cancel_state.is_cancelled() {
                    self.cancel_fallback_consumed = true;
                    return DownloadPoll::Failed(DownloadError::Canceled);
                }
            }
            Err(TryLockError::Poisoned(poisoned)) => {
                let mut state = poisoned.into_inner();
                if let Some(poll) = state.terminal.clone() {
                    if state.consumed {
                        return DownloadPoll::Failed(DownloadError::TerminalResultConsumed);
                    }
                    state.consumed = true;
                    return poll;
                }
                if self.cancel_state.is_cancelled() {
                    self.cancel_fallback_consumed = true;
                    return DownloadPoll::Failed(DownloadError::Canceled);
                }
            }
        }

        let mut latest = None;
        while let Ok(progress) = self.progress.try_recv() {
            self.cancel_state.record_progress(progress);
            latest = Some(progress);
        }

        DownloadPoll::Pending(latest.unwrap_or_else(|| self.cancel_state.atomic_progress()))
    }
    pub(crate) fn cancel(&mut self) {
        self.cancel_state.cancel();
    }
}
impl Drop for PackDownloadWorker {
    fn drop(&mut self) {
        self.cancel();
    }
}
fn download_request(
    request: DownloadRequest,

    directory: PathBuf,

    url: ParsedUrl,

    progress_tx: &mpsc::Sender<DownloadProgress>,

    cancel: &CancelState,
) -> Result<PathBuf, DownloadError> {
    let target = match choose_target(&directory, &request.pak, cancel)? {
        TargetCandidate::Existing(path) => {
            report_progress(
                cancel,
                progress_tx,
                DownloadProgress {
                    bytes_done: request.pak.size_bytes,
                    bytes_total: request.pak.size_bytes,
                },
            );

            return cancel.complete_if_active(path);
        }
        TargetCandidate::Vacant(path) => path,
    };
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&request.pak.pak_name);

    let part = directory.join(format!("{file_name}.part"));

    let (mut prefix, mut prefix_hasher) = hash_part_prefix(&part, request.pak.size_bytes, cancel)?;

    if prefix == request.pak.size_bytes {
        if let Ok((size, digest)) = hash_file(&part, cancel)
            && size == request.pak.size_bytes
            && digest == request.pak.sha256
        {
            return publish_no_clobber(cancel, &directory, &request.pak, &part)?
                .ok_or(DownloadError::Canceled);
        }

        remove_part(&part)?;

        prefix = 0;

        prefix_hasher = Sha256::new();
    }

    report_progress(
        cancel,
        progress_tx,
        DownloadProgress {
            bytes_done: prefix,
            bytes_total: request.pak.size_bytes,
        },
    );

    let mut stream = connect(&url, cancel)?;

    send_request(
        &mut stream,
        &url,
        &request.pak,
        request.client_id,
        request.token,
        prefix,
        cancel,
    )?;

    let (status, headers) = read_headers(&mut stream, cancel)?;

    if status != 200 && status != 206 {
        return Err(DownloadError::HttpStatus(status));
    }

    if !header_values(&headers, "transfer-encoding").is_empty() {
        let _ = remove_part(&part);

        return Err(DownloadError::HttpHeader(
            "transfer encoding is not allowed".into(),
        ));
    }

    let content_length = match parse_content_length(&headers) {
        Ok(v) => v,

        Err(e) => {
            let _ = remove_part(&part);

            return Err(e);
        }
    };

    let initial_done = if status == 206 {
        if prefix == 0 {
            remove_part(&part)?;

            return Err(DownloadError::RangeMismatch(
                "206 returned without a valid resumed range".into(),
            ));
        }

        parse_content_range(&headers, prefix, request.pak.size_bytes)?;

        let end = request.pak.size_bytes.saturating_sub(1);

        let body_len = end
            .checked_sub(prefix)
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| DownloadError::RangeMismatch("invalid range length".into()))?;

        if content_length != body_len {
            remove_part(&part)?;

            return Err(DownloadError::SizeMismatch {
                expected: body_len,

                actual: content_length,
            });
        }

        prefix
    } else {
        if content_length != request.pak.size_bytes {
            remove_part(&part)?;

            return Err(DownloadError::SizeMismatch {
                expected: request.pak.size_bytes,

                actual: content_length,
            });
        }

        0
    };

    let mut part_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(status == 200)
        .append(status == 206)
        .open(&part)
        .map_err(|e| DownloadError::Io(format!("cannot open {}: {e}", part.display())))?;

    let hasher = if status == 206 {
        prefix_hasher
    } else {
        Sha256::new()
    };

    let hasher = stream_body(
        &mut stream,
        &mut part_file,
        cancel,
        progress_tx,
        hasher,
        initial_done,
        request.pak.size_bytes,
    )?;

    drop(part_file);

    if let Err(e) = ensure_no_extra_bytes(&mut stream, cancel) {
        let _ = remove_part(&part);

        return Err(e);
    }

    let (actual_size, actual_digest) = hash_file(&part, cancel)?;

    if actual_size != request.pak.size_bytes {
        remove_part(&part)?;

        return Err(DownloadError::SizeMismatch {
            expected: request.pak.size_bytes,

            actual: actual_size,
        });
    }

    let streamed_digest = hasher.finalize();

    if streamed_digest != actual_digest {
        remove_part(&part)?;

        return Err(DownloadError::HashMismatch {
            expected: request.pak.sha256,

            actual: actual_digest,
        });
    }

    if actual_digest != request.pak.sha256 {
        remove_part(&part)?;

        return Err(DownloadError::HashMismatch {
            expected: request.pak.sha256,

            actual: actual_digest,
        });
    }

    publish_no_clobber(cancel, &directory, &request.pak, &part)?.ok_or(DownloadError::Canceled)
}
