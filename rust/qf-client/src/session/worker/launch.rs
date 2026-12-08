//! Cancellable map, content, and local-server preparation before a session is installed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::session::local_server::process::StartupProcessSlot;
use crate::session_factory::{LaunchStage, SessionLaunch};
/// Human-readable state of the asynchronous pre-window session launch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchProgress {
    Preparing,
    LoadingMap,
    MountingContent,
    ResolvingServer,
    StartingLocalServer,
    Connecting,
    Cancelled,
    Failed(String),
    Ready,
}

impl LaunchProgress {
    /// A compact status string for the startup window.
    pub fn detail(&self) -> String {
        match self {
            Self::Preparing => "PREPARING SESSION".into(),
            Self::LoadingMap => "LOADING MAP".into(),
            Self::MountingContent => "MOUNTING GAME CONTENT".into(),
            Self::ResolvingServer => "RESOLVING SERVER".into(),
            Self::StartingLocalServer => {
                "BUILDING / STARTING LOCAL SERVER; WAITING FOR READY".into()
            }
            Self::Connecting => "CONNECTING".into(),
            Self::Cancelled => "STARTUP CANCELLED".into(),
            Self::Failed(error) => format!("STARTUP FAILED: {error}"),
            Self::Ready => "SESSION READY".into(),
        }
    }

    fn from_stage(stage: LaunchStage) -> Self {
        match stage {
            LaunchStage::LoadingMap => Self::LoadingMap,
            LaunchStage::MountingContent => Self::MountingContent,
            LaunchStage::ResolvingServer => Self::ResolvingServer,
            LaunchStage::StartingLocalServer => Self::StartingLocalServer,
            LaunchStage::Connecting => Self::Connecting,
        }
    }
}

/// A cancellable launch computation; dropping cancels, waits briefly, and detaches blocked work.
pub struct SessionLaunchWorker {
    cancelled: Arc<AtomicBool>,
    process_slot: StartupProcessSlot,
    progress: Arc<RwLock<LaunchProgress>>,
    result: Option<Receiver<Result<SessionLaunch, String>>>,
    thread: Option<JoinHandle<()>>,
}

fn drop_launch_result_receiver_off_thread(receiver: Receiver<Result<SessionLaunch, String>>) {
    let receiver = Arc::new(Mutex::new(Some(receiver)));
    let cleanup_receiver = Arc::clone(&receiver);
    let spawned = thread::Builder::new()
        .name("qf-client-launch-result-cleanup".to_owned())
        .spawn(move || {
            let receiver = cleanup_receiver
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            drop(receiver);
        });
    if spawned.is_err()
        && let Some(receiver) = receiver
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    {
        std::mem::forget(receiver);
    }
}
fn spawn_supervised_task<T, F, C>(
    name: &str,
    cancelled: Arc<AtomicBool>,
    sender: SyncSender<Result<T, String>>,
    task: F,
    cleanup: C,
) -> Result<JoinHandle<()>, String>
where
    T: Send + 'static,
    F: FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static,
    C: FnOnce(T) + Send + 'static,
{
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let result = task(&cancelled);
            let result = discard_late_result(result, &cancelled, cleanup);
            let _ = sender.send(result);
        })
        .map_err(|error| format!("cannot start {name}: {error}"))
}
fn discard_late_result<T>(
    result: Result<T, String>,
    cancelled: &AtomicBool,
    cleanup: impl FnOnce(T),
) -> Result<T, String> {
    match result {
        Ok(value) if cancelled.load(Ordering::Acquire) => {
            cleanup(value);
            Err("startup cancelled".into())
        }
        other => other,
    }
}
impl SessionLaunchWorker {
    /// Starts map/DNS/content/local-server work away from the window thread.
    pub fn start(options: crate::cli::CliOptions, start_match: bool) -> Result<Self, String> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let process_slot = StartupProcessSlot::new();
        let progress = Arc::new(RwLock::new(LaunchProgress::Preparing));
        let (sender, result) = mpsc::sync_channel(1);
        let thread_cancelled = Arc::clone(&cancelled);
        let thread_progress = Arc::clone(&progress);
        let thread_process_slot = process_slot.clone();
        let worker = spawn_supervised_task(
            "qf-client-session-launch",
            thread_cancelled,
            sender,
            move |_cancelled| {
                let update_progress = |stage| {
                    *thread_progress
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        LaunchProgress::from_stage(stage);
                };
                crate::session_factory::create_session_with_process_slot(
                    &options,
                    start_match,
                    &thread_process_slot,
                    update_progress,
                )
            },
            |mut launch| launch.session.shutdown(),
        )?;
        Ok(Self {
            cancelled,
            process_slot,
            progress,
            result: Some(result),
            thread: Some(worker),
        })
    }

    pub fn progress(&self) -> LaunchProgress {
        self.progress
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Request cancellation; the worker remains supervised until it reports completion.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Err(error) = self.process_slot.cancel() {
            tracing::warn!(%error, "startup process-tree cancellation failed");
        }
    }

    /// Returns the completed launch at most once and joins its finished worker thread.
    pub fn try_take_result(&mut self) -> Option<Result<SessionLaunch, String>> {
        let result = self.result.as_ref()?.try_recv();
        match result {
            Ok(result) => {
                self.result = None;
                if let Some(worker) = self.thread.take() {
                    let _ = worker.join();
                }
                Some(result)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.result = None;
                if let Some(worker) = self.thread.take() {
                    let _ = worker.join();
                }
                Some(Err(
                    "session launch worker terminated without a result".into()
                ))
            }
        }
    }
}

impl Drop for SessionLaunchWorker {
    fn drop(&mut self) {
        if self.result.is_some() {
            self.cancel();
        }
        if let Some(worker) = self.thread.take() {
            let deadline = Instant::now() + Duration::from_millis(75);
            while !worker.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            drop(worker);
        }
        if let Some(receiver) = self.result.take() {
            drop_launch_result_receiver_off_thread(receiver);
        }
    }
}

#[cfg(test)]
mod tests;
