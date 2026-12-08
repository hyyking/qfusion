//! READY parsing, child-output readers, and startup handoff.

use super::lifecycle::LocalServerProcess;
use super::process::{ChildCleanupGuard, OwnedProcessChild, reap_owned_process};
use super::types::{LocalServerError, ServerReadyInfo};
use std::io::Read;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_STDOUT_LINE_BYTES: usize = 64 * 1024;
pub(super) const STDERR_TAIL_BYTES: usize = 16 * 1024;

/// Parses one complete local-server readiness line.
///
/// The first token must be `READY` and the second token must be a valid
/// `SocketAddr`. Optional `spawn_count=<u32>` and `map=<name>` tokens are
/// recognized; unknown tokens are ignored.
pub fn parse_ready_line(line: &str) -> Option<ServerReadyInfo> {
    let raw_line = line.trim_end_matches(['\r', '\n']).to_owned();
    let mut tokens = raw_line.split_whitespace();
    if tokens.next()? != "READY" {
        return None;
    }

    let bind_addr = tokens.next()?.parse::<SocketAddr>().ok()?;
    let mut spawn_count = None;
    let mut map_name = None;

    for token in tokens {
        if token == "spawn_count" || token.starts_with("spawn_count=") {
            let value = token.strip_prefix("spawn_count=")?;
            if value.is_empty() {
                return None;
            }
            spawn_count = Some(value.parse::<u32>().ok()?);
        } else if token == "map" || token.starts_with("map=") {
            let value = token.strip_prefix("map=")?;
            if value.is_empty() {
                return None;
            }
            map_name = Some(value.to_owned());
        }
    }

    Some(ServerReadyInfo {
        bind_addr,
        spawn_count,
        map_name,
        raw_line,
    })
}
fn append_bounded_tail(tail: &mut Vec<u8>, chunk: &[u8]) {
    if chunk.len() >= STDERR_TAIL_BYTES {
        tail.clear();
        tail.extend_from_slice(&chunk[chunk.len() - STDERR_TAIL_BYTES..]);
        return;
    }
    let overflow = tail
        .len()
        .saturating_add(chunk.len())
        .saturating_sub(STDERR_TAIL_BYTES);
    if overflow > 0 {
        tail.drain(..overflow.min(tail.len()));
    }
    tail.extend_from_slice(chunk);
}

#[derive(Default)]
pub(super) struct ReaderState {
    pub(super) ready: Option<ServerReadyInfo>,
    pub(super) ready_published_at: Option<Instant>,
    pub(super) stdout_done: bool,
    pub(super) stdout_error: Option<String>,
    pub(super) stderr_done: bool,
    pub(super) stderr_error: Option<String>,
    pub(super) stderr_tail: Vec<u8>,
}

pub(super) type StartupClock = Arc<dyn Fn() -> Instant + Send + Sync>;

pub(super) fn system_startup_clock() -> StartupClock {
    Arc::new(Instant::now)
}

pub(super) struct ReaderShared {
    pub(super) state: Mutex<ReaderState>,
    pub(super) changed: Condvar,
    pub(super) clock: StartupClock,
}

impl ReaderShared {
    #[cfg(test)]
    pub(super) fn new() -> Self {
        Self::new_with_clock(system_startup_clock())
    }

    pub(super) fn new_with_clock(clock: StartupClock) -> Self {
        Self {
            state: Mutex::new(ReaderState::default()),
            changed: Condvar::new(),
            clock,
        }
    }

    pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, ReaderState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
pub(super) fn drain_stdout(mut reader: impl Read, shared: Arc<ReaderShared>) {
    let mut buffer = [0_u8; 8192];
    let mut line = Vec::<u8>::new();
    let mut too_long = false;

    loop {
        match reader.read(&mut buffer) {
            Ok(0) => {
                let mut state = shared.lock();
                state.stdout_done = true;
                shared.changed.notify_all();
                break;
            }
            Ok(count) => {
                for byte in &buffer[..count] {
                    if *byte == b'\n' {
                        if !too_long
                            && let Ok(text) = std::str::from_utf8(&line)
                            && let Some(info) = parse_ready_line(text)
                        {
                            let mut state = shared.lock();
                            if state.ready.is_none() {
                                state.ready = Some(info);
                                state.ready_published_at = Some((shared.clock)());
                                shared.changed.notify_all();
                            }
                        }
                        line.clear();
                        too_long = false;
                    } else if !too_long {
                        if line.len() < MAX_STDOUT_LINE_BYTES {
                            line.push(*byte);
                        } else {
                            line.clear();
                            too_long = true;
                        }
                    }
                }
            }
            Err(error) => {
                let mut state = shared.lock();
                state.stdout_done = true;
                state.stdout_error = Some(error.to_string());
                shared.changed.notify_all();
                break;
            }
        }
    }
}

pub(super) fn drain_stderr(mut reader: impl Read, shared: Arc<ReaderShared>) {
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => {
                let mut state = shared.lock();
                state.stderr_done = true;
                shared.changed.notify_all();
                break;
            }
            Ok(count) => {
                let mut state = shared.lock();
                append_bounded_tail(&mut state.stderr_tail, &buffer[..count]);
            }
            Err(error) => {
                let mut state = shared.lock();
                state.stderr_done = true;
                state.stderr_error = Some(error.to_string());
                shared.changed.notify_all();
                break;
            }
        }
    }
}

pub(super) fn tail_text(shared: &Arc<ReaderShared>) -> String {
    let state = shared.lock();
    let mut text = String::from_utf8_lossy(&state.stderr_tail)
        .trim()
        .to_owned();
    if let Some(error) = &state.stderr_error {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str("stderr reader error: ");
        text.push_str(error);
    }
    text
}

#[derive(Clone)]
pub(super) struct ReaderFailure {
    pub(super) stream: String,
    pub(super) detail: String,
}

pub(super) fn reader_failure_from_state(state: &ReaderState) -> Option<ReaderFailure> {
    let (stream, detail) = if let Some(error) = &state.stdout_error {
        ("stdout", error)
    } else if let Some(error) = &state.stderr_error {
        ("stderr", error)
    } else {
        return None;
    };
    Some(ReaderFailure {
        stream: stream.to_owned(),
        detail: detail.clone(),
    })
}

pub(super) fn reader_failure_error(
    shared: &Arc<ReaderShared>,
    failure: ReaderFailure,
) -> LocalServerError {
    let diagnostics = tail_text(shared);
    let published_detail = {
        let state = shared.lock();
        reader_failure_from_state(&state)
            .filter(|published| published.stream == failure.stream)
            .map(|published| published.detail)
    };
    let mut detail = format!("I/O error: {}", published_detail.unwrap_or(failure.detail));
    if !diagnostics.is_empty() {
        detail.push_str("; stderr diagnostics: ");
        detail.push_str(&diagnostics);
    }
    LocalServerError::ReaderThreadFailed {
        stream: failure.stream,
        detail,
    }
}

const STDERR_DONE_WAIT: Duration = Duration::from_millis(75);
const PIPE_READER_JOIN_TIMEOUT: Duration = Duration::from_millis(200);

fn reader_done(state: &ReaderState, stream: &str) -> bool {
    match stream {
        "stdout" => state.stdout_done,
        "stderr" => state.stderr_done,
        _ => false,
    }
}

fn wait_for_reader_done(shared: &Arc<ReaderShared>, stream: &str) -> bool {
    let deadline = Instant::now() + PIPE_READER_JOIN_TIMEOUT;
    let mut state = shared.lock();
    loop {
        if reader_done(&state, stream) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let (next, result) = match shared.changed.wait_timeout(state, remaining) {
            Ok(waited) => waited,
            Err(poisoned) => poisoned.into_inner(),
        };
        state = next;
        if result.timed_out() {
            return reader_done(&state, stream);
        }
    }
}

pub(super) fn join_reader_bounded(
    reader: JoinHandle<()>,
    shared: &Arc<ReaderShared>,
    stream: &str,
) -> Option<String> {
    if !wait_for_reader_done(shared, stream) {
        if reader.is_finished() {
            return reader
                .join()
                .err()
                .map(|_| format!("{stream} reader panicked during cleanup"));
        }
        drop(reader);
        return Some(format!(
            "{stream} reader did not stop within {PIPE_READER_JOIN_TIMEOUT:?}; detached"
        ));
    }
    reader
        .join()
        .err()
        .map(|_| format!("{stream} reader panicked during cleanup"))
}
pub(super) fn wait_for_stderr_done(shared: &Arc<ReaderShared>) {
    let deadline = Instant::now().checked_add(STDERR_DONE_WAIT);
    let mut state = shared.lock();
    loop {
        if state.stderr_done {
            return;
        }
        let remaining = match deadline {
            Some(deadline) => deadline.saturating_duration_since(Instant::now()),
            None => STDERR_DONE_WAIT,
        };
        if remaining.is_zero() {
            return;
        }
        let (next, result) = match shared.changed.wait_timeout(state, remaining) {
            Ok(waited) => waited,
            Err(poisoned) => poisoned.into_inner(),
        };
        state = next;
        if result.timed_out() {
            return;
        }
    }
}
#[derive(Default)]
pub(super) struct StartupHooks {
    pub(super) after_deadline_before_spawn: Option<Box<dyn FnOnce()>>,
    pub(super) after_child_spawn_before_readers: Option<Box<dyn FnOnce(u32)>>,
    pub(super) after_readers_started: Option<Box<dyn FnOnce()>>,
    pub(super) after_ready_observed: Option<Box<dyn FnOnce()>>,
}

pub(super) struct StartupWaitInputs {
    pub(super) cleanup: ChildCleanupGuard,
    pub(super) reader_shared: Arc<ReaderShared>,
    pub(super) stdout_reader: JoinHandle<()>,
    pub(super) stderr_reader: JoinHandle<()>,
    pub(super) deadline: Option<Instant>,
    pub(super) clock: StartupClock,
    pub(super) hooks: StartupHooks,
}

fn fail_reader(
    cleanup: &mut ChildCleanupGuard,
    shared: &Arc<ReaderShared>,
    failure: ReaderFailure,
) -> LocalServerError {
    let cleanup_error = cleanup
        .take()
        .and_then(|child| reap_owned_process(child).err());
    wait_for_stderr_done(shared);
    if let Some(detail) = cleanup_error {
        return LocalServerError::CleanupFailed {
            detail: format!(
                "while handling {} reader failure ({}): {detail}",
                failure.stream, failure.detail
            ),
        };
    }
    reader_failure_error(shared, failure)
}

fn fail_startup(
    cleanup: &mut ChildCleanupGuard,
    shared: &Arc<ReaderShared>,
    error: LocalServerError,
) -> LocalServerError {
    let cleanup_error = cleanup
        .take()
        .and_then(|child| reap_owned_process(child).err());
    wait_for_stderr_done(shared);
    if let Some(detail) = cleanup_error {
        return LocalServerError::CleanupFailed {
            detail: format!("while handling {error}: {detail}"),
        };
    }
    error
}
fn startup_timeout(
    cleanup: &mut ChildCleanupGuard,
    shared: &Arc<ReaderShared>,
    stderr_reader: JoinHandle<()>,
) -> LocalServerError {
    let cleanup_error = cleanup
        .take()
        .and_then(|child| reap_owned_process(child).err());
    let _ = join_reader_bounded(stderr_reader, shared, "stderr");
    wait_for_stderr_done(shared);
    let timeout = LocalServerError::StartupTimeout {
        stderr_tail: tail_text(shared),
    };
    if let Some(detail) = cleanup_error {
        return LocalServerError::CleanupFailed {
            detail: format!("while handling {timeout}: {detail}"),
        };
    }
    timeout
}

fn startup_failed(
    cleanup: &mut ChildCleanupGuard,
    shared: &Arc<ReaderShared>,
    stderr_reader: JoinHandle<()>,
    exit_code: Option<i32>,
) -> LocalServerError {
    let cleanup_error = cleanup
        .take()
        .and_then(|child| reap_owned_process(child).err());
    let _ = join_reader_bounded(stderr_reader, shared, "stderr");
    wait_for_stderr_done(shared);
    if let Some(detail) = cleanup_error {
        return LocalServerError::CleanupFailed {
            detail: format!("while handling local server startup exit: {detail}"),
        };
    }
    LocalServerError::StartupFailed {
        exit_code,
        stderr_tail: tail_text(shared),
    }
}
fn cancel_startup(
    cleanup: &mut ChildCleanupGuard,
    shared: &Arc<ReaderShared>,
    stdout_reader: JoinHandle<()>,
    stderr_reader: JoinHandle<()>,
) -> LocalServerError {
    let mut details = Vec::new();
    if let Some(detail) = cleanup
        .take()
        .and_then(|child| reap_owned_process(child).err())
    {
        details.push(format!("child cleanup: {detail}"));
    }

    if let Some(detail) = join_reader_bounded(stdout_reader, shared, "stdout") {
        details.push(detail);
    }
    if let Some(detail) = join_reader_bounded(stderr_reader, shared, "stderr") {
        details.push(detail);
    }
    wait_for_stderr_done(shared);

    LocalServerError::StartupCancelled {
        cleanup_detail: (!details.is_empty()).then(|| details.join("; ")),
    }
}
#[cfg(test)]
pub(super) fn await_startup(
    cleanup: ChildCleanupGuard,
    reader_shared: Arc<ReaderShared>,
    stdout_reader: JoinHandle<()>,
    stderr_reader: JoinHandle<()>,
    deadline: Option<Instant>,
    clock: StartupClock,
    hooks: StartupHooks,
) -> Result<LocalServerProcess, LocalServerError> {
    let not_cancelled = AtomicBool::new(false);
    await_startup_cancellable(
        StartupWaitInputs {
            cleanup,
            reader_shared,
            stdout_reader,
            stderr_reader,
            deadline,
            clock,
            hooks,
        },
        &not_cancelled,
    )
}

pub(super) fn await_startup_cancellable(
    startup: StartupWaitInputs,
    cancelled: &AtomicBool,
) -> Result<LocalServerProcess, LocalServerError> {
    let StartupWaitInputs {
        mut cleanup,
        reader_shared,
        stdout_reader,
        stderr_reader,
        deadline,
        clock,
        mut hooks,
    } = startup;
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err(cancel_startup(
                &mut cleanup,
                &reader_shared,
                stdout_reader,
                stderr_reader,
            ));
        }
        let (snapshot_ready, snapshot_published, snapshot_stdout_done, initial_failure) = {
            let state = reader_shared.lock();
            (
                state.ready.clone(),
                state.ready_published_at,
                state.stdout_done,
                reader_failure_from_state(&state),
            )
        };

        if let Some(failure) = initial_failure {
            return Err(fail_reader(&mut cleanup, &reader_shared, failure));
        }

        if let (Some(info), Some(published)) = (snapshot_ready, snapshot_published) {
            if let Some(hook) = hooks.after_ready_observed.take() {
                hook();
            }

            let status = match cleanup.child_mut() {
                Some(child) => child.try_wait(),
                None => {
                    return Err(LocalServerError::Crashed {
                        exit_code: None,
                        stderr_tail: tail_text(&reader_shared),
                    });
                }
            };
            match status {
                Ok(Some(status)) => {
                    let failure = {
                        let state = reader_shared.lock();
                        reader_failure_from_state(&state)
                    };
                    if let Some(failure) = failure {
                        return Err(fail_reader(&mut cleanup, &reader_shared, failure));
                    }
                    return Err(startup_failed(
                        &mut cleanup,
                        &reader_shared,
                        stderr_reader,
                        status.code(),
                    ));
                }
                Ok(None) => {}
                Err(error) => {
                    let failure = {
                        let state = reader_shared.lock();
                        reader_failure_from_state(&state)
                    };
                    if let Some(failure) = failure {
                        return Err(fail_reader(&mut cleanup, &reader_shared, failure));
                    }
                    return Err(fail_startup(
                        &mut cleanup,
                        &reader_shared,
                        LocalServerError::ReaderThreadFailed {
                            stream: "process".to_owned(),
                            detail: format!("try_wait failed after READY: {error}"),
                        },
                    ));
                }
            }

            let state = reader_shared.lock();
            if let Some(failure) = reader_failure_from_state(&state) {
                drop(state);
                return Err(fail_reader(&mut cleanup, &reader_shared, failure));
            }
            let ready_info = state.ready.clone().unwrap_or(info);
            let ready_published_at = state.ready_published_at.unwrap_or(published);
            let final_now = clock();
            let accepted = deadline
                .is_some_and(|deadline| ready_published_at < deadline && final_now < deadline);
            if !accepted {
                drop(state);
                return Err(startup_timeout(&mut cleanup, &reader_shared, stderr_reader));
            }
            if cancelled.load(Ordering::Acquire) {
                drop(state);
                return Err(cancel_startup(
                    &mut cleanup,
                    &reader_shared,
                    stdout_reader,
                    stderr_reader,
                ));
            }

            let Some(owned_child) = cleanup.take() else {
                drop(state);
                return Err(LocalServerError::Crashed {
                    exit_code: None,
                    stderr_tail: tail_text(&reader_shared),
                });
            };
            let OwnedProcessChild { child, process } = owned_child;
            drop(state);
            return Ok(LocalServerProcess {
                child: Some(child),
                process,
                ready_info,
                reader_shared,
                _stdout_reader: Some(stdout_reader),
                _stderr_reader: Some(stderr_reader),
            });
        }

        let status = match cleanup.child_mut() {
            Some(child) => child.try_wait(),
            None => {
                return Err(LocalServerError::Crashed {
                    exit_code: None,
                    stderr_tail: tail_text(&reader_shared),
                });
            }
        };
        match status {
            Ok(Some(status)) => {
                let failure = {
                    let state = reader_shared.lock();
                    reader_failure_from_state(&state)
                };
                if let Some(failure) = failure {
                    return Err(fail_reader(&mut cleanup, &reader_shared, failure));
                }
                return Err(startup_failed(
                    &mut cleanup,
                    &reader_shared,
                    stderr_reader,
                    status.code(),
                ));
            }
            Ok(None) => {}
            Err(error) => {
                let failure = {
                    let state = reader_shared.lock();
                    reader_failure_from_state(&state)
                };
                if let Some(failure) = failure {
                    return Err(fail_reader(&mut cleanup, &reader_shared, failure));
                }
                return Err(fail_startup(
                    &mut cleanup,
                    &reader_shared,
                    LocalServerError::ReaderThreadFailed {
                        stream: "process".to_owned(),
                        detail: format!("try_wait failed: {error}"),
                    },
                ));
            }
        }

        let state = reader_shared.lock();
        if let Some(failure) = reader_failure_from_state(&state) {
            drop(state);
            return Err(fail_reader(&mut cleanup, &reader_shared, failure));
        }
        if state.ready.is_some() {
            drop(state);
            continue;
        }
        if snapshot_stdout_done || state.stdout_done {
            drop(state);
            let cleanup_error = cleanup
                .take()
                .and_then(|child| reap_owned_process(child).err());
            wait_for_stderr_done(&reader_shared);
            if let Some(detail) = cleanup_error {
                return Err(LocalServerError::CleanupFailed {
                    detail: format!("while handling stdout EOF before READY: {detail}"),
                });
            }
            let stderr_tail = tail_text(&reader_shared);
            let mut detail = "stdout reached EOF before READY".to_owned();
            if !stderr_tail.is_empty() {
                detail.push_str("; stderr: ");
                detail.push_str(&stderr_tail);
            }
            return Err(LocalServerError::ReaderThreadFailed {
                stream: "stdout".to_owned(),
                detail,
            });
        }

        let now = clock();
        if deadline.is_none_or(|deadline| now >= deadline) {
            drop(state);
            return Err(startup_timeout(&mut cleanup, &reader_shared, stderr_reader));
        }
        let _ = reader_shared
            .changed
            .wait_timeout(state, Duration::from_millis(1));
    }
}
