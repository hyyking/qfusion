//! Managed child-process ownership and bounded cleanup.

use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Default)]
struct StartupProcessState {
    cancelled: bool,
    next_id: u64,
    active: Option<(u64, Arc<dyn ProcessTreeControl>)>,
}

/// Shared cancellation and ownership boundary for one asynchronous startup.
#[derive(Clone, Default)]
pub(crate) struct StartupProcessSlot {
    state: Arc<Mutex<StartupProcessState>>,
    cancelled: Arc<AtomicBool>,
}

impl StartupProcessSlot {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn cancel(&self) -> Result<(), String> {
        self.cancelled.store(true, Ordering::Release);
        let process = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let first_cancellation = !state.cancelled;
            state.cancelled = true;
            first_cancellation
                .then(|| {
                    state
                        .active
                        .as_ref()
                        .map(|(_, process)| Arc::clone(process))
                })
                .flatten()
        };
        process.map_or(Ok(()), |process| process.terminate())
    }

    pub(crate) fn cancellation_flag(&self) -> &AtomicBool {
        &self.cancelled
    }

    pub(super) fn register(
        &self,
        process: Arc<dyn ProcessTreeControl>,
    ) -> Result<ProcessLease, String> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.cancelled || self.is_cancelled() {
            drop(state);
            let cleanup = process.terminate().err();
            return Err(cleanup.map_or_else(
                || "startup was cancelled before process registration".to_owned(),
                |detail| format!("startup was cancelled before process registration; {detail}"),
            ));
        }
        if state.active.is_some() {
            drop(state);
            let cleanup = process.terminate().err();
            return Err(cleanup.map_or_else(
                || "another startup process is still registered".to_owned(),
                |detail| format!("another startup process is still registered; {detail}"),
            ));
        }
        state.next_id = state.next_id.wrapping_add(1).max(1);
        let id = state.next_id;
        state.active = Some((id, Arc::clone(&process)));
        Ok(ProcessLease {
            slot: self.clone(),
            id,
            process,
        })
    }

    fn release(&self, id: u64) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state
            .active
            .as_ref()
            .is_some_and(|(active_id, _)| *active_id == id)
        {
            state.active = None;
        }
    }
}

pub(super) trait ProcessTreeControl: Send + Sync {
    fn terminate(&self) -> Result<(), String>;
}

pub(super) struct ProcessLease {
    slot: StartupProcessSlot,
    id: u64,
    process: Arc<dyn ProcessTreeControl>,
}

impl ProcessLease {
    pub(super) fn terminate(&self) -> Result<(), String> {
        self.process.terminate()
    }
}

impl Drop for ProcessLease {
    fn drop(&mut self) {
        self.slot.release(self.id);
    }
}

struct OwnedProcessTree {
    platform: ProcessTreePlatform,
    termination: Mutex<Option<Result<(), String>>>,
}

#[cfg(windows)]
struct WindowsJob {
    handle: Mutex<Option<usize>>,
}

#[cfg(windows)]
impl WindowsJob {
    fn create() -> std::io::Result<Self> {
        use std::ffi::c_void;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
            fn SetInformationJobObject(
                job: *mut c_void,
                class: i32,
                info: *const c_void,
                info_length: u32,
            ) -> i32;
            fn CloseHandle(handle: *mut c_void) -> i32;
        }

        #[repr(C)]
        #[derive(Default)]
        struct BasicLimitInformation {
            per_process_user_time_limit: i64,
            per_job_user_time_limit: i64,
            limit_flags: u32,
            minimum_working_set_size: usize,
            maximum_working_set_size: usize,
            active_process_limit: u32,
            affinity: usize,
            priority_class: u32,
            scheduling_class: u32,
        }

        #[repr(C)]
        #[derive(Default)]
        struct IoCounters {
            read_operation_count: u64,
            write_operation_count: u64,
            other_operation_count: u64,
            read_transfer_count: u64,
            write_transfer_count: u64,
            other_transfer_count: u64,
        }

        #[repr(C)]
        #[derive(Default)]
        struct ExtendedLimitInformation {
            basic_limit_information: BasicLimitInformation,
            io_info: IoCounters,
            process_memory_limit: usize,
            job_memory_limit: usize,
            peak_process_memory_used: usize,
            peak_job_memory_used: usize,
        }

        let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut limits = ExtendedLimitInformation::default();
        limits.basic_limit_information.limit_flags = 0x0000_2000;
        let configured = unsafe {
            SetInformationJobObject(
                handle,
                9,
                (&limits as *const ExtendedLimitInformation).cast(),
                std::mem::size_of::<ExtendedLimitInformation>() as u32,
            )
        };
        if configured == 0 {
            let error = std::io::Error::last_os_error();
            unsafe { CloseHandle(handle) };
            return Err(error);
        }
        Ok(Self {
            handle: Mutex::new(Some(handle as usize)),
        })
    }

    fn assign(&self, child: &Child) -> std::io::Result<()> {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        }

        let handle = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(handle) = *handle else {
            return Err(std::io::Error::other(
                "Windows job handle was already closed",
            ));
        };
        let assigned = unsafe {
            AssignProcessToJobObject(handle as *mut c_void, child.as_raw_handle().cast())
        };
        if assigned == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn terminate(&self) -> Result<(), String> {
        use std::ffi::c_void;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn TerminateJobObject(job: *mut c_void, exit_code: u32) -> i32;
        }

        let handle = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(handle) = *handle else {
            return Ok(());
        };
        let terminated = unsafe { TerminateJobObject(handle as *mut c_void, 1) };
        if terminated == 0 {
            Err(format!(
                "TerminateJobObject failed: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(windows)]
impl Drop for WindowsJob {
    fn drop(&mut self) {
        use std::ffi::c_void;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CloseHandle(handle: *mut c_void) -> i32;
        }
        if let Some(handle) = self
            .handle
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            unsafe { CloseHandle(handle as *mut c_void) };
        }
    }
}

enum ProcessTreePlatform {
    #[cfg(windows)]
    Windows(WindowsJob),
    #[cfg(unix)]
    Unix(i32),
    #[cfg(not(any(windows, unix)))]
    Unsupported,
}

struct PreparedProcessTree {
    #[cfg(windows)]
    job: WindowsJob,
}

impl PreparedProcessTree {
    fn new() -> std::io::Result<Self> {
        #[cfg(windows)]
        {
            Ok(Self {
                job: WindowsJob::create()?,
            })
        }
        #[cfg(not(windows))]
        {
            Ok(Self {})
        }
    }

    fn attach(self, child: &Child) -> std::io::Result<Arc<dyn ProcessTreeControl>> {
        #[cfg(windows)]
        {
            self.job.assign(child)?;
            Ok(Arc::new(OwnedProcessTree {
                platform: ProcessTreePlatform::Windows(self.job),
                termination: Mutex::new(None),
            }))
        }
        #[cfg(unix)]
        {
            Ok(Arc::new(OwnedProcessTree {
                platform: ProcessTreePlatform::Unix(child.id() as i32),
                termination: Mutex::new(None),
            }))
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = child;
            Ok(Arc::new(OwnedProcessTree {
                platform: ProcessTreePlatform::Unsupported,
                termination: Mutex::new(None),
            }))
        }
    }
}

impl ProcessTreeControl for OwnedProcessTree {
    fn terminate(&self) -> Result<(), String> {
        let mut result = self
            .termination
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(result) = &*result {
            return result.clone();
        }
        let termination = match &self.platform {
            #[cfg(windows)]
            ProcessTreePlatform::Windows(job) => job.terminate(),
            #[cfg(unix)]
            ProcessTreePlatform::Unix(process_group) => {
                terminate_unix_process_group(*process_group)
            }
            #[cfg(not(any(windows, unix)))]
            ProcessTreePlatform::Unsupported => {
                Err("process-tree cleanup is unsupported on this platform".to_owned())
            }
        };
        *result = Some(termination.clone());
        termination
    }
}

impl Drop for OwnedProcessTree {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

#[cfg(unix)]
fn terminate_unix_process_group(process_group: i32) -> Result<(), String> {
    #[link(name = "c")]
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    let result = unsafe { kill(-process_group, 9) };
    if result == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(3) {
        Ok(())
    } else {
        Err(format!(
            "kill process group {process_group} failed: {error}"
        ))
    }
}
pub(super) struct OwnedProcessChild {
    pub(super) child: Child,
    pub(super) process: Option<ProcessLease>,
}

impl OwnedProcessChild {
    pub(super) fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

pub(super) fn spawn_managed_child(
    command: &mut Command,
    process_slot: &StartupProcessSlot,
) -> Result<OwnedProcessChild, String> {
    if process_slot.is_cancelled() {
        return Err("startup was cancelled before process spawn".to_owned());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let prepared = PreparedProcessTree::new()
        .map_err(|error| format!("could not create process-tree owner: {error}"))?;
    let child = command
        .spawn()
        .map_err(|error| format!("spawn failed: {error}"))?;
    let tree = match prepared.attach(&child) {
        Ok(tree) => tree,
        Err(error) => {
            let cleanup = reap_child(child).err();
            return Err(cleanup.map_or_else(
                || format!("could not attach spawned process to its tree owner: {error}"),
                |detail| {
                    format!("could not attach spawned process to its tree owner: {error}; {detail}")
                },
            ));
        }
    };
    let process = match process_slot.register(tree) {
        Ok(process) => process,
        Err(error) => {
            let cleanup = reap_child(child).err();
            return Err(cleanup.map_or(error.clone(), |detail| format!("{error}; {detail}")));
        }
    };
    Ok(OwnedProcessChild {
        child,
        process: Some(process),
    })
}

pub(super) struct ChildCleanupGuard {
    process: Option<OwnedProcessChild>,
}

impl ChildCleanupGuard {
    pub(super) fn from_owned(process: OwnedProcessChild) -> Self {
        Self {
            process: Some(process),
        }
    }

    pub(super) fn child_mut(&mut self) -> Option<&mut Child> {
        self.process.as_mut().map(OwnedProcessChild::child_mut)
    }

    pub(super) fn take(&mut self) -> Option<OwnedProcessChild> {
        self.process.take()
    }
}
const CHILD_REAP_TIMEOUT: Duration = Duration::from_secs(2);
const CHILD_REAP_POLL_INTERVAL: Duration = Duration::from_millis(10);

pub(super) trait ChildCleanupOps {
    fn try_wait_exited(&mut self) -> std::io::Result<bool>;
    fn kill(&mut self) -> std::io::Result<()>;
}

impl ChildCleanupOps for Child {
    fn try_wait_exited(&mut self) -> std::io::Result<bool> {
        self.try_wait().map(|status| status.is_some())
    }

    fn kill(&mut self) -> std::io::Result<()> {
        Child::kill(self)
    }
}

pub(super) fn reap_child_with(
    child: &mut impl ChildCleanupOps,
    timeout: Duration,
) -> Result<(), String> {
    match child.try_wait_exited() {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(_) => {}
    }

    if let Err(kill_error) = child.kill() {
        return match child.try_wait_exited() {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!(
                "kill failed ({kill_error}) while the child is still running; it was not waited on"
            )),
            Err(status_error) => Err(format!(
                "kill failed ({kill_error}) and child exit could not be verified ({status_error})"
            )),
        };
    }

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait_exited() {
            Ok(true) => return Ok(()),
            Ok(false) if Instant::now() < deadline => {
                thread::sleep(
                    CHILD_REAP_POLL_INTERVAL
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            Ok(false) => {
                return Err(format!(
                    "kill succeeded but the child did not exit within {timeout:?}; it was not waited on"
                ));
            }
            Err(error) => {
                return Err(format!(
                    "kill succeeded but child exit could not be verified ({error})"
                ));
            }
        }
    }
}

fn reap_child(mut child: Child) -> Result<(), String> {
    reap_child_with(&mut child, CHILD_REAP_TIMEOUT)
}

pub(super) fn reap_owned_process(process: OwnedProcessChild) -> Result<(), String> {
    let OwnedProcessChild { child, process } = process;
    let tree_error = process
        .as_ref()
        .and_then(|process| process.terminate().err());
    let child_error = reap_child(child).err();
    drop(process);
    match (tree_error, child_error) {
        (None, None) => Ok(()),
        (Some(tree), None) => Err(format!("process-tree cleanup failed: {tree}")),
        (None, Some(child)) => Err(child),
        (Some(tree), Some(child)) => Err(format!("process-tree cleanup failed: {tree}; {child}")),
    }
}

impl Drop for ChildCleanupGuard {
    fn drop(&mut self) {
        if let Some(process) = self.take() {
            let _ = reap_owned_process(process);
        }
    }
}
