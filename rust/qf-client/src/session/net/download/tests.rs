use super::*;

use qf_content::sha256::sha256_bytes;

use std::io::{Read, Write};

use std::net::{TcpListener, TcpStream};

use std::sync::atomic::{AtomicU64, Ordering};

static TEST_ID: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> PathBuf {
    let id = TEST_ID.fetch_add(1, Ordering::Relaxed);

    let dir = PathBuf::from(r"C:\Users\Leo\.copilot\repos\qfusion-wt\targets\slot-2")
        .join("qf-client-download-tests")
        .join(format!("{name}-{}", id));

    let _ = fs::remove_dir_all(&dir);

    fs::create_dir_all(&dir).unwrap();

    dir
}

fn pak(name: &str, bytes: &[u8]) -> qf_protocol::PakDescriptor {
    qf_protocol::PakDescriptor {
        pak_name: name.to_string(),

        size_bytes: bytes.len() as u64,

        sha256: sha256_bytes(bytes),

        required: true,
    }
}

fn request(directory: &Path, base_url: String, pak: qf_protocol::PakDescriptor) -> DownloadRequest {
    DownloadRequest {
        request_id: 1,

        base_url,

        pak,

        client_id: qf_protocol::ClientId(std::num::NonZeroU32::new(123).unwrap()),

        token: qf_protocol::SessionToken(std::num::NonZeroU32::new(456).unwrap()),

        directory: directory.to_path_buf(),
    }
}

fn read_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    let mut bytes = Vec::new();

    let mut buf = [0u8; 1024];

    loop {
        let count = stream.read(&mut buf).unwrap();

        if count == 0 {
            break;
        }

        bytes.extend_from_slice(&buf[..count]);

        if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }

    (String::from_utf8(bytes.clone()).unwrap(), bytes)
}

fn poll_complete(worker: &mut PackDownloadWorker) -> DownloadPoll {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);

    loop {
        let poll = worker.poll();

        if !matches!(poll, DownloadPoll::Pending(_)) {
            return poll;
        }

        if std::time::Instant::now() >= deadline {
            panic!("worker did not terminate within 5 seconds");
        }

        thread::sleep(Duration::from_millis(5));
    }
}

fn start_fixture(
    response: impl FnOnce(&mut TcpStream, String) + Send + 'static,
) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();

    let address = listener.local_addr().unwrap();

    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();

        let (request_text, _) = read_request(&mut stream);

        response(&mut stream, request_text);
    });

    (format!("http://127.0.0.1:{}/base", address.port()), handle)
}

#[test]

fn loopback_200_and_session_header() {
    let dir = scratch("full200");

    let body = b"abc123";

    let pak = pak("base.pk3", body);

    let (url, server) = start_fixture(|stream, request_text| {
        assert!(request_text.contains("GET /base/files/"));

        assert!(request_text.contains("X-QF-Session: 123:456\r\n"));

        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );

        stream.write_all(response.as_bytes()).unwrap();

        stream.write_all(body).unwrap();
    });

    let mut worker = PackDownloadWorker::start(request(&dir, url, pak)).unwrap();

    match poll_complete(&mut worker) {
        DownloadPoll::Complete(path) => assert_eq!(fs::read(path).unwrap(), body),

        other => panic!("unexpected poll: {other:?}"),
    }

    server.join().unwrap();
}

#[test]

fn loopback_206_resume_and_range() {
    let dir = scratch("resume206");

    let body = b"abcdef";

    let pak = pak("base.pk3", body);

    fs::write(dir.join("base.pk3.part"), b"abc").unwrap();

    let (url, server) = start_fixture(|stream, request_text| {
        assert!(request_text.contains("Range: bytes=3-5\r\n"));

        let response = "HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\nContent-Range: bytes 3-5/6\r\nConnection: close\r\n\r\n";

        stream.write_all(response.as_bytes()).unwrap();

        stream.write_all(b"def").unwrap();
    });

    let mut worker = PackDownloadWorker::start(request(&dir, url, pak)).unwrap();

    match poll_complete(&mut worker) {
        DownloadPoll::Complete(path) => assert_eq!(fs::read(path).unwrap(), body),

        other => panic!("unexpected poll: {other:?}"),
    }

    server.join().unwrap();
}

#[test]

fn server_200_after_range_falls_back() {
    let dir = scratch("fallback200");

    let body = b"abcdef";

    let pak = pak("base.pk3", body);

    fs::write(dir.join("base.pk3.part"), b"abc").unwrap();

    let (url, server) = start_fixture(|stream, request_text| {
        assert!(request_text.contains("Range: bytes=3-5\r\n"));

        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );

        stream.write_all(response.as_bytes()).unwrap();

        stream.write_all(body).unwrap();
    });

    let mut worker = PackDownloadWorker::start(request(&dir, url, pak)).unwrap();

    match poll_complete(&mut worker) {
        DownloadPoll::Complete(path) => assert_eq!(fs::read(path).unwrap(), body),

        other => panic!("unexpected poll: {other:?}"),
    }

    server.join().unwrap();
}

#[test]

fn wrong_hash_deletes_part() {
    let dir = scratch("wronghash");

    let body = b"abcdef";

    let pak = pak("base.pk3", body);

    let (url, server) = start_fixture(|stream, _| {
        let response = "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n";

        stream.write_all(response.as_bytes()).unwrap();

        stream.write_all(b"XXXXXX").unwrap();
    });

    let mut worker = PackDownloadWorker::start(request(&dir, url, pak)).unwrap();

    match poll_complete(&mut worker) {
        DownloadPoll::Failed(DownloadError::HashMismatch { .. }) => {}

        other => panic!("unexpected poll: {other:?}"),
    }

    assert!(!dir.join("base.pk3.part").exists());

    server.join().unwrap();
}

#[test]

fn wrong_size_deletes_part() {
    let dir = scratch("wrongsize");

    let body = b"abcdef";

    let pak = pak("base.pk3", body);

    let (url, server) = start_fixture(|stream, _| {
        let response = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n";

        stream.write_all(response.as_bytes()).unwrap();

        stream.write_all(b"XXXXX").unwrap();
    });

    let mut worker = PackDownloadWorker::start(request(&dir, url, pak)).unwrap();

    assert!(matches!(
        poll_complete(&mut worker),
        DownloadPoll::Failed(DownloadError::SizeMismatch { .. })
    ));

    assert!(!dir.join("base.pk3.part").exists());

    server.join().unwrap();
}

#[test]

fn http_statuses_are_reported() {
    for status in [401, 403, 404] {
        let dir = scratch(&format!("status{status}"));

        let pak = pak("base.pk3", b"abc");

        let (url, server) = start_fixture(move |stream, _| {
            let response = format!(
                "HTTP/1.1 {status} Status\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );

            stream.write_all(response.as_bytes()).unwrap();
        });

        let mut worker = PackDownloadWorker::start(request(&dir, url, pak)).unwrap();

        assert!(
            matches!(poll_complete(&mut worker), DownloadPoll::Failed(DownloadError::HttpStatus(code)) if code == status as u16)
        );

        server.join().unwrap();
    }
}

#[test]

fn invalid_urls_and_names_are_rejected_before_io() {
    let dir = scratch("invalid");

    let cases = [
        "https://127.0.0.1/base",
        "http://user@127.0.0.1/base",
        "http://127.0.0.1/base?x=1",
        "http://127.0.0.1/base#frag",
        "http://127.0.0.1/../escape",
    ];

    for url in cases {
        let pak = pak("base.pk3", b"abc");

        let req = request(&dir, url.to_string(), pak);

        assert!(PackDownloadWorker::start(req).is_err());
    }

    let pak = pak("../escape.pk3", b"abc");

    let req = request(&dir, "http://127.0.0.1/base".into(), pak);

    assert!(PackDownloadWorker::start(req).is_err());
}

#[test]

fn collision_uses_hash_suffix_and_reuses_identical() {
    let dir = scratch("collision");

    let body = b"abc";

    let pak = pak("base.pk3", body);

    fs::write(dir.join("base.pk3"), b"other").unwrap();

    let (url, server) = start_fixture(|stream, _| {
        let response = "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n";

        stream.write_all(response.as_bytes()).unwrap();

        stream.write_all(b"abc").unwrap();
    });

    let mut worker = PackDownloadWorker::start(request(&dir, url, pak.clone())).unwrap();

    let path = match poll_complete(&mut worker) {
        DownloadPoll::Complete(path) => path,

        other => panic!("unexpected poll: {other:?}"),
    };

    assert_ne!(path, dir.join("base.pk3"));

    assert_eq!(fs::read(path).unwrap(), body);

    server.join().unwrap();

    let identical_dir = scratch("identical");

    fs::write(identical_dir.join("base.pk3"), body).unwrap();

    let mut worker =
        PackDownloadWorker::start(request(&identical_dir, "http://127.0.0.1:1".into(), pak))
            .unwrap();

    match poll_complete(&mut worker) {
        DownloadPoll::Complete(path) => assert_eq!(path, identical_dir.join("base.pk3")),

        other => panic!("unexpected poll: {other:?}"),
    }
}

#[test]
fn candidate_hash_pause_keeps_poll_cancel_and_udp_pump_nonblocking() {
    use std::net::UdpSocket;

    let dir = scratch("discovery-pause");
    let body = b"abc";
    let pak = pak("base.pk3", body);
    fs::write(dir.join("base.pk3"), b"different").unwrap();
    fs::write(dir.join("base.pk3.part"), body).unwrap();

    let barrier = Arc::new(CommitBarrier::new(CommitBarrierPhase::DuringDiscovery));
    let cancel = Arc::new(CancelState {
        cancelled: AtomicBool::new(false),
        progress_done: AtomicU64::new(0),
        progress_total: AtomicU64::new(0),
        state: Mutex::new(LifecycleState {
            terminal: None,
            consumed: false,
            socket: None,
        }),
        commit_barrier: Mutex::new(Some(Arc::clone(&barrier))),
    });
    let (_progress_tx, progress) = mpsc::channel();
    let mut worker = PackDownloadWorker {
        cancel_state: Arc::clone(&cancel),
        progress,
        cancel_fallback_consumed: false,
    };

    let publisher_cancel = Arc::clone(&cancel);
    let publisher_dir = dir.clone();
    let publisher_pak = pak.clone();
    let publisher = thread::spawn(move || {
        publish_no_clobber(
            &publisher_cancel,
            &publisher_dir,
            &publisher_pak,
            &publisher_dir.join("base.pk3.part"),
        )
    });

    barrier.wait_reached();
    let start = std::time::Instant::now();
    assert!(matches!(worker.poll(), DownloadPoll::Pending(_)));
    worker.cancel();

    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    sender
        .send_to(b"tick", receiver.local_addr().unwrap())
        .unwrap();
    let mut byte = [0_u8; 4];
    assert_eq!(receiver.recv(&mut byte).unwrap(), 4);
    assert!(start.elapsed() < Duration::from_millis(100));

    barrier.release();
    assert!(matches!(
        publisher.join().unwrap(),
        Err(DownloadError::Canceled)
    ));
    assert_eq!(fs::read(dir.join("base.pk3.part")).unwrap(), body);
    assert!(matches!(
        worker.poll(),
        DownloadPoll::Failed(DownloadError::Canceled)
    ));
}
#[test]
fn cancel_wins_before_commit_and_preserves_partial() {
    let dir = scratch("cancel-before-commit");
    let body = b"abc";
    let pak = pak("base.pk3", body);
    fs::write(dir.join("base.pk3.part"), body).unwrap();

    let barrier = Arc::new(CommitBarrier::new(CommitBarrierPhase::BeforeGuard));
    let cancel = Arc::new(CancelState {
        cancelled: AtomicBool::new(false),
        progress_done: AtomicU64::new(0),
        progress_total: AtomicU64::new(0),
        state: Mutex::new(LifecycleState {
            terminal: None,
            consumed: false,
            socket: None,
        }),
        commit_barrier: Mutex::new(Some(Arc::clone(&barrier))),
    });

    let publisher_cancel = Arc::clone(&cancel);
    let publisher_dir = dir.clone();
    let publisher_pak = pak.clone();
    let publisher = thread::spawn(move || {
        publish_no_clobber(
            &publisher_cancel,
            &publisher_dir,
            &publisher_pak,
            &publisher_dir.join("base.pk3.part"),
        )
    });

    barrier.wait_reached();
    cancel.cancel();
    barrier.release();

    assert!(matches!(publisher.join().unwrap(), Ok(None)));
    assert!(!dir.join("base.pk3").exists());
    assert_eq!(fs::read(dir.join("base.pk3.part")).unwrap(), body);

    let state = cancel.state.lock().unwrap_or_else(|p| p.into_inner());
    assert!(matches!(
        state.terminal.clone(),
        Some(DownloadPoll::Failed(DownloadError::Canceled))
    ));
}

#[test]
fn commit_wins_when_commit_acquires_guard_first() {
    let dir = scratch("commit-before-cancel");
    let body = b"abc";
    let pak = pak("base.pk3", body);
    fs::write(dir.join("base.pk3.part"), body).unwrap();

    let barrier = Arc::new(CommitBarrier::new(CommitBarrierPhase::WhileGuard));
    let cancel = Arc::new(CancelState {
        cancelled: AtomicBool::new(false),
        progress_done: AtomicU64::new(0),
        progress_total: AtomicU64::new(0),
        state: Mutex::new(LifecycleState {
            terminal: None,
            consumed: false,
            socket: None,
        }),
        commit_barrier: Mutex::new(Some(Arc::clone(&barrier))),
    });

    let publisher_cancel = Arc::clone(&cancel);
    let publisher_dir = dir.clone();
    let publisher_pak = pak.clone();
    let publisher = thread::spawn(move || {
        publish_no_clobber(
            &publisher_cancel,
            &publisher_dir,
            &publisher_pak,
            &publisher_dir.join("base.pk3.part"),
        )
    });

    barrier.wait_reached();

    let (_progress_tx, progress) = mpsc::channel();
    let mut worker = PackDownloadWorker {
        cancel_state: Arc::clone(&cancel),
        progress,
        cancel_fallback_consumed: false,
    };
    let poll_start = std::time::Instant::now();
    assert!(matches!(worker.poll(), DownloadPoll::Pending(_)));
    assert!(poll_start.elapsed() < Duration::from_millis(100));

    let cancel_thread_state = Arc::clone(&cancel);
    let (cancel_done_tx, cancel_done_rx) = std::sync::mpsc::channel();
    let cancel_thread = thread::spawn(move || {
        cancel_thread_state.cancel();
        cancel_done_tx.send(()).unwrap();
    });

    cancel_done_rx
        .recv_timeout(Duration::from_millis(100))
        .expect("cancel blocked behind the commit guard");
    assert!(cancel.is_cancelled());

    barrier.release();

    cancel_thread.join().unwrap();

    let published = publisher.join().unwrap().unwrap().unwrap();
    assert_eq!(published, dir.join("base.pk3"));
    assert_eq!(fs::read(published).unwrap(), body);

    let state = cancel.state.lock().unwrap_or_else(|p| p.into_inner());
    assert!(matches!(
        state.terminal.clone(),
        Some(DownloadPoll::Complete(ref path)) if path == &dir.join("base.pk3")
    ));
}
#[test]

fn cancel_stalled_response_is_bounded_and_never_publishes() {
    let dir = scratch("cancel");

    let body = b"abc";

    let pak = pak("base.pk3", body);

    let (response_started_tx, response_started_rx) = mpsc::channel();
    let (url, server) = start_fixture(move |stream, _| {
        let response = "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n";

        stream.write_all(response.as_bytes()).unwrap();
        response_started_tx.send(()).unwrap();
        thread::sleep(Duration::from_millis(300));
    });

    let mut worker = PackDownloadWorker::start(request(&dir, url, pak)).unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(2);

    while !matches!(worker.poll(), DownloadPoll::Pending(_)) {
        if std::time::Instant::now() >= deadline {
            panic!("unexpected early terminal state");
        }
    }

    response_started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("download did not reach stalled response");
    worker.cancel();

    let start = std::time::Instant::now();

    assert!(matches!(
        worker.poll(),
        DownloadPoll::Failed(DownloadError::Canceled)
    ));

    assert!(start.elapsed() < Duration::from_millis(500));

    assert!(!dir.join("base.pk3").exists());

    server.join().unwrap();

    assert!(matches!(
        worker.poll(),
        DownloadPoll::Failed(DownloadError::TerminalResultConsumed)
    ));
}
