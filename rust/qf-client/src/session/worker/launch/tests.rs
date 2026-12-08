use super::*;

#[test]
fn late_success_after_cancellation_runs_cleanup() {
    let cancelled = AtomicBool::new(true);
    let cleaned = std::sync::atomic::AtomicBool::new(false);
    let result = discard_late_result(Ok(7), &cancelled, |value| {
        assert_eq!(value, 7);
        cleaned.store(true, Ordering::Release);
    });
    assert_eq!(result.unwrap_err(), "startup cancelled");
    assert!(cleaned.load(Ordering::Acquire));
}

#[test]
fn launch_task_returns_without_waiting_for_slow_work() {
    let cancelled = Arc::new(AtomicBool::new(false));
    let (result_tx, result_rx) = mpsc::sync_channel(1);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let worker = spawn_supervised_task(
        "test-slow-launch",
        Arc::clone(&cancelled),
        result_tx,
        move |_| {
            let _ = started_tx.send(());
            release_rx.recv().unwrap();
            Ok(17_u8)
        },
        |_| {},
    )
    .unwrap();
    started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(matches!(result_rx.try_recv(), Err(TryRecvError::Empty)));
    release_tx.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(result_rx.recv().unwrap().unwrap(), 17);
    assert!(matches!(
        result_rx.try_recv(),
        Err(TryRecvError::Disconnected)
    ));
}

#[test]
fn dropping_launch_worker_detaches_blocked_synchronous_startup_without_late_child() {
    let cancelled = Arc::new(AtomicBool::new(false));
    let process_slot = StartupProcessSlot::new();
    let task_slot = process_slot.clone();
    let late_children = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let task_late_children = Arc::clone(&late_children);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let thread = thread::spawn(move || {
        let _ = started_tx.send(());
        let _ = release_rx.recv();
        if !task_slot.is_cancelled() {
            task_late_children.fetch_add(1, Ordering::SeqCst);
        }
        let _ = finished_tx.send(());
    });
    let (result_sender, result) = mpsc::sync_channel(1);
    drop(result_sender);
    let worker = SessionLaunchWorker {
        cancelled,
        process_slot,
        progress: Arc::new(RwLock::new(LaunchProgress::Preparing)),
        result: Some(result),
        thread: Some(thread),
    };
    started_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("startup reached synchronous work");

    let started = Instant::now();
    drop(worker);
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "dropping the launch worker must not block on synchronous startup"
    );
    release_tx.send(()).expect("release modeled map/DNS work");
    finished_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("detached launch thread exits after synchronous work returns");
    assert_eq!(late_children.load(Ordering::SeqCst), 0);
}

#[test]
fn dropping_worker_after_result_handoff_does_not_cancel_session_owner() {
    let process_slot = StartupProcessSlot::new();
    let (sender, result) = mpsc::sync_channel(1);
    sender.send(Err("completed launch".to_owned())).unwrap();
    let worker_thread = thread::spawn(|| {});
    let mut worker = SessionLaunchWorker {
        cancelled: Arc::new(AtomicBool::new(false)),
        process_slot: process_slot.clone(),
        progress: Arc::new(RwLock::new(LaunchProgress::Ready)),
        result: Some(result),
        thread: Some(worker_thread),
    };

    match worker.try_take_result().unwrap() {
        Err(error) => assert_eq!(error, "completed launch"),
        Ok(_) => panic!("expected a completed launch error"),
    }
    drop(worker);
    assert!(!process_slot.is_cancelled());
}

#[test]
fn cancellation_reaps_a_late_child_owner_exactly_once() {
    #[derive(Debug)]
    struct ChildOwner(Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for ChildOwner {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let cancelled = Arc::new(AtomicBool::new(false));
    let reaped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (result_tx, result_rx) = mpsc::sync_channel(1);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let task_cancelled = Arc::clone(&cancelled);
    let task_reaped = Arc::clone(&reaped);
    let worker = spawn_supervised_task(
        "test-late-child",
        Arc::clone(&cancelled),
        result_tx,
        move |_| {
            let _ = started_tx.send(());
            release_rx.recv().unwrap();
            Ok(ChildOwner(Arc::clone(&task_reaped)))
        },
        drop,
    )
    .unwrap();
    started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    task_cancelled.store(true, Ordering::Release);
    release_tx.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(result_rx.recv().unwrap().unwrap_err(), "startup cancelled");
    assert_eq!(reaped.load(Ordering::SeqCst), 1);
}

#[test]
fn launch_failures_are_reported_without_starting_a_session() {
    let (result_tx, result_rx) = mpsc::sync_channel(1);
    let worker = spawn_supervised_task(
        "test-launch-error",
        Arc::new(AtomicBool::new(false)),
        result_tx,
        |_| Err::<u8, _>("DNS failed".into()),
        |_| {},
    )
    .unwrap();
    worker.join().unwrap();
    assert_eq!(result_rx.recv().unwrap().unwrap_err(), "DNS failed");
}
