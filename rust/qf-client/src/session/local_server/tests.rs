use super::build::{
    CREATE_NO_WINDOW, CargoBuildConfiguration, ServerBuildContext, ServerBuildContextConfigInputs,
    ServerBuildProfile, ambiguous_build_context, client_target_dir_with, file_metadata_error,
    looks_like_target_triple, resolve_server_binary_with, resolve_server_binary_with_fallback,
    resolve_server_binary_with_fallback_impl, resolve_server_build_context_with,
    resolve_server_build_context_with_config_reader, server_build_command, server_name,
    supervise_server_build_child,
};
use super::lifecycle::LocalServerProcess;
use super::process::{
    ChildCleanupGuard, ChildCleanupOps, OwnedProcessChild, ProcessTreeControl, StartupProcessSlot,
    reap_child_with,
};
use super::startup::{
    ReaderShared, STDERR_TAIL_BYTES, StartupClock, StartupHooks, await_startup, drain_stderr,
    drain_stdout, join_reader_bounded, parse_ready_line, system_startup_clock, tail_text,
    wait_for_stderr_done,
};
use super::types::{LocalServerConfig, LocalServerError};
use crate::session::types::GametypeKind;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

static HELPER_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn target_helper_root() -> PathBuf {
    if let Some(target) = std::env::var_os("CARGO_TARGET_DIR") {
        PathBuf::from(target)
    } else {
        std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("target"))
    }
}

struct HelperFixture {
    dir: PathBuf,
    binary: PathBuf,
}

impl Drop for HelperFixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.binary);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn compile_helper() -> HelperFixture {
    let root = target_helper_root();
    let sequence = HELPER_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let dir = root.join(format!(
        "qf-local-server-test-{}-{sequence}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create target helper directory");
    let source = dir.join("helper.rs");
    let binary = dir.join(if cfg!(windows) {
        "qf-server-helper.exe"
    } else {
        "qf-server-helper"
    });

    let helper_source = r#"
use std::io::Write;
use std::thread;
use std::time::Duration;

fn arg_after(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find_map(|pair| if pair[0] == name { Some(pair[1].clone()) } else { None })
}
fn entry_path(args: &[String]) -> Option<String> { arg_after(args, "--entry") }
fn write_evidence(args: &[String]) {
    if let Some(path) = entry_path(args) {
        let mut text = format!("PID={}\n", std::process::id());
        for arg in args { text.push_str("ARG="); text.push_str(arg); text.push('\n'); }
        let _ = std::fs::write(path, text);
    }
}
fn append_marker(args: &[String]) {
    if let Some(path) = entry_path(args) {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(path) {
            let _ = writeln!(file, "POST_READY_COMPLETE");
            let _ = file.flush();
        }
    }
}
fn flood(stream: &mut impl Write, size: usize) {
    let chunk = vec![b'x'; 8192];
    let mut remaining = size;
    while remaining > 0 {
        let count = remaining.min(chunk.len());
        let _ = stream.write_all(&chunk[..count]);
        let _ = stream.flush();
        remaining -= count;
    }
}
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("ready");
    match mode {
        "early" => {
            eprintln!("early boom on stderr");
            let _ = std::io::stderr().flush();
            std::process::exit(23);
        }
        "timeout" => {
            eprintln!("timeout child stderr tail");
            let _ = std::io::stderr().flush();
            write_evidence(&args);
            thread::sleep(Duration::from_secs(30));
        }
        "crash" => {
            write_evidence(&args);
            println!("READY 127.0.0.1:42123 spawn_count=1 map=wbomb1");
            let _ = std::io::stdout().flush();
            thread::sleep(Duration::from_millis(250));
            eprintln!("post-ready crash diagnostic 42");
            let _ = std::io::stderr().flush();
            std::process::exit(42);
        }
        "shutdown" => {
            write_evidence(&args);
            println!("READY 127.0.0.1:42123 spawn_count=2 map=shutdown");
            let _ = std::io::stdout().flush();
            thread::sleep(Duration::from_millis(100));
        }
        "ready-then-exit" => {
            write_evidence(&args);
            println!("READY 127.0.0.1:42123 spawn_count=1 map=raced");
            let _ = std::io::stdout().flush();
            std::process::exit(29);
        }
        "ready-stay" | "ready" => {
            write_evidence(&args);
            println!("READY 127.0.0.1:42123 spawn_count=2 map=wbomb1 unknown=x");
            let _ = std::io::stdout().flush();
            thread::sleep(Duration::from_secs(30));
        }
        "no-optionals" => {
            if args.iter().any(|arg| arg == "--entry" || arg == "--game-dir" || arg == "--bots" || arg == "--start-match") {
                eprintln!("unexpected optional flag");
                std::process::exit(26);
            }
            println!("READY 127.0.0.1:42125 spawn_count=1 map=nooptionals");
            let _ = std::io::stdout().flush();
            thread::sleep(Duration::from_secs(30));
        }
        "flood-ready" => {
            write_evidence(&args);

            let pre_out = thread::spawn(|| { let mut stream = std::io::stdout(); flood(&mut stream, 128 * 1024); });
            let pre_err = thread::spawn(|| { let mut stream = std::io::stderr(); flood(&mut stream, 256 * 1024); });
            let _ = pre_out.join();
            let _ = pre_err.join();

            let mut out = std::io::stdout();
            let mut err = std::io::stderr();
            let _ = err.write_all(b"\n");
            let _ = out.write_all(b"\nREADY 127.0.0.1:42124 spawn_count=3 map=floodmap\n");
            let _ = err.flush();
            let _ = out.flush();

            let post_out = thread::spawn(|| { let mut stream = std::io::stdout(); flood(&mut stream, 256 * 1024); });
            let post_err = thread::spawn(|| { let mut stream = std::io::stderr(); flood(&mut stream, 256 * 1024); });
            let _ = post_out.join();
            let _ = post_err.join();
            append_marker(&args);
            thread::sleep(Duration::from_secs(30));
        }
        _ => { eprintln!("unknown helper mode"); std::process::exit(24); }
    }
}
"#;

    fs::write(&source, helper_source).expect("write target helper source");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| OsString::from("rustc"));
    let status = Command::new(rustc)
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .status()
        .expect("run rustc for test helper");
    assert!(status.success(), "helper compilation failed");
    HelperFixture { dir, binary }
}
fn helper_config(
    helper: &HelperFixture,
    mode: &str,
    evidence: Option<&Path>,
    timeout: Duration,
) -> LocalServerConfig {
    LocalServerConfig {
        map_input: PathBuf::from(mode),
        entry: evidence.map(|path| path.to_string_lossy().into_owned()),
        game_dirs: Vec::new(),
        gametype: GametypeKind::Bomb,
        bots: 0,
        start_match: false,
        server_bin: Some(helper.binary.clone()),
        startup_timeout: timeout,
    }
}

fn fake_clock() -> (StartupClock, Arc<AtomicU64>) {
    let origin = Instant::now();
    let offset_ms = Arc::new(AtomicU64::new(0));
    let clock_offset = Arc::clone(&offset_ms);
    let clock: StartupClock =
        Arc::new(move || origin + Duration::from_millis(clock_offset.load(Ordering::SeqCst)));
    (clock, offset_ms)
}

fn read_pid(path: &Path) -> u32 {
    let text = fs::read_to_string(path).expect("read helper pid evidence");
    text.lines()
        .find_map(|line| line.strip_prefix("PID="))
        .expect("PID evidence")
        .parse()
        .expect("numeric PID")
}
fn pid_alive(pid: u32) -> bool {
    if cfg!(windows) {
        let output = Command::new("tasklist")
            .args(["/FO", "CSV", "/NH", "/FI"])
            .arg(format!("PID eq {pid}"))
            .output();
        match output {
            Ok(output) => String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()),
            Err(_) => true,
        }
    } else {
        let output = Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "pid="])
            .output();
        match output {
            Ok(output) => !output.stdout.is_empty(),
            Err(_) => true,
        }
    }
}
fn wait_for_pid_exit_id(pid: u32) {
    assert_ne!(pid, 0, "expected a captured helper PID");
    let deadline = Instant::now() + Duration::from_secs(3);
    while pid_alive(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(!pid_alive(pid), "helper process {pid} remained alive");
}

fn wait_for_pid_exit(path: &Path) {
    wait_for_pid_exit_id(read_pid(path));
}

fn force_kill_pid(pid: u32) {
    if cfg!(windows) {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output();
    } else {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).output();
    }
}
fn launch_live_helper(helper: &HelperFixture, evidence: Option<&Path>) -> Child {
    let mut command = Command::new(&helper.binary);
    command
        .arg("ready-stay")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(evidence) = evidence {
        command.arg("--entry").arg(evidence);
    }
    command.spawn().expect("spawn live helper child")
}

fn injected_startup<R1, R2>(
    child: Child,
    shared: Arc<ReaderShared>,
    clock: StartupClock,
    timeout: Duration,
    hooks: StartupHooks,
    stdout: R1,
    stderr: R2,
) -> Result<LocalServerProcess, LocalServerError>
where
    R1: Read + Send + 'static,
    R2: Read + Send + 'static,
{
    let deadline = clock().checked_add(timeout);
    let stdout_shared = Arc::clone(&shared);
    let stdout_reader = thread::spawn(move || drain_stdout(stdout, stdout_shared));
    let stderr_shared = Arc::clone(&shared);
    let stderr_reader = thread::spawn(move || drain_stderr(stderr, stderr_shared));
    await_startup(
        ChildCleanupGuard::from_owned(OwnedProcessChild {
            child,
            process: None,
        }),
        shared,
        stdout_reader,
        stderr_reader,
        deadline,
        clock,
        hooks,
    )
}

fn wait_for_reader_error(shared: &Arc<ReaderShared>, stream: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let state = shared.lock();
        let failed = match stream {
            "stdout" => state.stdout_error.is_some(),
            "stderr" => state.stderr_error.is_some(),
            _ => false,
        };
        if failed {
            return;
        }
        assert!(Instant::now() < deadline, "{stream} reader did not fail");
        drop(state);
        thread::sleep(Duration::from_millis(1));
    }
}

struct ImmediateReadError(&'static str);

impl Read for ImmediateReadError {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other(self.0))
    }
}

struct GateThenError {
    first_bytes: Option<std::io::Cursor<Vec<u8>>>,
    gate: std::sync::mpsc::Receiver<()>,
    detail: &'static str,
    gate_opened: bool,
}

impl GateThenError {
    fn new(
        first_bytes: Option<&[u8]>,
        gate: std::sync::mpsc::Receiver<()>,
        detail: &'static str,
    ) -> Self {
        Self {
            first_bytes: first_bytes.map(|bytes| std::io::Cursor::new(bytes.to_vec())),
            gate,
            detail,
            gate_opened: false,
        }
    }
}

impl Read for GateThenError {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if let Some(bytes) = &mut self.first_bytes {
            if bytes.position() < bytes.get_ref().len() as u64 {
                return bytes.read(buffer);
            }
            self.first_bytes = None;
        }
        if !self.gate_opened {
            let _ = self.gate.recv();
            self.gate_opened = true;
            return Err(std::io::Error::other(self.detail));
        }
        Err(std::io::Error::other(self.detail))
    }
}

struct GateThenEof(std::sync::mpsc::Receiver<()>);

impl Read for GateThenEof {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        let _ = self.0.recv();
        Ok(0)
    }
}

struct GateThenBytesEof {
    gate: std::sync::mpsc::Receiver<()>,
    bytes: Option<std::io::Cursor<Vec<u8>>>,
    opened: bool,
}

impl Read for GateThenBytesEof {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if !self.opened {
            let _ = self.gate.recv();
            self.opened = true;
            self.bytes = Some(std::io::Cursor::new(
                b"delayed stderr diagnostic bytes".to_vec(),
            ));
        }
        self.bytes
            .as_mut()
            .expect("delayed bytes available")
            .read(buffer)
    }
}
struct TestProcessTree {
    members: Vec<Arc<AtomicBool>>,
    terminations: Arc<std::sync::atomic::AtomicUsize>,
    terminated: AtomicBool,
    pipe_release: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl TestProcessTree {
    fn new(
        member_count: usize,
        pipe_release: Option<std::sync::mpsc::Sender<()>>,
    ) -> (
        Arc<Self>,
        Vec<Arc<AtomicBool>>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let members = (0..member_count)
            .map(|_| Arc::new(AtomicBool::new(true)))
            .collect::<Vec<_>>();
        let terminations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tree = Arc::new(Self {
            members: members.clone(),
            terminations: Arc::clone(&terminations),
            terminated: AtomicBool::new(false),
            pipe_release: Mutex::new(pipe_release),
        });
        (tree, members, terminations)
    }
}

impl ProcessTreeControl for TestProcessTree {
    fn terminate(&self) -> Result<(), String> {
        if !self.terminated.swap(true, Ordering::SeqCst) {
            self.terminations.fetch_add(1, Ordering::SeqCst);
            for member in &self.members {
                member.store(false, Ordering::Release);
            }
            if let Some(release) = self
                .pipe_release
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                let _ = release.send(());
            }
        }
        Ok(())
    }
}

#[test]
fn blocked_synchronous_launch_cannot_register_a_late_child_after_cancellation() {
    let slot = StartupProcessSlot::new();
    let worker_slot = slot.clone();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = entered_tx.send(());
        let _ = release_rx.recv();
        let (tree, members, terminations) = TestProcessTree::new(1, None);
        let owner: Arc<dyn ProcessTreeControl> = tree;
        let rejected = worker_slot.register(owner).is_err();
        let _ = result_tx.send((
            rejected,
            members[0].load(Ordering::Acquire),
            terminations.load(Ordering::SeqCst),
        ));
    });
    entered_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("launch reached its synchronous map/DNS wait");

    slot.cancel().expect("cancellation with no active process");
    release_tx.send(()).expect("release blocked startup phase");
    let (rejected, still_alive, terminations) = result_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("late launch path completed");
    worker.join().expect("modeled launch thread");

    assert!(rejected, "a late process registration must be rejected");
    assert!(
        !still_alive,
        "the process created in the race must be terminated"
    );
    assert_eq!(terminations, 1, "tree cleanup must happen exactly once");
}

#[test]
fn ready_cancellation_unblocks_a_descendant_held_pipe_before_bounded_join() {
    let slot = StartupProcessSlot::new();
    let (pipe_release_tx, pipe_release_rx) = std::sync::mpsc::channel();
    let (tree, members, terminations) = TestProcessTree::new(2, Some(pipe_release_tx));
    let owner: Arc<dyn ProcessTreeControl> = tree;
    let _lease = slot.register(owner).expect("register READY process tree");
    let shared = Arc::new(ReaderShared::new());
    {
        let mut state = shared.lock();
        state.ready = parse_ready_line("READY 127.0.0.1:27015");
        state.ready_published_at = Some(Instant::now());
    }
    let reader_shared = Arc::clone(&shared);
    let reader = thread::spawn(move || {
        pipe_release_rx
            .recv()
            .expect("descendant retains inherited pipe until tree termination");
        let mut state = reader_shared.lock();
        state.stdout_done = true;
        reader_shared.changed.notify_all();
    });
    let started = Instant::now();
    slot.cancel().expect("terminate READY process tree");
    let join_error = join_reader_bounded(reader, &shared, "stdout");

    assert_eq!(join_error, None);
    assert!(started.elapsed() < Duration::from_millis(250));
    assert!(members.iter().all(|member| !member.load(Ordering::Acquire)));
    assert_eq!(terminations.load(Ordering::SeqCst), 1);
}

#[test]
fn cargo_like_parent_and_descendants_are_terminated_once() {
    let slot = StartupProcessSlot::new();
    let (tree, members, terminations) = TestProcessTree::new(3, None);
    let owner: Arc<dyn ProcessTreeControl> = tree;
    let lease = slot
        .register(owner)
        .expect("register Cargo-like process tree");

    slot.cancel().expect("terminate Cargo-like process tree");
    slot.cancel().expect("repeated cancellation is idempotent");

    assert!(members.iter().all(|member| !member.load(Ordering::Acquire)));
    assert_eq!(terminations.load(Ordering::SeqCst), 1);
    drop(lease);
    assert_eq!(terminations.load(Ordering::SeqCst), 1);
}
#[test]
fn parses_ready_variants_and_rejects_malformed_values() {
    let info = parse_ready_line("READY 127.0.0.1:27015").unwrap();
    assert_eq!(info.bind_addr, "127.0.0.1:27015".parse().unwrap());
    assert_eq!(info.spawn_count, None);
    assert_eq!(info.map_name, None);

    let info =
        parse_ready_line("READY [::1]:27016 spawn_count=12 map=wbomb1 unknown=ignored").unwrap();
    assert_eq!(info.bind_addr, "[::1]:27016".parse().unwrap());
    assert_eq!(info.spawn_count, Some(12));
    assert_eq!(info.map_name, Some("wbomb1".to_owned()));
    assert_eq!(
        info.raw_line,
        "READY [::1]:27016 spawn_count=12 map=wbomb1 unknown=ignored"
    );

    assert!(parse_ready_line("NOTREADY 127.0.0.1:27015").is_none());
    assert!(parse_ready_line("READY not-an-address").is_none());
    assert!(parse_ready_line("READY 127.0.0.1:27015 spawn_count=bad").is_none());
    assert!(parse_ready_line("READY 127.0.0.1:27015 spawn_count=").is_none());
    assert!(parse_ready_line("READY 127.0.0.1:27015 map=").is_none());
}
#[test]
fn cancelling_never_ready_startup_kills_child_and_releases_readers() {
    let helper = compile_helper();
    let evidence = helper.dir.join("never-ready-pid.txt");
    let config = helper_config(
        &helper,
        "timeout",
        Some(&evidence),
        Duration::from_secs(300),
    );
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::clone(&cancelled);
    let worker =
        thread::spawn(move || LocalServerProcess::spawn_cancellable(&config, &worker_cancelled));

    let deadline = Instant::now() + Duration::from_secs(3);
    while !evidence.is_file() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        evidence.is_file(),
        "never-READY helper did not record its PID"
    );
    let pid = read_pid(&evidence);
    let cancelled_at = Instant::now();
    cancelled.store(true, Ordering::Release);
    let result = worker.join().expect("startup supervisor thread");
    assert!(
        matches!(&result, Err(LocalServerError::StartupCancelled { .. })),
        "unexpected cancellation result"
    );
    assert!(cancelled_at.elapsed() < Duration::from_secs(1));
    wait_for_pid_exit_id(pid);
}

#[test]
fn cancellation_races_at_spawn_and_ready_handoff_reap_owned_child() {
    let helper = compile_helper();
    let before_ready_evidence = helper.dir.join("cancel-after-spawn.txt");
    let before_ready_config = helper_config(
        &helper,
        "timeout",
        Some(&before_ready_evidence),
        Duration::from_secs(300),
    );
    let cancelled = Arc::new(AtomicBool::new(false));
    let hook_cancelled = Arc::clone(&cancelled);
    let captured_pid = Arc::new(AtomicU64::new(0));
    let hook_pid = Arc::clone(&captured_pid);
    let hooks = StartupHooks {
        after_child_spawn_before_readers: Some(Box::new(move |pid| {
            hook_pid.store(u64::from(pid), Ordering::SeqCst);
            hook_cancelled.store(true, Ordering::Release);
        })),
        ..StartupHooks::default()
    };
    assert!(matches!(
        LocalServerProcess::spawn_with_clock_and_cancel(
            &before_ready_config,
            &cancelled,
            system_startup_clock(),
            hooks,
        ),
        Err(LocalServerError::StartupCancelled { .. })
    ));
    wait_for_pid_exit_id(captured_pid.load(Ordering::SeqCst) as u32);

    let handoff_evidence = helper.dir.join("cancel-at-ready-handoff.txt");
    let handoff_config = helper_config(
        &helper,
        "ready-stay",
        Some(&handoff_evidence),
        Duration::from_secs(3),
    );
    let cancelled = Arc::new(AtomicBool::new(false));
    let hook_cancelled = Arc::clone(&cancelled);
    let hooks = StartupHooks {
        after_ready_observed: Some(Box::new(move || {
            hook_cancelled.store(true, Ordering::Release);
        })),
        ..StartupHooks::default()
    };
    let result = LocalServerProcess::spawn_with_clock_and_cancel(
        &handoff_config,
        &cancelled,
        system_startup_clock(),
        hooks,
    );
    assert!(matches!(
        result,
        Err(LocalServerError::StartupCancelled { .. })
    ));
    wait_for_pid_exit(&handoff_evidence);
}
#[test]
fn startup_deadline_is_sampled_before_launch_and_final_handoff() {
    let helper = compile_helper();

    let (clock, offset) = fake_clock();
    let captured_pid = Arc::new(AtomicU64::new(0));
    let pid_slot = Arc::clone(&captured_pid);
    let clock_offset = Arc::clone(&offset);
    let mut config = helper_config(&helper, "ready-stay", None, Duration::from_millis(10));
    let hooks = StartupHooks {
        after_child_spawn_before_readers: Some(Box::new(move |pid| {
            pid_slot.store(u64::from(pid), Ordering::SeqCst);
            clock_offset.store(10, Ordering::SeqCst);
        })),
        ..StartupHooks::default()
    };
    assert!(matches!(
        LocalServerProcess::spawn_with_clock(&config, clock, hooks),
        Err(LocalServerError::StartupTimeout { .. })
    ));
    wait_for_pid_exit_id(captured_pid.load(Ordering::SeqCst) as u32);

    let (clock, offset) = fake_clock();
    let captured_pid = Arc::new(AtomicU64::new(0));
    let pid_slot = Arc::clone(&captured_pid);
    let clock_offset = Arc::clone(&offset);
    let hooks = StartupHooks {
        after_child_spawn_before_readers: Some(Box::new(move |pid| {
            pid_slot.store(u64::from(pid), Ordering::SeqCst);
            clock_offset.store(11, Ordering::SeqCst);
        })),
        ..StartupHooks::default()
    };
    assert!(matches!(
        LocalServerProcess::spawn_with_clock(&config, clock, hooks),
        Err(LocalServerError::StartupTimeout { .. })
    ));
    wait_for_pid_exit_id(captured_pid.load(Ordering::SeqCst) as u32);
    let (clock, offset) = fake_clock();
    let captured_pid = Arc::new(AtomicU64::new(0));
    let pid_slot = Arc::clone(&captured_pid);
    let clock_offset = Arc::clone(&offset);
    config.startup_timeout = Duration::from_millis(10);
    let hooks = StartupHooks {
        after_child_spawn_before_readers: Some(Box::new(move |pid| {
            pid_slot.store(u64::from(pid), Ordering::SeqCst);
        })),
        after_ready_observed: Some(Box::new(move || {
            clock_offset.store(10, Ordering::SeqCst);
        })),
        ..StartupHooks::default()
    };
    assert!(matches!(
        LocalServerProcess::spawn_with_clock(&config, clock, hooks),
        Err(LocalServerError::StartupTimeout { .. })
    ));
    wait_for_pid_exit_id(captured_pid.load(Ordering::SeqCst) as u32);

    let (clock, offset) = fake_clock();
    let captured_pid = Arc::new(AtomicU64::new(0));
    let pid_slot = Arc::clone(&captured_pid);
    let clock_offset = Arc::clone(&offset);
    let hooks = StartupHooks {
        after_child_spawn_before_readers: Some(Box::new(move |pid| {
            pid_slot.store(u64::from(pid), Ordering::SeqCst);
        })),
        after_ready_observed: Some(Box::new(move || {
            clock_offset.store(11, Ordering::SeqCst);
        })),
        ..StartupHooks::default()
    };
    assert!(matches!(
        LocalServerProcess::spawn_with_clock(&config, clock, hooks),
        Err(LocalServerError::StartupTimeout { .. })
    ));
    wait_for_pid_exit_id(captured_pid.load(Ordering::SeqCst) as u32);

    let (clock, offset) = fake_clock();
    let captured_pid = Arc::new(AtomicU64::new(0));
    let pid_slot = Arc::clone(&captured_pid);
    let hooks = StartupHooks {
        after_child_spawn_before_readers: Some(Box::new(move |pid| {
            pid_slot.store(u64::from(pid), Ordering::SeqCst);
        })),
        after_ready_observed: Some(Box::new(move || {
            offset.store(9, Ordering::SeqCst);
        })),
        ..StartupHooks::default()
    };
    let mut process = LocalServerProcess::spawn_with_clock(&config, clock, hooks)
        .expect("READY before the strict startup deadline should succeed");
    let pid = captured_pid.load(Ordering::SeqCst) as u32;
    process.shutdown(Duration::ZERO);
    wait_for_pid_exit_id(pid);

    let (clock, _) = fake_clock();
    let captured_pid = Arc::new(AtomicU64::new(0));
    let pid_slot = Arc::clone(&captured_pid);
    config.startup_timeout = Duration::ZERO;
    let hooks = StartupHooks {
        after_child_spawn_before_readers: Some(Box::new(move |pid| {
            pid_slot.store(u64::from(pid), Ordering::SeqCst);
        })),
        ..StartupHooks::default()
    };
    assert!(matches!(
        LocalServerProcess::spawn_with_clock(&config, clock, hooks),
        Err(LocalServerError::StartupTimeout { .. })
    ));
    wait_for_pid_exit_id(captured_pid.load(Ordering::SeqCst) as u32);
}
#[test]
fn reader_error_between_ready_observation_and_handoff_wins() {
    let helper = compile_helper();
    let ready_line = b"READY 127.0.0.1:42123 spawn_count=1 map=handoff-race\n";

    for stream in ["stdout", "stderr"] {
        let (clock, _) = fake_clock();
        let shared = Arc::new(ReaderShared::new_with_clock(Arc::clone(&clock)));
        let child = launch_live_helper(&helper, None);
        let pid = child.id();
        let (stdout_sender, stdout_receiver) = std::sync::mpsc::channel();
        let (stderr_sender, stderr_receiver) = std::sync::mpsc::channel();
        let failure_shared = Arc::clone(&shared);
        let hooks = StartupHooks {
            // Startup has observed READY but has not reached its handoff check.
            // Let the reader publish its injected error before continuing.
            after_ready_observed: Some(Box::new(move || {
                if stream == "stdout" {
                    stdout_sender.send(()).expect("release stdout reader error");
                } else {
                    stderr_sender.send(()).expect("release stderr reader error");
                }
                wait_for_reader_error(&failure_shared, stream);
            })),
            ..StartupHooks::default()
        };
        let stdout: Box<dyn Read + Send> = if stream == "stdout" {
            Box::new(GateThenError::new(
                Some(ready_line),
                stdout_receiver,
                "handoff-window stdout failure",
            ))
        } else {
            Box::new(std::io::Cursor::new(ready_line.to_vec()))
        };
        let stderr: Box<dyn Read + Send> = if stream == "stderr" {
            Box::new(GateThenError::new(
                None,
                stderr_receiver,
                "handoff-window stderr failure",
            ))
        } else {
            Box::new(std::io::Cursor::new(Vec::<u8>::new()))
        };

        let result = injected_startup(
            child,
            Arc::clone(&shared),
            clock,
            Duration::from_secs(2),
            hooks,
            stdout,
            stderr,
        );
        match result {
            Err(LocalServerError::ReaderThreadFailed {
                stream: actual,
                detail,
            }) => {
                assert_eq!(actual, stream);
                assert!(detail.contains("handoff-window"));
            }
            Err(error) => panic!("reader error lost to another startup result: {error}"),
            Ok(_) => panic!("reader error between READY and handoff was accepted"),
        }
        wait_for_pid_exit_id(pid);
    }
}

#[test]
fn injected_reader_errors_drive_startup_and_check_alive() {
    let helper = compile_helper();
    let ready_line = b"READY 127.0.0.1:42123 spawn_count=1 map=injected\n";

    for stream in ["stdout", "stderr"] {
        let (clock, _) = fake_clock();
        let shared = Arc::new(ReaderShared::new_with_clock(Arc::clone(&clock)));
        let child = launch_live_helper(&helper, None);
        let pid = child.id();
        let (release_sender, release_receiver) = std::sync::mpsc::channel();
        let stdout: Box<dyn Read + Send> = if stream == "stdout" {
            Box::new(ImmediateReadError("synthetic stdout failure"))
        } else {
            Box::new(GateThenEof(release_receiver))
        };
        let stderr: Box<dyn Read + Send> = if stream == "stderr" {
            Box::new(ImmediateReadError("synthetic stderr failure"))
        } else {
            Box::new(std::io::Cursor::new(Vec::<u8>::new()))
        };
        let result = injected_startup(
            child,
            Arc::clone(&shared),
            clock,
            Duration::from_secs(2),
            StartupHooks::default(),
            stdout,
            stderr,
        );
        match result {
            Err(LocalServerError::ReaderThreadFailed {
                stream: actual,
                detail,
            }) => {
                assert_eq!(actual, stream);
                assert!(detail.contains("synthetic"), "unexpected detail: {detail}");
            }
            Err(error) => panic!("unexpected pre-READY reader error: {error}"),
            Ok(_) => panic!("pre-READY {stream} reader error was accepted"),
        }
        if stream == "stderr" {
            release_sender
                .send(())
                .expect("release blocked stdout reader");
            let deadline = Instant::now() + Duration::from_secs(2);
            while !shared.lock().stdout_done && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            assert!(
                shared.lock().stdout_done,
                "blocked stdout reader did not finish"
            );
        }
        wait_for_pid_exit_id(pid);
    }

    for stream in ["stdout", "stderr"] {
        let (clock, _) = fake_clock();
        let shared = Arc::new(ReaderShared::new_with_clock(Arc::clone(&clock)));
        let child = launch_live_helper(&helper, None);
        let pid = child.id();
        let (stdout_sender, stdout_receiver) = std::sync::mpsc::channel();
        let (stderr_sender, stderr_receiver) = std::sync::mpsc::channel();
        let failure_shared = Arc::clone(&shared);
        let hooks = StartupHooks {
            after_ready_observed: Some(Box::new(move || {
                if stream == "stdout" {
                    stdout_sender
                        .send(())
                        .expect("release post-READY stdout reader");
                } else {
                    stderr_sender
                        .send(())
                        .expect("release post-READY stderr reader");
                }
                wait_for_reader_error(&failure_shared, stream);
            })),
            ..StartupHooks::default()
        };
        let stdout: Box<dyn Read + Send> = if stream == "stdout" {
            Box::new(GateThenError::new(
                Some(ready_line),
                stdout_receiver,
                "synthetic stdout failure after READY",
            ))
        } else {
            Box::new(std::io::Cursor::new(ready_line.to_vec()))
        };
        let stderr: Box<dyn Read + Send> = if stream == "stderr" {
            Box::new(GateThenError::new(
                None,
                stderr_receiver,
                "synthetic stderr failure after READY",
            ))
        } else {
            Box::new(std::io::Cursor::new(Vec::<u8>::new()))
        };
        let result = injected_startup(
            child,
            Arc::clone(&shared),
            clock,
            Duration::from_secs(2),
            hooks,
            stdout,
            stderr,
        );
        match result {
            Err(LocalServerError::ReaderThreadFailed {
                stream: actual,
                detail,
            }) => {
                assert_eq!(actual, stream);
                assert!(detail.contains("synthetic"), "unexpected detail: {detail}");
            }
            Err(error) => panic!("unexpected post-READY reader error: {error}"),
            Ok(_) => panic!("post-READY {stream} reader error was accepted"),
        }
        wait_for_pid_exit_id(pid);
    }

    for stream in ["stdout", "stderr"] {
        let (clock, _) = fake_clock();
        let shared = Arc::new(ReaderShared::new_with_clock(Arc::clone(&clock)));
        let child = launch_live_helper(&helper, None);
        let pid = child.id();
        let (release_sender, release_receiver) = std::sync::mpsc::channel();
        let stdout: Box<dyn Read + Send> = if stream == "stdout" {
            Box::new(GateThenError::new(
                Some(ready_line),
                release_receiver,
                "synthetic stdout health failure",
            ))
        } else {
            Box::new(std::io::Cursor::new(ready_line.to_vec()))
        };
        let (stderr, stderr_release) = if stream == "stderr" {
            let (sender, receiver) = std::sync::mpsc::channel();
            (
                Box::new(GateThenError::new(
                    None,
                    receiver,
                    "synthetic stderr health failure",
                )) as Box<dyn Read + Send>,
                Some(sender),
            )
        } else {
            (
                Box::new(std::io::Cursor::new(Vec::<u8>::new())) as Box<dyn Read + Send>,
                None,
            )
        };
        let mut process = injected_startup(
            child,
            Arc::clone(&shared),
            clock,
            Duration::from_secs(2),
            StartupHooks::default(),
            stdout,
            stderr,
        )
        .expect("post-READY readers initially healthy");
        if stream == "stderr" {
            stderr_release
                .expect("stderr health release sender")
                .send(())
                .expect("release stderr health reader");
        } else {
            release_sender
                .send(())
                .expect("release stdout health reader");
        }
        wait_for_reader_error(&shared, stream);
        match process.check_alive() {
            Err(LocalServerError::ReaderThreadFailed {
                stream: actual,
                detail,
            }) => {
                assert_eq!(actual, stream);
                assert!(detail.contains("synthetic"), "unexpected detail: {detail}");
            }
            Err(error) => panic!("unexpected check_alive result: {error}"),
            Ok(()) => panic!("check_alive ignored {stream} I/O failure"),
        }
        wait_for_pid_exit_id(pid);
    }

    let (clock, _) = fake_clock();
    let shared = Arc::new(ReaderShared::new_with_clock(Arc::clone(&clock)));
    let child = launch_live_helper(&helper, None);
    let pid = child.id();
    let mut process = injected_startup(
        child,
        Arc::clone(&shared),
        clock,
        Duration::from_secs(2),
        StartupHooks::default(),
        std::io::Cursor::new(ready_line.to_vec()),
        std::io::Cursor::new(Vec::<u8>::new()),
    )
    .expect("normal post-READY EOF should not fail startup");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let state = shared.lock();
        let both_done = state.stdout_done && state.stderr_done;
        drop(state);
        if both_done || Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        process.check_alive().is_ok(),
        "normal EOF killed a live child"
    );
    process.shutdown(Duration::ZERO);
    wait_for_pid_exit_id(pid);
}

#[test]
fn reader_errors_include_delayed_stderr_and_bounded_pipe_wait() {
    let helper = compile_helper();

    let (clock, _) = fake_clock();
    let shared = Arc::new(ReaderShared::new_with_clock(Arc::clone(&clock)));
    let child = launch_live_helper(&helper, None);
    let pid = child.id();
    let (release_sender, release_receiver) = std::sync::mpsc::channel();
    let delayed_sender = release_sender.clone();
    let delayed_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(10));
        let _ = delayed_sender.send(());
    });
    let result = injected_startup(
        child,
        Arc::clone(&shared),
        clock,
        Duration::from_secs(2),
        StartupHooks::default(),
        ImmediateReadError("synthetic stdout failure"),
        GateThenBytesEof {
            gate: release_receiver,
            bytes: None,
            opened: false,
        },
    );
    let detail = match result {
        Err(LocalServerError::ReaderThreadFailed { stream, detail }) => {
            assert_eq!(stream, "stdout");
            detail
        }
        Err(error) => panic!("unexpected delayed-diagnostic result: {error}"),
        Ok(_) => panic!("stdout I/O error was accepted"),
    };
    assert!(
        detail.contains("delayed stderr diagnostic bytes"),
        "{detail}"
    );
    delayed_thread
        .join()
        .expect("delayed diagnostic signal thread");
    wait_for_pid_exit_id(pid);

    let (clock, _) = fake_clock();
    let shared = Arc::new(ReaderShared::new_with_clock(Arc::clone(&clock)));
    let child = launch_live_helper(&helper, None);
    let pid = child.id();
    let (release_sender, release_receiver) = std::sync::mpsc::channel();
    let started = Instant::now();
    let result = injected_startup(
        child,
        Arc::clone(&shared),
        clock,
        Duration::from_secs(2),
        StartupHooks::default(),
        ImmediateReadError("synthetic stdout failure with inherited pipe"),
        GateThenEof(release_receiver),
    );
    assert!(matches!(
        result,
        Err(LocalServerError::ReaderThreadFailed { .. })
    ));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "startup waited too long for descendant-held stderr pipe: {:?}",
        started.elapsed()
    );
    release_sender
        .send(())
        .expect("release descendant-like inherited pipe");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !shared.lock().stderr_done && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        shared.lock().stderr_done,
        "inherited pipe reader did not finish"
    );
    wait_for_pid_exit_id(pid);
}
#[test]
fn reader_state_signals_eof_and_errors() {
    struct Eof;
    impl std::io::Read for Eof {
        fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }
    struct ReadError;
    impl std::io::Read for ReadError {
        fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("synthetic read failure"))
        }
    }
    struct DelayedEof {
        receiver: std::sync::mpsc::Receiver<()>,
    }
    impl std::io::Read for DelayedEof {
        fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
            let _ = self.receiver.recv();
            Ok(0)
        }
    }

    let stdout_eof = Arc::new(ReaderShared::new());
    drain_stdout(Eof, Arc::clone(&stdout_eof));
    {
        let state = stdout_eof.lock();
        assert!(state.stdout_done);
        assert!(state.stdout_error.is_none());
        assert!(state.ready.is_none());
    }

    let stdout_error = Arc::new(ReaderShared::new());
    drain_stdout(ReadError, Arc::clone(&stdout_error));
    {
        let state = stdout_error.lock();
        assert!(state.stdout_done);
        assert_eq!(
            state.stdout_error.as_deref(),
            Some("synthetic read failure")
        );
    }

    let stderr_error = Arc::new(ReaderShared::new());
    drain_stderr(ReadError, Arc::clone(&stderr_error));
    wait_for_stderr_done(&stderr_error);
    assert!(tail_text(&stderr_error).contains("stderr reader error: synthetic read failure"));

    let (delayed_eof_sender, delayed_eof_receiver) = std::sync::mpsc::channel();
    let delayed_stderr = Arc::new(ReaderShared::new());
    let delayed_thread_shared = Arc::clone(&delayed_stderr);
    let delayed_thread = thread::spawn(move || {
        drain_stderr(
            DelayedEof {
                receiver: delayed_eof_receiver,
            },
            delayed_thread_shared,
        );
    });

    let timeout_started = Instant::now();
    wait_for_stderr_done(&delayed_stderr);
    let timeout_elapsed = timeout_started.elapsed();
    assert!(timeout_elapsed < Duration::from_millis(250));
    {
        let state = delayed_stderr.lock();
        assert!(
            !state.stderr_done,
            "delayed stderr EOF unexpectedly completed early"
        );
    }

    delayed_eof_sender
        .send(())
        .expect("delayed stderr EOF test sender should remain connected");
    wait_for_stderr_done(&delayed_stderr);
    {
        let state = delayed_stderr.lock();
        assert!(state.stderr_done);
    }
    delayed_thread
        .join()
        .expect("delayed stderr EOF thread should join");
}

#[test]
fn build_fallback_requires_a_verified_target_root_layout() {
    let target = target_helper_root().join("fresh-target");
    let client_name = if cfg!(windows) {
        "qf-client.exe"
    } else {
        "qf-client"
    };
    let client = |parts: &[&str]| {
        let mut path = target.clone();
        for part in parts {
            path.push(part);
        }
        path.join(client_name)
    };

    assert_eq!(
        client_target_dir_with(&client(&["debug"]), Some(target.as_os_str()), None),
        Some((target.clone(), false))
    );
    assert_eq!(
        client_target_dir_with(&client(&["release"]), Some(target.as_os_str()), None),
        Some((target.clone(), true))
    );
    assert_eq!(
        client_target_dir_with(&client(&["debug", "deps"]), Some(target.as_os_str()), None,),
        None
    );
    assert_eq!(
        client_target_dir_with(&client(&["bin"]), Some(target.as_os_str()), None),
        None
    );
}

#[test]
fn build_context_verifies_root_profile_and_triple_precedence() {
    assert!(!looks_like_target_triple("slot-1"));
    assert!(!looks_like_target_triple("fresh-target"));
    assert!(looks_like_target_triple("x86_64-pc-windows-msvc"));
    let root = target_helper_root().join(format!("build-context-{}", std::process::id()));
    let client_name = if cfg!(windows) {
        "qf-client.exe"
    } else {
        "qf-client"
    };
    let native_root = root.join("native target with spaces");
    let native = native_root.join("debug").join(client_name);
    let native_context = resolve_server_build_context_with(
        &native,
        &root,
        None,
        Some(native_root.as_os_str()),
        None,
        &CargoBuildConfiguration::default(),
    )
    .expect("native context")
    .expect("native recognized");
    assert_eq!(native_context.target_dir, native_root);
    assert_eq!(native_context.profile, ServerBuildProfile::Debug);
    assert_eq!(native_context.target_triple, None);

    let slot_root = root.join("slot-1");
    let slot_client = slot_root.join("debug").join(client_name);
    let slot_context = resolve_server_build_context_with(
        &slot_client,
        &root,
        None,
        Some(slot_root.as_os_str()),
        None,
        &CargoBuildConfiguration {
            target_dir: Some(root.join("ignored-config-target")),
            target_dir_base: None,
            target_triple: None,
        },
    )
    .expect("hyphenated target root is native")
    .expect("matching CARGO_TARGET_DIR is verified");
    assert_eq!(slot_context.target_dir, slot_root);
    assert_eq!(slot_context.target_triple, None);

    let triple_name = "x86_64-pc-windows-msvc";
    let triple_root = root.join("custom target");
    let triple = triple_root
        .join(triple_name)
        .join("release")
        .join(client_name);
    let triple_context = resolve_server_build_context_with(
        &triple,
        &root,
        Some(OsStr::new(triple_name)),
        Some(triple_root.as_os_str()),
        None,
        &CargoBuildConfiguration::default(),
    )
    .expect("triple context")
    .expect("triple recognized");
    assert_eq!(triple_context.target_dir, triple_root);
    assert_eq!(triple_context.profile, ServerBuildProfile::Release);
    assert_eq!(triple_context.target_triple.as_deref(), Some(triple_name));

    let conflicting_root = root.join("unrelated-target");
    let conflicting = resolve_server_build_context_with(
        &native,
        &root,
        None,
        Some(conflicting_root.as_os_str()),
        None,
        &CargoBuildConfiguration::default(),
    );
    assert!(matches!(
        conflicting,
        Err(LocalServerError::ServerBuildContextAmbiguous { .. })
    ));

    let ambiguous = root
        .join("target")
        .join("fresh-target")
        .join("debug")
        .join(client_name);
    let ambiguous_result = resolve_server_build_context_with(
        &ambiguous,
        &root,
        None,
        None,
        None,
        &CargoBuildConfiguration::default(),
    );
    assert!(matches!(
        ambiguous_result,
        Err(LocalServerError::ServerBuildContextAmbiguous { .. })
    ));

    let config_root = root.join("configured target with spaces");
    let config = CargoBuildConfiguration {
        target_dir: Some(config_root.clone()),
        target_dir_base: None,
        target_triple: Some("aarch64-unknown-linux-gnu".to_owned()),
    };
    let effective_target = "riscv64gc-unknown-linux-gnu";
    let configured = config_root
        .join(effective_target)
        .join("debug")
        .join(client_name);
    let configured_context = resolve_server_build_context_with(
        &configured,
        &root,
        None,
        None,
        Some(OsStr::new(effective_target)),
        &config,
    )
    .expect("configured context")
    .expect("configured recognized");
    let explicit_target = "x86_64-pc-windows-msvc";
    let explicit_client = config_root
        .join(explicit_target)
        .join("debug")
        .join(client_name);
    let explicit_context = resolve_server_build_context_with(
        &explicit_client,
        &root,
        Some(OsStr::new(explicit_target)),
        None,
        Some(OsStr::new(effective_target)),
        &config,
    )
    .expect("explicit target context")
    .expect("explicit target recognized");
    assert_eq!(
        explicit_context.target_triple.as_deref(),
        Some(explicit_target)
    );
    assert_eq!(
        configured_context.target_triple.as_deref(),
        Some(effective_target)
    );
    assert_eq!(
        configured_context.output_path(server_name()),
        config_root
            .join(effective_target)
            .join("debug")
            .join(server_name())
    );
}
#[test]
fn cargo_configuration_precedence_matches_the_build_invocation_context() {
    let root = PathBuf::from("virtual cargo invocation").join("workspace");
    let ancestor = root.parent().expect("ancestor");
    let cargo_home = PathBuf::from("virtual cargo home").join(".cargo");
    let client_name = if cfg!(windows) {
        "qf-client.exe"
    } else {
        "qf-client"
    };
    let legacy_target = "x86_64-pc-windows-msvc";
    let env_target = "riscv64gc-unknown-linux-gnu";
    let files = std::collections::HashMap::from([
            (
                root.join(".cargo").join("config"),
                "[build]\ntarget = 'x86_64-pc-windows-msvc'\ntarget-dir = 'legacy output with spaces'\n".to_owned(),
            ),
            (
                root.join(".cargo").join("config.toml"),
                "[build]\ntarget = 'aarch64-unknown-linux-gnu'\ntarget-dir = 'ignored toml output'\n".to_owned(),
            ),
            (
                ancestor.join(".cargo").join("config"),
                "[build]\ntarget = 'aarch64-unknown-linux-gnu'\n".to_owned(),
            ),
            (
                cargo_home.join("config.toml"),
                "[build]\ntarget = 'wasm32-wasip1'\ntarget-dir = 'cargo-home output with spaces'\n".to_owned(),
            ),
        ]);
    let target_root = root.join("legacy output with spaces");
    let client = target_root
        .join(legacy_target)
        .join("debug")
        .join(client_name);
    let mut read_paths = Vec::new();
    let mut reader = |path: &Path| {
        read_paths.push(path.to_path_buf());
        files.get(path).cloned()
    };
    let mut verifies_target = |name: &str| {
        matches!(
            name,
            "x86_64-pc-windows-msvc"
                | "aarch64-unknown-linux-gnu"
                | "riscv64gc-unknown-linux-gnu"
                | "wasm32-wasip1"
        )
    };
    let effective = resolve_server_build_context_with_config_reader(
        ServerBuildContextConfigInputs {
            current_exe: &client,
            invocation_root: &root,
            explicit_target: None,
            cargo_target_dir: None,
            cargo_build_target: None,
            cargo_home: Some(&cargo_home),
        },
        &mut reader,
        &mut verifies_target,
    )
    .expect("effective Cargo config")
    .expect("client output recognized");
    assert_eq!(effective.target_dir, target_root);
    drop(reader);
    assert_eq!(effective.target_triple.as_deref(), Some(legacy_target));
    assert_eq!(
        read_paths.first(),
        Some(&root.join(".cargo").join("config")),
        "config without an extension wins at the invocation root"
    );

    let env_target_dir_value = PathBuf::from("environment target root with spaces");
    let env_target_root = root.join(&env_target_dir_value);
    let env_client = env_target_root
        .join(env_target)
        .join("debug")
        .join(client_name);
    let env_context = resolve_server_build_context_with_config_reader(
        ServerBuildContextConfigInputs {
            current_exe: &env_client,
            invocation_root: &root,
            explicit_target: None,
            cargo_target_dir: Some(env_target_dir_value.as_os_str()),
            cargo_build_target: Some(OsStr::new(env_target)),
            cargo_home: Some(&cargo_home),
        },
        |path| files.get(path).cloned(),
        &mut verifies_target,
    )
    .expect("Cargo environment overrides")
    .expect("overridden layout recognized");
    assert_eq!(env_context.target_dir, env_target_root);
    assert_eq!(env_context.target_triple.as_deref(), Some(env_target));

    let ancestor_root = ancestor.join("separate workspace");
    let ancestor_target_dir = cargo_home
        .parent()
        .expect("Cargo home parent")
        .join("cargo-home output with spaces");
    let ancestor_client = ancestor_target_dir
        .join("aarch64-unknown-linux-gnu")
        .join("debug")
        .join(client_name);
    let ancestor_context = resolve_server_build_context_with_config_reader(
        ServerBuildContextConfigInputs {
            current_exe: &ancestor_client,
            invocation_root: &ancestor_root,
            explicit_target: None,
            cargo_target_dir: None,
            cargo_build_target: None,
            cargo_home: Some(&cargo_home),
        },
        |path| files.get(path).cloned(),
        &mut verifies_target,
    )
    .expect("ancestor Cargo config")
    .expect("ancestor target layout recognized");
    assert_eq!(
        ancestor_context.target_triple.as_deref(),
        Some("aarch64-unknown-linux-gnu")
    );
    let home_base = cargo_home.parent().expect("Cargo home parent");
    let home_target_dir = home_base.join("cargo-home output with spaces");
    let home_client = home_target_dir
        .join("wasm32-wasip1")
        .join("debug")
        .join(client_name);
    let home_only = resolve_server_build_context_with_config_reader(
        ServerBuildContextConfigInputs {
            current_exe: &home_client,
            invocation_root: &PathBuf::from("independent invocation root").join("workspace"),
            explicit_target: None,
            cargo_target_dir: None,
            cargo_build_target: None,
            cargo_home: Some(&cargo_home),
        },
        |path| files.get(path).cloned(),
        &mut verifies_target,
    )
    .expect("Cargo-home config path resolution")
    .expect("Cargo-home target layout recognized");
    assert_eq!(home_only.target_dir, home_target_dir);
    assert_eq!(home_only.target_triple.as_deref(), Some("wasm32-wasip1"));
    let native_root = PathBuf::from("separate invocation root").join("workspace");
    let native_target_dir = native_root.join("native output with spaces");
    let native_client = native_target_dir.join("debug").join(client_name);
    let native_config_path = native_root.join(".cargo").join("config.toml");
    let native_config = std::collections::HashMap::from([(
        native_config_path,
        "[build]\ntarget-dir = 'native output with spaces'\n".to_owned(),
    )]);
    let native = resolve_server_build_context_with_config_reader(
        ServerBuildContextConfigInputs {
            current_exe: &native_client,
            invocation_root: &native_root,
            explicit_target: None,
            cargo_target_dir: None,
            cargo_build_target: None,
            cargo_home: None,
        },
        |path| native_config.get(path).cloned(),
        &mut verifies_target,
    )
    .expect("native Cargo layout")
    .expect("native layout recognized");
    assert_eq!(native.target_dir, native_target_dir);
    assert_eq!(native.target_triple, None);
    assert_eq!(
        native.output_path(server_name()),
        native_target_dir.join("debug").join(server_name())
    );
}
#[test]
fn build_command_preserves_target_profile_root_and_windows_flag() {
    let workspace = target_helper_root().join("workspace with spaces");
    let context = ServerBuildContext {
        target_dir: workspace.join("custom target dir"),
        profile: ServerBuildProfile::Release,
        target_triple: Some("x86_64-pc-windows-msvc".to_owned()),
    };
    let command = server_build_command(&context, &workspace);
    assert_eq!(command.get_current_dir(), Some(workspace.as_path()));
    let args: Vec<String> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(args[0], "build");
    let manifest_index = args
        .iter()
        .position(|arg| arg == "--manifest-path")
        .expect("manifest argument");
    assert_eq!(
        args[manifest_index + 1],
        workspace.join("Cargo.toml").to_string_lossy().into_owned()
    );
    let target_index = args
        .iter()
        .position(|arg| arg == "--target")
        .expect("target argument");
    assert_eq!(args[target_index + 1], "x86_64-pc-windows-msvc");
    assert!(args.iter().any(|arg| arg == "--release"));
    assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
    assert_eq!(
        context.output_path(server_name()),
        context
            .target_dir
            .join("x86_64-pc-windows-msvc")
            .join("release")
            .join(server_name())
    );
}

#[test]
fn injected_fallback_builds_missing_or_old_sibling_without_spawn() {
    let root = target_helper_root().join(format!("injected-fallback-{}", std::process::id()));
    fs::create_dir_all(&root).expect("create injected fallback root");
    let client = root.join("debug").join(if cfg!(windows) {
        "qf-client.exe"
    } else {
        "qf-client"
    });
    fs::create_dir_all(client.parent().unwrap()).expect("create client parent");
    let sibling = client.parent().unwrap().join(server_name());
    let built = root.join("built-server").join(server_name());

    fs::write(&client, b"client").expect("write client");
    let mut build_calls = 0;
    let result = resolve_server_binary_with_fallback_impl(
        None,
        None,
        Some(&client),
        Some(OsStr::new("")),
        |_client, _workspace| {
            Ok(Some(ServerBuildContext {
                target_dir: root.join("target"),
                profile: ServerBuildProfile::Debug,
                target_triple: None,
            }))
        },
        |_context, _workspace| {
            build_calls += 1;
            Ok(built.clone())
        },
    )
    .expect("missing sibling fallback");
    assert_eq!(result.executable, built);
    assert!(result.built_on_demand);
    assert_eq!(build_calls, 1);

    fs::write(&sibling, b"old server").expect("write old sibling");
    thread::sleep(Duration::from_millis(20));
    fs::write(&client, b"newer client").expect("rewrite newer client");
    build_calls = 0;
    let result = resolve_server_binary_with_fallback_impl(
        None,
        None,
        Some(&client),
        Some(OsStr::new("")),
        |_client, _workspace| {
            Ok(Some(ServerBuildContext {
                target_dir: root.join("target"),
                profile: ServerBuildProfile::Debug,
                target_triple: None,
            }))
        },
        |_context, _workspace| {
            build_calls += 1;
            Ok(built.clone())
        },
    )
    .expect("old sibling fallback");
    assert_eq!(result.executable, built);
    assert!(result.built_on_demand);
    assert_eq!(build_calls, 1);

    let explicit = root.join("explicit-server");
    fs::write(&explicit, b"explicit").expect("write explicit server");
    build_calls = 0;
    let result = resolve_server_binary_with_fallback_impl(
        Some(&explicit),
        Some(root.join("env-server").as_os_str()),
        Some(&client),
        Some(OsStr::new("")),
        |_client, _workspace| panic!("explicit override must not resolve build context"),
        |_context, _workspace| {
            build_calls += 1;
            Ok(built.clone())
        },
    )
    .expect("explicit override");
    assert_eq!(result.executable, explicit);
    assert!(!result.built_on_demand);
    assert_eq!(build_calls, 0);

    let installed_dir = root.join("installed");
    let installed_client = installed_dir.join("debug").join(if cfg!(windows) {
        "qf-client.exe"
    } else {
        "qf-client"
    });
    fs::create_dir_all(installed_client.parent().unwrap()).expect("create installed client");
    fs::write(&installed_client, b"installed client").expect("write installed client");
    let path_dir = root.join("path-server");
    fs::create_dir_all(&path_dir).expect("create PATH server directory");
    let path_server = path_dir.join(server_name());
    fs::write(&path_server, b"PATH server").expect("write PATH server");
    let path_value = std::env::join_paths([path_dir.as_path()]).expect("build PATH value");
    let result = resolve_server_binary_with_fallback_impl(
        None,
        None,
        Some(&installed_client),
        Some(path_value.as_os_str()),
        |_client, _workspace| Err(ambiguous_build_context("installed client layout")),
        |_context, _workspace| panic!("unverified installed client must not build"),
    )
    .expect("installed client should retain PATH fallback");
    assert_eq!(result.executable, path_server);
    assert!(!result.built_on_demand);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn cancelling_slow_supervised_build_kills_and_reaps_owned_child() {
    let helper = compile_helper();
    let evidence = helper.dir.join("slow-build-pid.txt");
    let child = Command::new(&helper.binary)
        .arg("timeout")
        .arg("--entry")
        .arg(&evidence)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start injected slow build child");
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::clone(&cancelled);
    let child = OwnedProcessChild {
        child,
        process: None,
    };
    let worker = thread::spawn(move || supervise_server_build_child(child, &worker_cancelled));

    let deadline = Instant::now() + Duration::from_secs(3);
    while !evidence.is_file() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        evidence.is_file(),
        "slow build helper did not record its PID"
    );
    let pid = read_pid(&evidence);
    let cancelled_at = Instant::now();
    cancelled.store(true, Ordering::Release);
    let result = worker.join().expect("build supervisor thread");
    assert!(
        matches!(&result, Err(LocalServerError::StartupCancelled { .. })),
        "unexpected cancellation result"
    );
    assert!(cancelled_at.elapsed() < Duration::from_secs(1));
    wait_for_pid_exit_id(pid);
}
#[test]
fn injected_build_failure_is_explicit() {
    let root = target_helper_root().join(format!("injected-build-failure-{}", std::process::id()));
    fs::create_dir_all(&root).expect("create build-failure root");
    let client = root.join("debug").join(if cfg!(windows) {
        "qf-client.exe"
    } else {
        "qf-client"
    });
    fs::create_dir_all(client.parent().unwrap()).expect("create client parent");
    fs::write(&client, b"client").expect("write client");

    let result = resolve_server_binary_with_fallback_impl(
        None,
        None,
        Some(&client),
        Some(OsStr::new("")),
        |_client, _workspace| {
            Ok(Some(ServerBuildContext {
                target_dir: root.join("target"),
                profile: ServerBuildProfile::Debug,
                target_triple: None,
            }))
        },
        |_context, _workspace| {
            Err(LocalServerError::ServerBuildFailed {
                detail: "mocked cargo failure".to_owned(),
            })
        },
    );
    assert!(
        matches!(result, Err(LocalServerError::ServerBuildFailed { detail }) if detail.contains("mocked cargo failure"))
    );
    let _ = fs::remove_dir_all(root);
}
#[test]
fn invalid_overrides_never_enter_development_build_fallback() {
    let client = target_helper_root()
        .join("override-fallback-test")
        .join("debug")
        .join(if cfg!(windows) {
            "qf-client.exe"
        } else {
            "qf-client"
        });
    let missing_explicit = client.parent().unwrap().join("missing-explicit");
    let missing_env = client.parent().unwrap().join("missing-env");

    assert!(matches!(
        resolve_server_binary_with_fallback(
            Some(&missing_explicit),
            None,
            Some(&client),
            Some(OsStr::new("")),
        ),
        Err(LocalServerError::ExplicitBinaryNotFile { path, .. }) if path == missing_explicit
    ));
    assert!(matches!(
        resolve_server_binary_with_fallback(
            None,
            Some(missing_env.as_os_str()),
            Some(&client),
            Some(OsStr::new("")),
        ),
        Err(LocalServerError::EnvironmentBinaryNotFile { path, .. }) if path == missing_env
    ));
}

#[test]
fn resolver_exact_precedence_and_rejections() {
    let root = target_helper_root().join(format!("resolver-{}", std::process::id()));
    fs::create_dir_all(&root).expect("create resolver root");

    let explicit = root.join("explicit");
    let env = root.join("env");
    let sibling_dir = root.join("sibling");
    let path_dir = root.join("path");
    let path_dir_second = root.join("path-second");
    fs::create_dir_all(&sibling_dir).expect("create sibling resolver directory");
    fs::create_dir_all(&path_dir).expect("create first PATH resolver directory");
    fs::create_dir_all(&path_dir_second).expect("create second PATH resolver directory");
    fs::write(&explicit, b"not executed").expect("write explicit resolver file");
    fs::write(&env, b"not executed").expect("write environment resolver file");
    let sibling = sibling_dir.join(server_name());
    let path_binary = path_dir.join(server_name());
    let second_path_binary = path_dir_second.join(server_name());
    fs::write(&sibling, b"not executed").expect("write sibling resolver file");
    fs::write(&path_binary, b"not executed").expect("write first PATH resolver file");
    fs::write(&second_path_binary, b"not executed").expect("write second PATH resolver file");

    let sibling_exe = sibling_dir.join("host-executable");
    let path_value = std::env::join_paths([path_dir.as_path(), path_dir_second.as_path()])
        .expect("build ordered PATH value");

    assert_eq!(
        resolve_server_binary_with(
            Some(&explicit),
            Some(env.as_os_str()),
            Some(&sibling_exe),
            Some(path_value.as_os_str()),
        ),
        Ok(explicit.clone())
    );
    assert_eq!(
        resolve_server_binary_with(
            None,
            Some(env.as_os_str()),
            Some(&sibling_exe),
            Some(path_value.as_os_str()),
        ),
        Ok(env.clone())
    );

    let missing_explicit = root.join("missing-explicit");
    assert_eq!(
        resolve_server_binary_with(
            Some(&missing_explicit),
            Some(env.as_os_str()),
            Some(&sibling_exe),
            Some(path_value.as_os_str()),
        ),
        Err(LocalServerError::ExplicitBinaryNotFile {
            path: missing_explicit.clone(),
            detail: file_metadata_error(&missing_explicit),
        })
    );
    let missing_env = root.join("missing-env");
    assert_eq!(
        resolve_server_binary_with(
            None,
            Some(missing_env.as_os_str()),
            Some(&sibling_exe),
            Some(path_value.as_os_str()),
        ),
        Err(LocalServerError::EnvironmentBinaryNotFile {
            path: missing_env.clone(),
            detail: file_metadata_error(&missing_env),
        })
    );

    assert_eq!(
        resolve_server_binary_with(
            None,
            Some(OsStr::new("")),
            Some(&sibling_exe),
            Some(path_value.as_os_str()),
        ),
        Ok(sibling.clone())
    );

    fs::remove_file(&sibling).expect("remove sibling for fallback");
    assert_eq!(
        resolve_server_binary_with(None, None, Some(&sibling_exe), Some(path_value.as_os_str()),),
        Ok(path_binary.clone())
    );

    fs::remove_file(&path_binary).expect("remove first ordered candidate");
    assert_eq!(
        resolve_server_binary_with(None, None, Some(&sibling_exe), Some(path_value.as_os_str()),),
        Ok(second_path_binary.clone())
    );

    fs::remove_file(&second_path_binary).expect("remove final candidate");
    assert_eq!(
        resolve_server_binary_with(None, None, Some(&sibling_exe), Some(path_value.as_os_str()),),
        Err(LocalServerError::BinaryNotFound {
            server_name: server_name().to_owned(),
            searched: vec![
                sibling_dir.join(server_name()),
                path_binary.clone(),
                second_path_binary.clone()
            ],
        })
    );

    let _ = fs::remove_dir_all(root);
}
#[test]
fn spawn_forwards_contract_and_ready_handshake() {
    let helper = compile_helper();
    let evidence = helper.dir.join("args.txt");
    let mut config = helper_config(&helper, "ready", Some(&evidence), Duration::from_secs(2));
    config.game_dirs = vec![helper.dir.join("dir one"), helper.dir.join("dir two")];
    config.gametype = GametypeKind::Freeplay;
    config.bots = 63;
    config.start_match = true;

    let mut process = LocalServerProcess::spawn(&config).expect("helper READY handshake");
    assert_eq!(process.ready_info().spawn_count, Some(2));
    assert_eq!(process.ready_info().map_name.as_deref(), Some("wbomb1"));
    assert_eq!(process.server_addr(), "127.0.0.1:42123".parse().unwrap());

    let evidence_text = fs::read_to_string(&evidence).expect("helper argument evidence");
    let args: Vec<String> = evidence_text
        .lines()
        .filter_map(|line| line.strip_prefix("ARG=").map(str::to_owned))
        .collect();
    let dir_one = helper.dir.join("dir one");
    let dir_two = helper.dir.join("dir two");
    let evidence_arg = evidence.to_string_lossy().into_owned();
    assert_eq!(
        args,
        vec![
            args[0].clone(),
            "ready".to_owned(),
            "--bind".to_owned(),
            "127.0.0.1:0".to_owned(),
            "--no-pure".to_owned(),
            "--no-http-content".to_owned(),
            "--exit-on-disconnect".to_owned(),
            "--gametype".to_owned(),
            "freeplay".to_owned(),
            "--entry".to_owned(),
            evidence_arg,
            "--game-dir".to_owned(),
            dir_one.to_string_lossy().into_owned(),
            "--game-dir".to_owned(),
            dir_two.to_string_lossy().into_owned(),
            "--bots".to_owned(),
            "63".to_owned(),
            "--start-match".to_owned(),
        ]
    );
    assert_eq!(args[0], helper.binary.to_string_lossy().into_owned());
    process.shutdown(Duration::from_secs(1));
}
#[test]
fn optional_flags_absent_when_not_configured() {
    let helper = compile_helper();
    let mut config = helper_config(&helper, "no-optionals", None, Duration::from_secs(2));
    config.entry = None;
    config.game_dirs.clear();
    config.bots = 0;
    config.start_match = false;

    let mut process = LocalServerProcess::spawn(&config).expect("no-optionals helper READY");
    assert_eq!(
        process.ready_info().map_name.as_deref(),
        Some("nooptionals")
    );
    process.shutdown(Duration::from_millis(500));
}

#[test]
fn early_exit_and_timeout_capture_bounded_stderr_and_reap() {
    let helper = compile_helper();
    let early = helper_config(&helper, "early", None, Duration::from_secs(2));
    match LocalServerProcess::spawn(&early) {
        Err(LocalServerError::StartupFailed {
            exit_code,
            stderr_tail,
        }) => {
            assert_eq!(exit_code, Some(23));
            assert!(stderr_tail.contains("early boom"));
        }
        Err(LocalServerError::ReaderThreadFailed { stream, detail }) => {
            assert_eq!(stream, "stdout");
            assert!(detail.contains("EOF") || detail.contains("stdout reader error"));
            assert!(detail.contains("stderr: early boom on stderr"));
        }
        Err(error) => panic!("unexpected early-exit error: {error}"),
        Ok(_) => panic!("early helper unexpectedly spawned successfully"),
    }

    let pid_evidence = helper.dir.join("timeout.pid");
    let timeout = helper_config(
        &helper,
        "timeout",
        Some(&pid_evidence),
        Duration::from_millis(1000),
    );
    let evidence_ready = pid_evidence.clone();
    let hooks = StartupHooks {
        after_readers_started: Some(Box::new(move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !evidence_ready.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
        })),
        ..StartupHooks::default()
    };
    match LocalServerProcess::spawn_with_clock(&timeout, system_startup_clock(), hooks) {
        Err(LocalServerError::StartupTimeout { stderr_tail }) => {
            assert!(
                stderr_tail.contains("timeout child stderr tail"),
                "timeout stderr_tail lacked the helper diagnostic: {stderr_tail:?}"
            );
        }
        Err(error) => panic!("unexpected timeout error: {error}"),
        Ok(_) => panic!("timeout helper unexpectedly spawned successfully"),
    }
    wait_for_pid_exit(&pid_evidence);
}

#[test]
fn real_child_timeout_has_an_external_wall_clock_bound() {
    let helper = compile_helper();
    let config = helper_config(&helper, "timeout", None, Duration::from_millis(250));
    let captured_pid = Arc::new(AtomicU64::new(0));
    let pid_slot = Arc::clone(&captured_pid);
    let (sender, receiver) = std::sync::mpsc::channel();
    let worker_config = config.clone();
    let worker = thread::spawn(move || {
        let hooks = StartupHooks {
            after_child_spawn_before_readers: Some(Box::new(move |pid| {
                pid_slot.store(u64::from(pid), Ordering::SeqCst);
            })),
            ..StartupHooks::default()
        };
        let result =
            LocalServerProcess::spawn_with_clock(&worker_config, system_startup_clock(), hooks);
        let _ = sender.send(result);
    });

    let wall_started = Instant::now();
    let bounded_result = receiver.recv_timeout(Duration::from_secs(5));
    let result = match bounded_result {
        Ok(result) => result,
        Err(error) => {
            let pid = captured_pid.load(Ordering::SeqCst) as u32;
            if pid != 0 {
                force_kill_pid(pid);
                let _ = receiver.recv_timeout(Duration::from_secs(2));
            }
            panic!("real-child startup timeout exceeded its external wall-clock bound: {error}");
        }
    };
    assert!(wall_started.elapsed() < Duration::from_secs(5));
    worker.join().expect("bounded startup worker should finish");
    assert!(
        matches!(result, Err(LocalServerError::StartupTimeout { .. })),
        "real child did not time out as expected"
    );
    wait_for_pid_exit_id(captured_pid.load(Ordering::SeqCst) as u32);
}
#[test]
fn ready_then_exit_is_observable_as_either_startup_or_crash() {
    let helper = compile_helper();
    let evidence = helper.dir.join("ready-exit.pid");
    let config = helper_config(
        &helper,
        "ready-then-exit",
        Some(&evidence),
        Duration::from_secs(2),
    );

    match LocalServerProcess::spawn(&config) {
        Err(LocalServerError::StartupFailed { exit_code, .. }) => {
            assert_eq!(exit_code, Some(29));
        }
        Ok(mut process) => {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match process.check_alive() {
                    Err(LocalServerError::Crashed { exit_code, .. }) => {
                        assert_eq!(exit_code, Some(29));
                        break;
                    }
                    Ok(()) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                    Ok(()) => panic!("ready-then-exit helper remained alive"),
                    Err(error) => panic!("unexpected ready-then-exit check: {error}"),
                }
            }
        }
        Err(error) => panic!("unexpected READY-race error: {error}"),
    }
    wait_for_pid_exit(&evidence);
}
#[test]
fn post_ready_crash_is_reported_by_check_alive() {
    let helper = compile_helper();
    let evidence = helper.dir.join("crash.pid");
    let config = helper_config(&helper, "crash", Some(&evidence), Duration::from_secs(2));
    let mut process = LocalServerProcess::spawn(&config).expect("crash helper READY");

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match process.check_alive() {
            Ok(()) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            Err(LocalServerError::Crashed {
                exit_code,
                stderr_tail,
            }) => {
                assert_eq!(exit_code, Some(42));
                assert!(stderr_tail.contains("post-ready crash diagnostic 42"));
                break;
            }
            Ok(()) => panic!("crash helper remained alive"),
            Err(error) => panic!("unexpected crash error: {error}"),
        }
    }
    wait_for_pid_exit(&evidence);
}

struct FakeCleanupOps {
    statuses: std::collections::VecDeque<bool>,
    fail_status_call: Option<usize>,
    kill_fails: bool,
    try_wait_calls: usize,
    kill_calls: usize,
}

impl ChildCleanupOps for FakeCleanupOps {
    fn try_wait_exited(&mut self) -> std::io::Result<bool> {
        self.try_wait_calls += 1;
        if self.fail_status_call == Some(self.try_wait_calls) {
            return Err(std::io::Error::other("synthetic status failure"));
        }
        Ok(self.statuses.pop_front().unwrap_or(false))
    }

    fn kill(&mut self) -> std::io::Result<()> {
        self.kill_calls += 1;
        if self.kill_fails {
            Err(std::io::Error::other("synthetic kill failure"))
        } else {
            Ok(())
        }
    }
}

#[test]
fn failed_kill_is_verified_without_blocking_wait() {
    let mut still_running = FakeCleanupOps {
        statuses: [false, false].into_iter().collect(),
        fail_status_call: None,
        kill_fails: true,
        try_wait_calls: 0,
        kill_calls: 0,
    };
    let started = Instant::now();
    let error = reap_child_with(&mut still_running, Duration::ZERO)
        .expect_err("failed kill of a running child must be surfaced");
    assert!(error.contains("synthetic kill failure"));
    assert!(error.contains("still running"));
    assert_eq!(still_running.try_wait_calls, 2);
    assert_eq!(still_running.kill_calls, 1);
    assert!(started.elapsed() < Duration::from_millis(100));

    let mut exited_during_kill = FakeCleanupOps {
        statuses: [false, true].into_iter().collect(),
        fail_status_call: None,
        kill_fails: true,
        try_wait_calls: 0,
        kill_calls: 0,
    };
    assert!(reap_child_with(&mut exited_during_kill, Duration::ZERO).is_ok());
    assert_eq!(exited_during_kill.try_wait_calls, 2);
    assert_eq!(exited_during_kill.kill_calls, 1);
}

#[test]
fn successful_kill_uses_bounded_nonblocking_reap_polling() {
    let mut child = FakeCleanupOps {
        statuses: [false, true].into_iter().collect(),
        fail_status_call: None,
        kill_fails: false,
        try_wait_calls: 0,
        kill_calls: 0,
    };
    assert!(reap_child_with(&mut child, Duration::from_millis(100)).is_ok());
    assert_eq!(child.try_wait_calls, 2);
    assert_eq!(child.kill_calls, 1);
}

#[test]
fn shutdown_drop_and_unwind_reap_helper_children() {
    let helper = compile_helper();

    let shutdown_evidence = helper.dir.join("shutdown.pid");
    let shutdown = helper_config(
        &helper,
        "shutdown",
        Some(&shutdown_evidence),
        Duration::from_secs(2),
    );
    let mut process = LocalServerProcess::spawn(&shutdown).expect("shutdown helper READY");
    process.shutdown(Duration::from_millis(500));
    wait_for_pid_exit(&shutdown_evidence);

    let drop_evidence = helper.dir.join("drop.pid");
    let drop_config = helper_config(
        &helper,
        "ready-stay",
        Some(&drop_evidence),
        Duration::from_secs(2),
    );
    {
        let _process = LocalServerProcess::spawn(&drop_config).expect("drop helper READY");
    }
    wait_for_pid_exit(&drop_evidence);

    let unwind_evidence = helper.dir.join("unwind.pid");
    let unwind_config = helper_config(
        &helper,
        "ready-stay",
        Some(&unwind_evidence),
        Duration::from_secs(2),
    );
    let unwound = std::panic::catch_unwind(|| {
        let _process = LocalServerProcess::spawn(&unwind_config).expect("unwind helper READY");
        panic!("test unwind");
    });
    assert!(unwound.is_err());
    wait_for_pid_exit(&unwind_evidence);
}

#[test]
fn flood_drains_both_pipes_before_and_after_ready() {
    let helper = compile_helper();
    let evidence = helper.dir.join("flood.pid");
    let config = helper_config(
        &helper,
        "flood-ready",
        Some(&evidence),
        Duration::from_secs(3),
    );
    let mut process = LocalServerProcess::spawn(&config).expect("flood helper handshake");
    assert_eq!(process.ready_info().spawn_count, Some(3));
    assert_eq!(process.ready_info().map_name.as_deref(), Some("floodmap"));

    let marker_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(text) = fs::read_to_string(&evidence)
            && text.contains("POST_READY_COMPLETE")
        {
            break;
        }
        assert!(
            Instant::now() < marker_deadline,
            "post-ready flood marker was not observed"
        );
        thread::sleep(Duration::from_millis(10));
    }

    assert!(
        process.check_alive().is_ok(),
        "flood helper exited after READY unexpectedly"
    );
    let bounded_tail = tail_text(&process.reader_shared);
    assert!(bounded_tail.len() <= STDERR_TAIL_BYTES);
    process.shutdown(Duration::from_millis(500));
    wait_for_pid_exit(&evidence);
}
