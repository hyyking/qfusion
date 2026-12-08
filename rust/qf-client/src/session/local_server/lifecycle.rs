//! Spawn and manage the local qf-server child process.

use super::build::{
    AUTO_BUILT_SERVER_STARTUP_TIMEOUT, apply_managed_process_creation_flags,
    resolve_server_binary_for_current_process,
};
use super::process::{
    ChildCleanupGuard, OwnedProcessChild, ProcessLease, StartupProcessSlot, reap_owned_process,
    spawn_managed_child,
};
use super::startup::{
    ReaderShared, StartupClock, StartupHooks, StartupWaitInputs, await_startup_cancellable,
    drain_stderr, drain_stdout, join_reader_bounded, reader_failure_error,
    reader_failure_from_state, system_startup_clock, tail_text, wait_for_stderr_done,
};
use super::types::{LocalServerConfig, LocalServerError, ServerReadyInfo};
use crate::session::types::GametypeKind;
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// A running managed local server process.
///
/// Dropping this value makes a bounded best-effort attempt to kill and reap the
/// child when necessary. It does not block indefinitely if the operating system
/// refuses to kill the child or does not report its exit. This cleanup is not
/// guaranteed for process abort, forced OS termination, or `process::exit`; use
/// the Area 4 server idle timeout as a complementary safeguard.
pub struct LocalServerProcess {
    pub(super) child: Option<Child>,
    pub(super) process: Option<ProcessLease>,
    pub(super) ready_info: ServerReadyInfo,
    pub(super) reader_shared: Arc<ReaderShared>,
    pub(super) _stdout_reader: Option<JoinHandle<()>>,
    pub(super) _stderr_reader: Option<JoinHandle<()>>,
}

impl LocalServerProcess {
    /// Spawns a local server and waits for its startup `READY` line.
    ///
    /// After READY is observed, startup verifies the child and both readers,
    /// then checks reader errors and samples a fresh monotonic `final_now` while
    /// holding the reader-state lock. That synchronized decision is the success
    /// handoff linearization point.
    pub fn spawn(config: &LocalServerConfig) -> Result<Self, LocalServerError> {
        Self::spawn_cancellable(config, &AtomicBool::new(false))
    }

    /// Spawns a local server while observing cancellation during Cargo build and READY wait.
    ///
    /// Cancellation kills and reaps the child currently owned by startup, closes its pipes, and
    /// returns [`LocalServerError::StartupCancelled`]. Once READY is handed off, ownership moves
    /// to the returned `LocalServerProcess`; callers that race cancellation with that handoff
    /// must shut down a successfully returned process if their token is set.
    pub fn spawn_cancellable(
        config: &LocalServerConfig,
        cancelled: &AtomicBool,
    ) -> Result<Self, LocalServerError> {
        Self::spawn_with_clock_and_cancel(
            config,
            cancelled,
            system_startup_clock(),
            StartupHooks::default(),
        )
    }

    #[cfg(test)]
    pub(super) fn spawn_with_clock(
        config: &LocalServerConfig,
        clock: StartupClock,
        hooks: StartupHooks,
    ) -> Result<Self, LocalServerError> {
        Self::spawn_with_clock_and_cancel(config, &AtomicBool::new(false), clock, hooks)
    }

    pub(crate) fn spawn_with_control(
        config: &LocalServerConfig,
        cancelled: &AtomicBool,
        process_slot: &StartupProcessSlot,
    ) -> Result<Self, LocalServerError> {
        Self::spawn_with_clock_and_process_slot(
            config,
            cancelled,
            process_slot,
            system_startup_clock(),
            StartupHooks::default(),
        )
    }

    pub(super) fn spawn_with_clock_and_cancel(
        config: &LocalServerConfig,
        cancelled: &AtomicBool,
        clock: StartupClock,
        hooks: StartupHooks,
    ) -> Result<Self, LocalServerError> {
        let process_slot = StartupProcessSlot::new();
        Self::spawn_with_clock_and_process_slot(config, cancelled, &process_slot, clock, hooks)
    }

    fn spawn_with_clock_and_process_slot(
        config: &LocalServerConfig,
        cancelled: &AtomicBool,
        process_slot: &StartupProcessSlot,
        clock: StartupClock,
        mut hooks: StartupHooks,
    ) -> Result<Self, LocalServerError> {
        if cancelled.load(Ordering::Acquire) {
            return Err(LocalServerError::StartupCancelled {
                cleanup_detail: None,
            });
        }
        let resolution = resolve_server_binary_for_current_process(
            config.server_bin.as_deref(),
            cancelled,
            process_slot,
        )?;
        let executable = resolution.executable;
        let startup_timeout = if resolution.built_on_demand {
            config
                .startup_timeout
                .max(AUTO_BUILT_SERVER_STARTUP_TIMEOUT)
        } else {
            config.startup_timeout
        };
        let gametype = match &config.gametype {
            GametypeKind::Bomb => "bomb",
            GametypeKind::Freeplay => "freeplay",
            GametypeKind::Custom(name) => name.as_str(),
        };

        let mut command = Command::new(&executable);
        apply_managed_process_creation_flags(&mut command);
        command
            .arg(&config.map_input)
            .arg("--bind")
            .arg("127.0.0.1:0")
            .arg("--no-pure")
            .arg("--no-http-content")
            .arg("--exit-on-disconnect")
            .arg("--gametype")
            .arg(gametype);

        if let Some(entry) = &config.entry {
            command.arg("--entry").arg(entry);
        }
        for game_dir in &config.game_dirs {
            command.arg("--game-dir").arg(game_dir);
        }
        if config.bots > 0 {
            command.arg("--bots").arg(config.bots.to_string());
        }
        if config.start_match {
            command.arg("--start-match");
        }

        let deadline = clock().checked_add(startup_timeout);
        if let Some(hook) = hooks.after_deadline_before_spawn.take() {
            hook();
        }
        if cancelled.load(Ordering::Acquire) {
            return Err(LocalServerError::StartupCancelled {
                cleanup_detail: None,
            });
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let owned_child = match spawn_managed_child(&mut command, process_slot) {
            Ok(child) => child,
            Err(detail) if cancelled.load(Ordering::Acquire) => {
                return Err(LocalServerError::StartupCancelled {
                    cleanup_detail: Some(detail),
                });
            }
            Err(detail) => {
                return Err(LocalServerError::SpawnFailed { executable, detail });
            }
        };

        let mut cleanup = ChildCleanupGuard::from_owned(owned_child);
        if let Some(hook) = hooks.after_child_spawn_before_readers.take() {
            let child_id = cleanup
                .child_mut()
                .map(|child| child.id())
                .unwrap_or_default();
            hook(child_id);
        }

        if cancelled.load(Ordering::Acquire) {
            let cleanup_detail = cleanup
                .take()
                .and_then(|child| reap_owned_process(child).err());
            return Err(LocalServerError::StartupCancelled { cleanup_detail });
        }

        let stderr_pipe = match cleanup.child_mut().and_then(|child| child.stderr.take()) {
            Some(pipe) => pipe,
            None => {
                return Err(LocalServerError::ReaderThreadFailed {
                    stream: "stderr".to_owned(),
                    detail: "child stderr pipe is unavailable".to_owned(),
                });
            }
        };
        let stdout_pipe = match cleanup.child_mut().and_then(|child| child.stdout.take()) {
            Some(pipe) => pipe,
            None => {
                return Err(LocalServerError::ReaderThreadFailed {
                    stream: "stdout".to_owned(),
                    detail: "child stdout pipe is unavailable".to_owned(),
                });
            }
        };

        let reader_shared = Arc::new(ReaderShared::new_with_clock(Arc::clone(&clock)));
        let stderr_shared = Arc::clone(&reader_shared);
        let stderr_reader = match thread::Builder::new()
            .name("qf-server-stderr".to_owned())
            .spawn(move || drain_stderr(stderr_pipe, stderr_shared))
        {
            Ok(handle) => handle,
            Err(error) => {
                let cleanup_error = cleanup
                    .take()
                    .and_then(|child| reap_owned_process(child).err());
                wait_for_stderr_done(&reader_shared);
                if let Some(detail) = cleanup_error {
                    return Err(LocalServerError::CleanupFailed {
                        detail: format!("failed to start stderr reader ({error}); {detail}"),
                    });
                }
                return Err(LocalServerError::ReaderThreadFailed {
                    stream: "stderr".to_owned(),
                    detail: error.to_string(),
                });
            }
        };

        let stdout_shared = Arc::clone(&reader_shared);
        let stdout_reader = match thread::Builder::new()
            .name("qf-server-stdout".to_owned())
            .spawn(move || drain_stdout(stdout_pipe, stdout_shared))
        {
            Ok(handle) => handle,
            Err(error) => {
                let cleanup_error = cleanup
                    .take()
                    .and_then(|child| reap_owned_process(child).err());
                wait_for_stderr_done(&reader_shared);
                if let Some(detail) = cleanup_error {
                    return Err(LocalServerError::CleanupFailed {
                        detail: format!("failed to start stdout reader ({error}); {detail}"),
                    });
                }
                return Err(LocalServerError::ReaderThreadFailed {
                    stream: "stdout".to_owned(),
                    detail: error.to_string(),
                });
            }
        };

        if let Some(hook) = hooks.after_readers_started.take() {
            hook();
        }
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
            cancelled,
        )
    }

    /// Returns the parsed startup handshake information.
    pub fn ready_info(&self) -> &ServerReadyInfo {
        &self.ready_info
    }

    /// Returns the server socket address announced by `READY`.
    pub fn server_addr(&self) -> SocketAddr {
        self.ready_info.bind_addr
    }
    fn take_owned_child(&mut self) -> Option<OwnedProcessChild> {
        self.child.take().map(|child| OwnedProcessChild {
            child,
            process: self.process.take(),
        })
    }

    fn stop_readers_bounded(&mut self) {
        if let Some(reader) = self._stdout_reader.take()
            && let Some(detail) = join_reader_bounded(reader, &self.reader_shared, "stdout")
        {
            tracing::warn!(%detail, "local server stdout reader cleanup incomplete");
        }
        if let Some(reader) = self._stderr_reader.take()
            && let Some(detail) = join_reader_bounded(reader, &self.reader_shared, "stderr")
        {
            tracing::warn!(%detail, "local server stderr reader cleanup incomplete");
        }
        wait_for_stderr_done(&self.reader_shared);
    }
    /// Reports whether the server is alive and its stdout/stderr readers remain healthy.
    ///
    /// A reader I/O error triggers bounded child cleanup; cleanup failures are
    /// returned as `LocalServerError::CleanupFailed`. Ordinary EOF after READY is
    /// nonfatal while the child remains alive.
    pub fn check_alive(&mut self) -> Result<(), LocalServerError> {
        let Some(child) = self.child.as_mut() else {
            self.process = None;
            self.stop_readers_bounded();
            return Err(LocalServerError::Crashed {
                exit_code: None,
                stderr_tail: tail_text(&self.reader_shared),
            });
        };

        match child.try_wait() {
            Ok(Some(status)) => {
                self.child = None;
                let exit_code = status.code();
                let cleanup_error = self
                    .process
                    .as_ref()
                    .and_then(|process| process.terminate().err());
                self.process = None;
                self.stop_readers_bounded();
                let mut stderr_tail = tail_text(&self.reader_shared);
                let reader_failure = {
                    let state = self.reader_shared.lock();
                    reader_failure_from_state(&state)
                };
                if let Some(failure) = reader_failure {
                    if !stderr_tail.is_empty() {
                        stderr_tail.push('\n');
                    }
                    stderr_tail.push_str(&format!(
                        "{} reader I/O error: {}",
                        failure.stream, failure.detail
                    ));
                }
                if let Some(detail) = cleanup_error {
                    return Err(LocalServerError::CleanupFailed {
                        detail: format!(
                            "server exited with code {exit_code:?}; process-tree cleanup failed: {detail}; stderr: {stderr_tail}"
                        ),
                    });
                }
                Err(LocalServerError::Crashed {
                    exit_code,
                    stderr_tail,
                })
            }
            Ok(None) => {
                let failure = {
                    let state = self.reader_shared.lock();
                    reader_failure_from_state(&state)
                };
                if let Some(failure) = failure {
                    let cleanup_error = self
                        .take_owned_child()
                        .and_then(|child| reap_owned_process(child).err());
                    self.stop_readers_bounded();
                    if let Some(detail) = cleanup_error {
                        return Err(LocalServerError::CleanupFailed {
                            detail: format!(
                                "while handling {} reader failure: {detail}",
                                failure.stream
                            ),
                        });
                    }
                    return Err(reader_failure_error(&self.reader_shared, failure));
                }
                Ok(())
            }
            Err(error) => {
                let failure = {
                    let state = self.reader_shared.lock();
                    reader_failure_from_state(&state)
                };
                if let Some(failure) = failure {
                    let cleanup_error = self
                        .take_owned_child()
                        .and_then(|child| reap_owned_process(child).err());
                    self.stop_readers_bounded();
                    if let Some(detail) = cleanup_error {
                        return Err(LocalServerError::CleanupFailed {
                            detail: format!(
                                "while handling {} reader failure: {detail}",
                                failure.stream
                            ),
                        });
                    }
                    return Err(reader_failure_error(&self.reader_shared, failure));
                }
                wait_for_stderr_done(&self.reader_shared);
                Err(LocalServerError::Crashed {
                    exit_code: None,
                    stderr_tail: format!(
                        "process status check failed: {error}; {}",
                        tail_text(&self.reader_shared)
                    ),
                })
            }
        }
    }

    /// Shuts the server down after the network owner has sent UDP disconnect.
    ///
    /// The process is given up to `grace` to exit on its own, then cleanup makes
    /// a bounded best-effort kill and reap attempt. This method is idempotent after
    /// an observed exit or shutdown and never performs an unbounded blocking wait.
    pub fn shutdown(&mut self, grace: Duration) {
        let deadline = Instant::now().checked_add(grace);
        loop {
            let exited = match self.child.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(Some(_)) => true,
                    Ok(None) => false,
                    Err(_) => false,
                },
                None => true,
            };
            if exited {
                break;
            }
            if let Some(deadline) = deadline {
                if Instant::now() >= deadline {
                    break;
                }
            } else {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        if let Some(child) = self.take_owned_child()
            && let Err(detail) = reap_owned_process(child)
        {
            tracing::warn!(%detail, "local server cleanup failed");
        } else {
            self.process = None;
        }
        self.stop_readers_bounded();
    }
}
impl Drop for LocalServerProcess {
    fn drop(&mut self) {
        if let Some(child) = self.take_owned_child()
            && let Err(detail) = reap_owned_process(child)
        {
            tracing::warn!(%detail, "local server cleanup failed");
        } else {
            self.process = None;
        }
        self.stop_readers_bounded();
    }
}
