//! P0 admission-rejection regression: an unauthenticated remote must not be
//! able to terminate a TCP listener by triggering a pre-auth admission
//! rejection (or any single-connection pre-auth failure). Lane C T0-1/T0-2
//! (docs/reviews/review-2026-10-07-lane-c-tests.md) against Lane A F1
//! (docs/reviews/review-2026-10-07-lane-a-core.md).
//!
//! Every test runs on loopback only, spawns the real `neko-cli` binary, and
//! asserts the positive contract: after N abusive connections the server
//! process is still alive AND a legitimate client still completes its
//! exchange. Before the fix each TCP server exited with code 2 on the very
//! first abusive connection, so the three TCP tests fail (red) against the
//! unfixed tree; the failover UDP test locks the already-correct
//! reject-and-continue shape.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use std::{fs, thread};

/// The repository's port range (40080-40100) is shared across the whole test
/// binary; guard the lease + server lifetime with one mutex, mirroring
/// probe.rs's TEST_PORT_LOCK.
static PORT_LOCK: Mutex<()> = Mutex::new(());

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_neko-cli")
}

fn tmp(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("neko-p0-{name}-{}", std::process::id()))
}

fn keygen(path: &std::path::Path) -> String {
    let out = Command::new(bin())
        .args(["keygen", "--identity", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .strip_prefix("client_public_key=")
        .unwrap()
        .to_string()
}

/// Lease an in-range port by binding (TCP+UDP) then releasing, so the server
/// under test can bind it without colliding with parallel in-range tests.
fn lease_port() -> u16 {
    for port in 40080..=40100 {
        if let (Ok(tcp), Ok(udp)) = (
            TcpListener::bind(("127.0.0.1", port)),
            UdpSocket::bind(("127.0.0.1", port)),
        ) {
            drop(tcp);
            drop(udp);
            return port;
        }
    }
    panic!("no test port is locally available");
}

/// Spawned-child guard: kills + reaps on drop so a failed or panicking test
/// cannot leak a loopback listener (established repo pattern, ServerGuard).
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A spawned server whose stdout lines are forwarded by a reader thread; the
/// channel keeps every line so tests can wait for readiness markers, poll
/// diagnostics while the child is live, and keep the pipe drained (no
/// stdout-full deadlock).
struct LineChild {
    child: Child,
    lines: Receiver<String>,
}

fn spawn_line_server(args: &[String]) -> LineChild {
    let mut child = Command::new(bin())
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().expect("stdout piped");
    let (tx, rx) = channel::<String>();
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => return,
                Ok(_) => {
                    if tx.send(line.clone()).is_err() {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    });
    LineChild { child, lines: rx }
}

impl LineChild {
    /// Bounded readiness wait: consume lines until one contains the marker.
    /// Fails closed (kill + reap) on timeout; on reader EOF (child exiting)
    /// surfaces the child's exit status.
    fn wait_marker(&mut self, marker: &str, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        let mut seen = String::new();
        loop {
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                fail_closed(&mut self.child);
                panic!("server not ready within {timeout:?} (marker {marker:?}), seen:\n{seen}");
            }
            match self.lines.recv_timeout(remain) {
                Ok(line) => {
                    seen.push_str(&line);
                    if line.contains(marker) {
                        return seen;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    fail_closed(&mut self.child);
                    panic!(
                        "server not ready within {timeout:?} (marker {marker:?}), seen:\n{seen}"
                    );
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    let status = self.child.wait();
                    panic!(
                        "server EOF before readiness marker {marker:?}: status={status:?}, seen:\n{seen}"
                    );
                }
            }
        }
    }

    /// Consume all currently buffered lines without blocking (used while the
    /// child is live to inspect diagnostics emitted so far).
    fn drain_available(&self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(line) = self.lines.try_recv() {
            out.push(line);
        }
        out
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn exit_bounded(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return status,
                Ok(None) if Instant::now() >= deadline => {
                    fail_closed(&mut self.child);
                    panic!("child did not exit within {timeout:?}");
                }
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(e) => panic!("try_wait failed: {e}"),
            }
        }
    }
}

fn fail_closed(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn bounded_connect(addr: &str) -> TcpStream {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match TcpStream::connect(addr) {
            Ok(stream) => return stream,
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                assert!(
                    Instant::now() < deadline,
                    "server did not accept connections before deadline: {e}"
                );
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("unexpected connect error: {e}"),
        }
    }
}

/// One abusive connection: connect (bounded retry while the server binds),
/// send a well-framed but unauthenticated handshake body (passes the length
/// bound, fails authentication or admission), and wait bounded for the server
/// to close its side. The exact rejection reason is irrelevant to the
/// kill-survival contract; what matters is that the listener survives it.
fn abusive_connection(addr: &str) {
    let mut stream = bounded_connect(addr);
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let body = [0x41u8; 64];
    stream
        .write_all(&(body.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(&body).unwrap();
    // Drain bounded until EOF (the fixed server closes the connection after
    // rejection) or read timeout (an unfixed server never closes it: it
    // exits the whole process instead).
    let mut sink = [0u8; 64];
    loop {
        match stream.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

/// Common assertions after the abusive phase: the server is still alive and a
/// legitimate client completes its exchange. Returns after the client exit is
/// observed; the caller still owns the server for its own exit assertions.
fn legit_client_succeeds(args: &[String]) {
    let mut client = KillOnDrop(
        Command::new(bin())
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let status = client.0.wait().expect("client wait");
    assert!(
        status.success(),
        "legitimate client failed after abusive connections"
    );
}

// ---------------------------------------------------------------------------
// 1. `server --transport tcp` (Lane A F1 / Lane C T0-1)
// ---------------------------------------------------------------------------

#[test]
fn server_tcp_survives_preauth_rejections_then_serves_client() {
    let _ports = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let port = lease_port();
    let server_identity = tmp("server-tcp-server");
    let client_identity = tmp("server-tcp-client");
    let client_key = keygen(&client_identity);
    let server_key = keygen(&server_identity);
    let mut server = spawn_line_server(&[
        "server".to_string(),
        "--transport".into(),
        "tcp".into(),
        "--port".into(),
        port.to_string(),
        "--bind".into(),
        format!("127.0.0.1:{port}"),
        "--identity".into(),
        server_identity.to_string_lossy().into_owned(),
        "--client-key".into(),
        client_key,
        "--duration".into(),
        "20".into(),
    ]);
    server.wait_marker("lifecycle_state=READY", Duration::from_secs(5));
    let addr = format!("127.0.0.1:{port}");

    // Nine abusive connections: one more than the per-source pre-auth state
    // cap (8). Before the fix the first one kills the process.
    for i in 0..9 {
        abusive_connection(&addr);
        assert!(
            server.alive(),
            "server died at abusive connection {i} (pre-auth rejection must close the connection, not the listener)"
        );
    }

    legit_client_succeeds(&[
        "client".to_string(),
        "--transport".into(),
        "tcp".into(),
        "--port".into(),
        port.to_string(),
        "--addr".into(),
        addr,
        "--identity".into(),
        client_identity.to_string_lossy().into_owned(),
        "--server-key".into(),
        server_key,
        "--count".into(),
        "1".into(),
        "--bytes".into(),
        "16".into(),
        "--duration".into(),
        "5".into(),
    ]);

    // The server completes its single-session lifecycle and exits 0.
    let status = server.exit_bounded(Duration::from_secs(25));
    assert!(status.success(), "server did not exit cleanly");
    let _ = fs::remove_file(&server_identity);
    let _ = fs::remove_file(&client_identity);
}

// ---------------------------------------------------------------------------
// 2. `periodic-server`
// ---------------------------------------------------------------------------

#[test]
fn periodic_server_survives_preauth_rejections_then_serves_client() {
    let _ports = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let port = lease_port();
    let server_identity = tmp("periodic-server-id");
    let client_identity = tmp("periodic-client-id");
    let client_key = keygen(&client_identity);
    let server_key = keygen(&server_identity);
    let mut server = spawn_line_server(&[
        "periodic-server".to_string(),
        "--port".into(),
        port.to_string(),
        "--bind".into(),
        format!("127.0.0.1:{port}"),
        "--identity".into(),
        server_identity.to_string_lossy().into_owned(),
        "--client-key".into(),
        client_key,
        "--duration".into(),
        "20".into(),
        "--count".into(),
        "3".into(),
        "--bytes".into(),
        "16".into(),
        "--interval-ms".into(),
        "100".into(),
        "--ack-timeout-ms".into(),
        "500".into(),
    ]);
    server.wait_marker("periodic_server_ready", Duration::from_secs(5));
    let addr = format!("127.0.0.1:{port}");

    for i in 0..9 {
        abusive_connection(&addr);
        assert!(
            server.alive(),
            "periodic server died at abusive connection {i}"
        );
    }

    legit_client_succeeds(&[
        "periodic-client".to_string(),
        "--port".into(),
        port.to_string(),
        "--addr".into(),
        addr,
        "--identity".into(),
        client_identity.to_string_lossy().into_owned(),
        "--server-key".into(),
        server_key,
        "--duration".into(),
        "10".into(),
        "--count".into(),
        "3".into(),
        "--bytes".into(),
        "16".into(),
        "--interval-ms".into(),
        "100".into(),
        "--ack-timeout-ms".into(),
        "500".into(),
    ]);

    let status = server.exit_bounded(Duration::from_secs(25));
    assert!(status.success(), "periodic server did not exit cleanly");
    let _ = fs::remove_file(&server_identity);
    let _ = fs::remove_file(&client_identity);
}

// ---------------------------------------------------------------------------
// 3. `multistream --mode server`
// ---------------------------------------------------------------------------

#[test]
fn multistream_server_survives_preauth_rejections_then_serves_client() {
    // multistream has no in-range port requirement and no ready marker; the
    // first abusive connect (with bounded retry) doubles as the readiness
    // proof.
    let hold = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = hold.local_addr().unwrap().port();
    drop(hold);
    let server_identity = tmp("multistream-server-id");
    let client_identity = tmp("multistream-client-id");
    let client_key = keygen(&client_identity);
    let server_key = keygen(&server_identity);
    let mut server = spawn_line_server(&[
        "multistream".to_string(),
        "--mode".into(),
        "server".into(),
        "--addr".into(),
        format!("127.0.0.1:{port}"),
        "--streams".into(),
        "1".into(),
        "--records".into(),
        "1".into(),
        "--bytes".into(),
        "16".into(),
        "--session-window".into(),
        "17".into(),
        "--stream-window".into(),
        "17".into(),
        "--identity".into(),
        server_identity.to_string_lossy().into_owned(),
        "--client-key".into(),
        client_key,
    ]);
    let addr = format!("127.0.0.1:{port}");

    for i in 0..9 {
        abusive_connection(&addr);
        assert!(
            server.alive(),
            "multistream server died at abusive connection {i}"
        );
    }

    legit_client_succeeds(&[
        "multistream".to_string(),
        "--mode".into(),
        "client".into(),
        "--addr".into(),
        addr,
        "--streams".into(),
        "1".into(),
        "--records".into(),
        "1".into(),
        "--bytes".into(),
        "16".into(),
        "--session-window".into(),
        "17".into(),
        "--stream-window".into(),
        "17".into(),
        "--identity".into(),
        client_identity.to_string_lossy().into_owned(),
        "--server-key".into(),
        server_key,
    ]);

    let status = server.exit_bounded(Duration::from_secs(10));
    assert!(status.success(), "multistream server did not exit cleanly");
    let _ = fs::remove_file(&server_identity);
    let _ = fs::remove_file(&client_identity);
}

// ---------------------------------------------------------------------------
// 4. UDP regression: failover-server rejects + continues (locks T0-2)
// ---------------------------------------------------------------------------

#[test]
fn failover_server_udp_admission_rejections_are_counted_and_survived() {
    let _ports = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let port = lease_port();
    let server_identity = tmp("failover-server-id");
    let client_identity = tmp("failover-client-id");
    let client_key = keygen(&client_identity);
    let server_key = keygen(&server_identity);
    let mut server = spawn_line_server(&[
        "failover-server".to_string(),
        "--udp-port".into(),
        port.to_string(),
        "--tcp-port".into(),
        port.to_string(),
        "--udp-bind".into(),
        format!("127.0.0.1:{port}"),
        "--tcp-bind".into(),
        format!("127.0.0.1:{port}"),
        "--identity".into(),
        server_identity.to_string_lossy().into_owned(),
        "--client-key".into(),
        client_key,
        "--server-key".into(),
        server_key,
        "--count".into(),
        "1".into(),
        "--bytes".into(),
        "16".into(),
        "--duration".into(),
        "5".into(),
        "--diagnostic".into(),
        "--experiment-id".into(),
        "p0-udp-admission-reject".into(),
    ]);
    server.wait_marker("\"event\":\"start\"", Duration::from_secs(5));

    // Abusive datagrams from fresh sources: each must be classified
    // (malformed_or_unadmitted) and released without terminating the
    // listener. This locks the reject-and-continue shape the TCP servers are
    // being migrated onto (the failover_server non-pending UDP path).
    let malformed = [b'N', b'1', 1, 1, 0];
    for _ in 0..2 {
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(&malformed, ("127.0.0.1", port)).unwrap();
    }
    // Bounded wait for BOTH classification diagnostics while staying live.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut classified = 0usize;
    while Instant::now() < deadline {
        for line in server.drain_available() {
            if line.contains("malformed_or_unadmitted") {
                classified += 1;
            }
        }
        if classified >= 2 {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        server.alive(),
        "failover server died on malformed datagrams"
    );
    assert_eq!(
        classified, 2,
        "expected one malformed_or_unadmitted diagnostic per abusive datagram"
    );
    // An idle failover server exits 2 at duration expiry by design; the test
    // has proven survival past the datagrams, so kill it here (LineChild's
    // child is killed via fail_closed on scope end through the guard below).
    fail_closed(&mut server.child);
    let _ = fs::remove_file(&server_identity);
    let _ = fs::remove_file(&client_identity);
}

// ---------------------------------------------------------------------------
// 5. TCP regression (P1): failover-server strangers are rejected + continued
// ---------------------------------------------------------------------------

/// Run a bounded client and wait for its exit within `timeout`. The client
/// carries its own duration bound; this only turns a hung child into a test
/// failure instead of an unbounded wait.
fn bounded_client_output(args: &[String], timeout: Duration) -> std::process::Output {
    let (tx, rx) = channel();
    let args = args.to_vec();
    thread::spawn(move || {
        let out = Command::new(bin())
            .args(&args)
            .output()
            .expect("client spawn");
        let _ = tx.send(out);
    });
    rx.recv_timeout(timeout)
        .unwrap_or_else(|_| panic!("client did not exit within {timeout:?}"))
}

#[test]
fn failover_server_tcp_strangers_are_rejected_and_survived() {
    let _ports = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let port = lease_port();
    let server_identity = tmp("failover-tcp-stranger-server");
    let client_identity = tmp("failover-tcp-stranger-client");
    let client_key = keygen(&client_identity);
    let server_key = keygen(&server_identity);
    let mut server = spawn_line_server(&[
        "failover-server".to_string(),
        "--udp-port".into(),
        port.to_string(),
        "--tcp-port".into(),
        port.to_string(),
        "--udp-bind".into(),
        format!("127.0.0.1:{port}"),
        "--tcp-bind".into(),
        format!("127.0.0.1:{port}"),
        "--identity".into(),
        server_identity.to_string_lossy().into_owned(),
        "--client-key".into(),
        client_key,
        "--server-key".into(),
        server_key.clone(),
        "--count".into(),
        "1".into(),
        "--bytes".into(),
        "16".into(),
        "--duration".into(),
        "20".into(),
        "--diagnostic".into(),
        "--experiment-id".into(),
        "failover-tcp-stranger".into(),
    ]);
    server.wait_marker("\"event\":\"start\"", Duration::from_secs(5));
    let addr = format!("127.0.0.1:{port}");

    // Stranger 1: connect, send nothing, close immediately (scanner half-open).
    drop(bounded_connect(&addr));
    assert!(
        server.alive(),
        "failover server died on an immediate TCP close"
    );

    // Stranger 2: connect and send a framed but unauthenticated hello.
    abusive_connection(&addr);
    assert!(
        server.alive(),
        "failover server died on a garbage TCP hello"
    );

    // Stranger 3: connect, stay silent for a bounded pause, then close.
    let silent = bounded_connect(&addr);
    thread::sleep(Duration::from_millis(300));
    assert!(
        server.alive(),
        "failover server died on a silent TCP connection"
    );
    drop(silent);
    assert!(
        server.alive(),
        "failover server died when a silent TCP peer closed"
    );

    // Each stranger produced one bounded classification diagnostic and the
    // listener is still live.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut classified = 0usize;
    while Instant::now() < deadline {
        for line in server.drain_available() {
            if line.contains("malformed_or_unadmitted") {
                classified += 1;
            }
        }
        if classified >= 3 {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        server.alive(),
        "failover server died after the TCP stranger phase"
    );
    assert_eq!(
        classified, 3,
        "expected one malformed_or_unadmitted diagnostic per TCP stranger"
    );

    // A legitimate failover client still completes the bounded exchange.
    let client = bounded_client_output(
        &[
            "failover-client".to_string(),
            "--addr".into(),
            "127.0.0.1".into(),
            "--udp-port".into(),
            port.to_string(),
            "--tcp-port".into(),
            port.to_string(),
            "--identity".into(),
            client_identity.to_string_lossy().into_owned(),
            "--server-key".into(),
            server_key,
            "--count".into(),
            "1".into(),
            "--bytes".into(),
            "16".into(),
            "--duration".into(),
            "3".into(),
        ],
        Duration::from_secs(10),
    );
    assert!(
        client.status.success(),
        "legitimate failover client failed after TCP strangers: stdout={} stderr={}",
        String::from_utf8_lossy(&client.stdout),
        String::from_utf8_lossy(&client.stderr)
    );
    assert!(
        String::from_utf8_lossy(&client.stdout).contains("failover_client_ok"),
        "stdout={}",
        String::from_utf8_lossy(&client.stdout)
    );
    let log = server.wait_marker("failover_server_ok", Duration::from_secs(10));
    assert!(log.contains("failover_server_ok"), "{log}");
    let status = server.exit_bounded(Duration::from_secs(10));
    assert!(status.success(), "failover server did not exit cleanly");
    let _ = fs::remove_file(&server_identity);
    let _ = fs::remove_file(&client_identity);
}

// ---------------------------------------------------------------------------
// 6. P1 completion: the other unauthenticated surfaces
// ---------------------------------------------------------------------------

/// The canonical negotiation hello for the single supported version.
const NEGOTIATION_HELLO: [u8; 6] = [b'N', b'1', 1, 1, 0, 0];

/// Bounded wait until at least `want` malformed_or_unadmitted diagnostics have
/// been observed; returns the observed count. Callers also assert liveness.
fn wait_classifications(server: &mut LineChild, want: usize, timeout: Duration) -> usize {
    let deadline = Instant::now() + timeout;
    let mut classified = 0usize;
    while Instant::now() < deadline {
        for line in server.drain_available() {
            if line.contains("malformed_or_unadmitted") {
                classified += 1;
            }
        }
        if classified >= want {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    classified
}

fn udp_peer() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket
}

/// Read one datagram from `socket`, or None on timeout.
fn recv_once(socket: &UdpSocket) -> Option<Vec<u8>> {
    let mut buf = [0u8; 512];
    match socket.recv_from(&mut buf) {
        Ok((n, _)) => Some(buf[..n].to_vec()),
        Err(_) => None,
    }
}

fn failover_stranger_server(
    tag: &str,
    port: u16,
    client_key: String,
    server_key: String,
    server_identity: &std::path::Path,
) -> LineChild {
    let mut server = spawn_line_server(&[
        "failover-server".to_string(),
        "--udp-port".into(),
        port.to_string(),
        "--tcp-port".into(),
        port.to_string(),
        "--udp-bind".into(),
        format!("127.0.0.1:{port}"),
        "--tcp-bind".into(),
        format!("127.0.0.1:{port}"),
        "--identity".into(),
        server_identity.to_string_lossy().into_owned(),
        "--client-key".into(),
        client_key,
        "--server-key".into(),
        server_key,
        "--count".into(),
        "1".into(),
        "--bytes".into(),
        "16".into(),
        "--duration".into(),
        "20".into(),
        "--diagnostic".into(),
        "--experiment-id".into(),
        format!("{tag}-server"),
    ]);
    server.wait_marker("\"event\":\"start\"", Duration::from_secs(5));
    server
}

fn failover_stranger_client_args(
    port: u16,
    client_identity: &std::path::Path,
    server_key: String,
) -> Vec<String> {
    vec![
        "failover-client".to_string(),
        "--addr".into(),
        "127.0.0.1".into(),
        "--udp-port".into(),
        port.to_string(),
        "--tcp-port".into(),
        port.to_string(),
        "--identity".into(),
        client_identity.to_string_lossy().into_owned(),
        "--server-key".into(),
        server_key,
        "--count".into(),
        "1".into(),
        "--bytes".into(),
        "16".into(),
        "--duration".into(),
        "3".into(),
    ]
}

#[test]
fn failover_server_udp_pending_garbage_and_slot_holder_are_survived() {
    let _ports = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let port = lease_port();
    let server_identity = tmp("failover-udp-pending-server");
    let client_identity = tmp("failover-udp-pending-client");
    let client_key = keygen(&client_identity);
    let server_key = keygen(&server_identity);
    let mut server = failover_stranger_server(
        "udp-pending",
        port,
        client_key,
        server_key.clone(),
        &server_identity,
    );
    let target = ("127.0.0.1", port);

    // Stranger A completes negotiation (valid hello) and then sends a
    // non-hello datagram: receive_first fails. Before the fix this single
    // second datagram exited the failover server with rc=2.
    let a = udp_peer();
    a.send_to(&NEGOTIATION_HELLO, target).unwrap();
    assert!(
        recv_once(&a).is_some(),
        "server must answer a valid negotiation hello"
    );
    a.send_to(b"not-a-noise-handshake-payload", target).unwrap();
    let classified = wait_classifications(&mut server, 1, Duration::from_secs(3));
    assert!(
        server.alive(),
        "failover server died on a garbage datagram in the pending negotiation"
    );
    assert_eq!(
        classified, 1,
        "expected one malformed_or_unadmitted diagnostic for the pending garbage"
    );

    // Stranger B holds the single pending slot with a valid hello and stays
    // silent. A legitimate client's hello must still take the slot (before
    // the fix, `peer != pending_state.peer` silently dropped it).
    let b = udp_peer();
    b.send_to(&NEGOTIATION_HELLO, target).unwrap();
    assert!(
        recv_once(&b).is_some(),
        "server must answer stranger B's valid hello"
    );
    assert!(
        server.alive(),
        "failover server died while a stranger held the pending slot"
    );

    let client = bounded_client_output(
        &failover_stranger_client_args(port, &client_identity, server_key),
        Duration::from_secs(10),
    );
    assert!(
        client.status.success(),
        "legitimate failover client failed behind a pending slot holder: stdout={} stderr={}",
        String::from_utf8_lossy(&client.stdout),
        String::from_utf8_lossy(&client.stderr)
    );
    assert!(
        String::from_utf8_lossy(&client.stdout).contains("failover_client_ok"),
        "stdout={}",
        String::from_utf8_lossy(&client.stdout)
    );
    let log = server.wait_marker("failover_server_ok", Duration::from_secs(10));
    assert!(log.contains("failover_server_ok"), "{log}");
    let status = server.exit_bounded(Duration::from_secs(10));
    assert!(status.success(), "failover server did not exit cleanly");
    let _ = fs::remove_file(&server_identity);
    let _ = fs::remove_file(&client_identity);
}

#[test]
fn failover_server_silent_tcp_stranger_does_not_block_legit_client() {
    let _ports = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let port = lease_port();
    let server_identity = tmp("failover-tcp-hold-server");
    let client_identity = tmp("failover-tcp-hold-client");
    let client_key = keygen(&client_identity);
    let server_key = keygen(&server_identity);
    let mut server = failover_stranger_server(
        "tcp-hold",
        port,
        client_key,
        server_key.clone(),
        &server_identity,
    );
    let addr = format!("127.0.0.1:{port}");

    // A scanner half-open: TCP connect, not a single byte, held open. The
    // pre-auth TCP phase is bounded by a short constant, so the accept/poll
    // loop must resume within it instead of stalling the whole duration (and
    // the UDP branch with it).
    let silent = bounded_connect(&addr);
    thread::sleep(Duration::from_millis(1500));
    assert!(
        server.alive(),
        "failover server died on a silent TCP stranger"
    );

    let client = bounded_client_output(
        &failover_stranger_client_args(port, &client_identity, server_key),
        Duration::from_secs(10),
    );
    assert!(
        client.status.success(),
        "legitimate failover client failed while a silent TCP stranger held a connection: stdout={} stderr={}",
        String::from_utf8_lossy(&client.stdout),
        String::from_utf8_lossy(&client.stderr)
    );
    assert!(
        String::from_utf8_lossy(&client.stdout).contains("failover_client_ok"),
        "stdout={}",
        String::from_utf8_lossy(&client.stdout)
    );
    drop(silent);
    let log = server.wait_marker("failover_server_ok", Duration::from_secs(10));
    assert!(log.contains("failover_server_ok"), "{log}");
    let status = server.exit_bounded(Duration::from_secs(10));
    assert!(status.success(), "failover server did not exit cleanly");
    let _ = fs::remove_file(&server_identity);
    let _ = fs::remove_file(&client_identity);
}

#[test]
fn endpoint_rebind_server_stranger_datagrams_are_rejected_and_survived() {
    let _ports = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let port = lease_port();
    let server_identity = tmp("endpoint-rebind-stranger-server");
    let client_identity = tmp("endpoint-rebind-stranger-client");
    let client_key = keygen(&client_identity);
    let server_key = keygen(&server_identity);
    let mut server = spawn_line_server(&[
        "endpoint-rebind-server".to_string(),
        "--udp-port".into(),
        port.to_string(),
        "--udp-bind".into(),
        format!("127.0.0.1:{port}"),
        "--identity".into(),
        server_identity.to_string_lossy().into_owned(),
        "--client-key".into(),
        client_key,
        "--count".into(),
        "2".into(),
        "--bytes".into(),
        "16".into(),
        "--duration".into(),
        "8".into(),
        "--test-promotion-delay-ms".into(),
        "100".into(),
        "--diagnostic".into(),
        "--experiment-id".into(),
        "endpoint-rebind-stranger-server".into(),
    ]);
    server.wait_marker("endpoint_rebind_server_ready", Duration::from_secs(5));
    let target = ("127.0.0.1", port);

    // Stranger 1: one random datagram. Before the fix this failed the whole
    // `endpoint A negotiation rejected` run.
    let s1 = udp_peer();
    s1.send_to(b"garbage before negotiation", target).unwrap();
    assert_eq!(
        wait_classifications(&mut server, 1, Duration::from_secs(3)),
        1,
        "expected one malformed_or_unadmitted diagnostic for the garbage hello"
    );
    assert!(
        server.alive(),
        "endpoint-rebind server died on one garbage datagram"
    );

    // Stranger 2: valid hello, then a garbage Noise handshake.
    let s2 = udp_peer();
    s2.send_to(&NEGOTIATION_HELLO, target).unwrap();
    assert!(
        recv_once(&s2).is_some(),
        "server must answer a valid negotiation hello"
    );
    s2.send_to(b"not a noise handshake", target).unwrap();
    assert_eq!(
        wait_classifications(&mut server, 1, Duration::from_secs(3)),
        1,
        "expected one malformed_or_unadmitted diagnostic for the bad handshake"
    );
    assert!(
        server.alive(),
        "endpoint-rebind server died on a garbage handshake after a valid hello"
    );

    let client = bounded_client_output(
        &[
            "endpoint-rebind-client".to_string(),
            "--addr".into(),
            "127.0.0.1".into(),
            "--udp-port".into(),
            port.to_string(),
            "--identity".into(),
            client_identity.to_string_lossy().into_owned(),
            "--server-key".into(),
            server_key,
            "--count".into(),
            "2".into(),
            "--bytes".into(),
            "16".into(),
            "--duration".into(),
            "5".into(),
            "--test-stale-old-endpoint".into(),
            "--diagnostic".into(),
            "--experiment-id".into(),
            "endpoint-rebind-stranger-client".into(),
        ],
        Duration::from_secs(10),
    );
    assert!(
        client.status.success(),
        "legitimate endpoint-rebind client failed after stranger datagrams: stdout={} stderr={}",
        String::from_utf8_lossy(&client.stdout),
        String::from_utf8_lossy(&client.stderr)
    );
    let status = server.exit_bounded(Duration::from_secs(10));
    assert!(
        status.success(),
        "endpoint-rebind server did not exit cleanly"
    );
    let _ = fs::remove_file(&server_identity);
    let _ = fs::remove_file(&client_identity);
}

#[test]
fn server_udp_preauth_strangers_are_rejected_and_survived() {
    let _ports = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let port = lease_port();
    let server_identity = tmp("server-udp-stranger-server");
    let client_identity = tmp("server-udp-stranger-client");
    let client_key = keygen(&client_identity);
    let server_key = keygen(&server_identity);
    let mut server = spawn_line_server(&[
        "server".to_string(),
        "--transport".into(),
        "udp".into(),
        "--port".into(),
        port.to_string(),
        "--bind".into(),
        format!("127.0.0.1:{port}"),
        "--identity".into(),
        server_identity.to_string_lossy().into_owned(),
        "--client-key".into(),
        client_key,
        "--duration".into(),
        "20".into(),
        "--diagnostic".into(),
        "--experiment-id".into(),
        "server-udp-stranger-server".into(),
    ]);
    server.wait_marker("lifecycle_state=READY", Duration::from_secs(5));
    let target = ("127.0.0.1", port);

    // A valid hello from stranger A puts the server into the admitted
    // handshake wait. A datagram from another source must be classified
    // without replacing or exiting, and a garbage handshake from A must
    // release A and return to accepting.
    let a = udp_peer();
    a.send_to(&NEGOTIATION_HELLO, target).unwrap();
    assert!(
        recv_once(&a).is_some(),
        "server must answer a valid negotiation hello"
    );
    let b = udp_peer();
    b.send_to(b"stranger while handshake pending", target)
        .unwrap();
    thread::sleep(Duration::from_millis(100));
    a.send_to(b"garbage handshake from A", target).unwrap();
    let classified = wait_classifications(&mut server, 2, Duration::from_secs(3));
    assert!(
        server.alive(),
        "server --transport udp died on pre-auth strangers"
    );
    assert!(
        classified >= 2,
        "expected at least two malformed_or_unadmitted diagnostics, saw {classified}"
    );

    // A legitimate UDP client completes the bounded exchange.
    let client = bounded_client_output(
        &[
            "client".to_string(),
            "--transport".into(),
            "udp".into(),
            "--port".into(),
            port.to_string(),
            "--addr".into(),
            format!("127.0.0.1:{port}"),
            "--server-key".into(),
            server_key,
            "--identity".into(),
            client_identity.to_string_lossy().into_owned(),
            "--duration".into(),
            "2".into(),
        ],
        Duration::from_secs(10),
    );
    assert!(
        client.status.success(),
        "legitimate UDP client failed after pre-auth strangers: stdout={} stderr={}",
        String::from_utf8_lossy(&client.stdout),
        String::from_utf8_lossy(&client.stderr)
    );
    let status = server.exit_bounded(Duration::from_secs(10));
    assert!(
        status.success(),
        "server --transport udp did not exit cleanly"
    );
    let _ = fs::remove_file(&server_identity);
    let _ = fs::remove_file(&client_identity);
}

#[test]
fn server_tcp_silent_stranger_does_not_block_legit_client() {
    let _ports = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let port = lease_port();
    let server_identity = tmp("server-tcp-hold-server");
    let client_identity = tmp("server-tcp-hold-client");
    let client_key = keygen(&client_identity);
    let server_key = keygen(&server_identity);
    let mut server = spawn_line_server(&[
        "server".to_string(),
        "--transport".into(),
        "tcp".into(),
        "--port".into(),
        port.to_string(),
        "--bind".into(),
        format!("127.0.0.1:{port}"),
        "--identity".into(),
        server_identity.to_string_lossy().into_owned(),
        "--client-key".into(),
        client_key,
        "--duration".into(),
        "20".into(),
        "--diagnostic".into(),
        "--experiment-id".into(),
        "server-tcp-hold-server".into(),
    ]);
    server.wait_marker("lifecycle_state=READY", Duration::from_secs(5));
    let addr = format!("127.0.0.1:{port}");

    // A silent stranger (TCP connect, no bytes, held open) must not pin the
    // single-threaded accept loop until --duration expires: the pre-auth
    // phase has a short constant bound.
    let silent = bounded_connect(&addr);
    thread::sleep(Duration::from_millis(1500));
    assert!(
        server.alive(),
        "server --transport tcp died on a silent TCP stranger"
    );
    let classified = wait_classifications(&mut server, 1, Duration::from_secs(2));
    assert!(
        classified >= 1,
        "expected the silent stranger to be classified, saw {classified}"
    );

    let client = bounded_client_output(
        &[
            "client".to_string(),
            "--transport".into(),
            "tcp".into(),
            "--port".into(),
            port.to_string(),
            "--addr".into(),
            addr,
            "--identity".into(),
            client_identity.to_string_lossy().into_owned(),
            "--server-key".into(),
            server_key,
            "--count".into(),
            "1".into(),
            "--bytes".into(),
            "16".into(),
            "--duration".into(),
            "5".into(),
        ],
        Duration::from_secs(10),
    );
    assert!(
        client.status.success(),
        "legitimate TCP client failed behind a silent TCP stranger: stdout={} stderr={}",
        String::from_utf8_lossy(&client.stdout),
        String::from_utf8_lossy(&client.stderr)
    );
    drop(silent);
    let status = server.exit_bounded(Duration::from_secs(10));
    assert!(
        status.success(),
        "server --transport tcp did not exit cleanly"
    );
    let _ = fs::remove_file(&server_identity);
    let _ = fs::remove_file(&client_identity);
}

#[test]
fn multistream_server_silent_stranger_does_not_block_legit_client() {
    // multistream has no ready marker: a bounded connect retry doubles as the
    // readiness proof, like multistream_server_survives_preauth_rejections.
    let hold = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = hold.local_addr().unwrap().port();
    drop(hold);
    let server_identity = tmp("multistream-hold-server-id");
    let client_identity = tmp("multistream-hold-client-id");
    let client_key = keygen(&client_identity);
    let server_key = keygen(&server_identity);
    let mut server = spawn_line_server(&[
        "multistream".to_string(),
        "--mode".into(),
        "server".into(),
        "--addr".into(),
        format!("127.0.0.1:{port}"),
        "--streams".into(),
        "1".into(),
        "--records".into(),
        "1".into(),
        "--bytes".into(),
        "16".into(),
        "--session-window".into(),
        "17".into(),
        "--stream-window".into(),
        "17".into(),
        "--identity".into(),
        server_identity.to_string_lossy().into_owned(),
        "--client-key".into(),
        client_key,
    ]);
    let addr = format!("127.0.0.1:{port}");
    let mut ready = false;
    for _ in 0..100 {
        if TcpStream::connect(&addr).is_ok() {
            ready = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(ready, "multistream server did not accept within bound");

    // Silent stranger: TCP connect, not a byte, held open. The accepted
    // socket now polls at 100 ms so the 5 s handshake deadline in
    // server_handshake actually fires; before the fix read() blocked forever
    // and pinned the single-threaded accept loop.
    let silent = TcpStream::connect(&addr).unwrap();
    thread::sleep(Duration::from_millis(6000));
    assert!(
        server.alive(),
        "multistream server died on a silent TCP stranger"
    );

    let client = bounded_client_output(
        &[
            "multistream".to_string(),
            "--mode".into(),
            "client".into(),
            "--addr".into(),
            addr,
            "--streams".into(),
            "1".into(),
            "--records".into(),
            "1".into(),
            "--bytes".into(),
            "16".into(),
            "--session-window".into(),
            "17".into(),
            "--stream-window".into(),
            "17".into(),
            "--identity".into(),
            client_identity.to_string_lossy().into_owned(),
            "--server-key".into(),
            server_key,
        ],
        Duration::from_secs(10),
    );
    assert!(
        client.status.success(),
        "legitimate multistream client failed behind a silent TCP stranger: stdout={} stderr={}",
        String::from_utf8_lossy(&client.stdout),
        String::from_utf8_lossy(&client.stderr)
    );
    drop(silent);
    let status = server.exit_bounded(Duration::from_secs(10));
    assert!(status.success(), "multistream server did not exit cleanly");
    let _ = fs::remove_file(&server_identity);
    let _ = fs::remove_file(&client_identity);
}
