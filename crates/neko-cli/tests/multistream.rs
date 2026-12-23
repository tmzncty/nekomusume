use neko_crypto::{
    LocalIdentity, RecordContext, ResponderHandshake, TrustPolicy, TrustRecord, TrustStatus,
};
use neko_wire::{NEGOTIATION_VERSION, NegotiationRole, VersionNegotiator};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::Duration,
};

/// Serializes the network tests in this file. Each one picks its port by
/// binding `127.0.0.1:0` and dropping the listener, then spawning a child that
/// binds that port later; with tests running in parallel threads another test's
/// own port pick (or its transient reservation listener) can land on that port
/// in between — observed as `connect` ECONNRESET (a dropped reservation resets
/// its queued connections), `connect: Connection refused` or a peer speaking
/// to the wrong server (`handshake rejected`). Holding this lock for the test
/// duration makes the in-process reserve→spawn→bind handoff exclusive, the
/// same convention as `probe.rs` / `w5_multistream.rs` / `preauth_rejection.rs`.
static PORT_LOCK: Mutex<()> = Mutex::new(());

/// Owns a spawned server child for the whole test and kills + reaps it on drop.
/// Each server test spawns the server, then does client-side work (connect,
/// frame I/O, assertions) before `bounded_wait_with_output` reaps it; a panic
/// anywhere in that window unwinds past the reap. Without this guard the
/// listening server is reparented to init and outlives the test (observed once:
/// a server survived ~19 minutes holding its loopback port). On the normal path
/// the child is already reaped, so the drop-time `kill` returns a harmless error
/// and `wait` returns the cached status.
struct ServerGuard(std::process::Child);

impl std::ops::Deref for ServerGuard {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for ServerGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// H-I4-106: bounded wait+collect for a spawned child. The nominal process
/// duration is behavior under test, not a harness bound. Poll try_wait with
/// a local deadline; on expiry kill and poll-reap so a lifecycle regression
/// becomes bounded failure instead of an unbounded wait_with_output.
fn bounded_wait_with_output(
    child: &mut std::process::Child,
    deadline: Duration,
) -> std::process::Output {
    // H-I4-106: drain both pipes concurrently off-thread so a live child can
    // never deadlock on a full stdout/stderr buffer, and poll try_wait to a
    // local deadline. On expiry kill + bounded reap before returning.
    let mut stdout_child = child.stdout.take().unwrap();
    let mut stderr_child = child.stderr.take().unwrap();
    // H-I4-115: reader completion after child exit is NOT causally bounded by
    // direct-child exit alone — a descendant can hold an inherited writer open
    // past the child exit. Route each drained buffer through a bounded channel
    // so the reader-join is itself deadline-capped.
    let (stdout_tx, stdout_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(1);
    let (stderr_tx, stderr_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(1);
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_child.read_to_end(&mut buf);
        let _ = stdout_tx.send(buf);
    });
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_child.read_to_end(&mut buf);
        let _ = stderr_tx.send(buf);
    });
    let end = std::time::Instant::now() + deadline;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if std::time::Instant::now() >= end {
                    // H-I4-107: kill failure is explicit cleanup error, not a
                    // license to abandon ownership. If kill fails the child may
                    // remain live — panic before the error escapes.
                    if let Err(e) = child.kill() {
                        panic!("kill failed and child exit unproven: {e}");
                    }
                    let reap_end = std::time::Instant::now() + Duration::from_secs(3);
                    loop {
                        match child.try_wait() {
                            Ok(Some(_)) => break,
                            Ok(None) => {
                                assert!(
                                    std::time::Instant::now() < reap_end,
                                    "child did not exit within bound after kill"
                                );
                                std::thread::sleep(Duration::from_millis(10));
                            }
                            Err(e) => {
                                panic!("try_wait failed while child live after kill: {e}");
                            }
                        }
                    }
                    panic!("child did not exit within bound");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                // Exit observation failed — converge ownership via kill +
                // bounded reap before the error escapes.
                if let Err(ke) = child.kill() {
                    panic!("try_wait failed ({e}) and kill failed too: {ke}");
                }
                let reap_end = std::time::Instant::now() + Duration::from_secs(3);
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) => {
                            assert!(
                                std::time::Instant::now() < reap_end,
                                "child did not exit within bound after kill"
                            );
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(e2) => {
                            panic!("try_wait failed ({e}) and reap try_wait failed too: {e2}");
                        }
                    }
                }
                panic!("try_wait failed: {e}");
            }
        }
    };
    // Child exit proven. A descendant may still hold an inherited writer —
    // bound the reader completion with a channel deadline rather than join().

    let stdout = match stdout_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(buf) => buf,
        Err(_) => panic!(
            "bounded_wait_with_output: stdout reader did not complete within bound after child exit — descendant-held pipe suspected"
        ),
    };
    let stderr = match stderr_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(buf) => buf,
        Err(_) => panic!(
            "bounded_wait_with_output: stderr reader did not complete within bound after child exit — descendant-held pipe suspected"
        ),
    };
    std::process::Output {
        status,
        stdout,
        stderr,
    }
}

#[test]
#[cfg(unix)]
fn bounded_wait_with_output_fails_when_server_never_exits() {
    let _port_guard = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // H-I4-106 negative regression: a real multistream server with valid
    // identity on an unused port but NO client must make the bounded wait
    // fail within its deadline, not hang in wait_with_output.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let (server_identity, _server_key) = identity(bin, "no-client-server");
    let (client_identity, client_key) = identity(bin, "no-client-client");
    let server = Command::new(bin)
        .args([
            "multistream",
            "--mode",
            "server",
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--streams",
            "1",
            "--records",
            "1",
            "--bytes",
            "16",
            "--session-window",
            "17",
            "--stream-window",
            "17",
            "--identity",
            server_identity.to_str().unwrap(),
            "--client-key",
            &client_key,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = ServerGuard(server);
    let start = std::time::Instant::now();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        bounded_wait_with_output(&mut server, Duration::from_secs(1))
    }));
    let elapsed = start.elapsed();
    assert!(
        result.is_err(),
        "no-client server must make bounded_wait_with_output panic"
    );
    assert!(
        elapsed < Duration::from_secs(8),
        "bounded wait must fail within bound, elapsed={elapsed:?}"
    );
    let _ = fs::remove_file(server_identity);
    let _ = fs::remove_file(client_identity);
}

fn connect_with_startup_deadline(addr: &str, deadline: Duration) -> TcpStream {
    let deadline_at = std::time::Instant::now() + deadline;
    loop {
        match TcpStream::connect(addr) {
            Ok(stream) => return stream,
            // Not bound yet is the expected startup condition. A reset here is
            // the same startup race seen from the other side (a listener that
            // accepted the SYN and was closed while the connection sat in its
            // backlog, e.g. another fixture's transient reservation socket):
            // it is not a property of the server under test, so retry both
            // until the deadline instead of failing on whichever error the
            // bind race produced.
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                assert!(
                    std::time::Instant::now() < deadline_at,
                    "server did not bind before deadline: {error}"
                );
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("unexpected startup connection error: {error}"),
        }
    }
}

fn identity(bin: &str, name: &str) -> (PathBuf, String) {
    let path = std::env::temp_dir().join(format!("neko-multistream-{name}-{}", std::process::id()));
    let out = Command::new(bin)
        .args(["keygen", "--identity", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let public = String::from_utf8_lossy(&out.stdout)
        .trim()
        .strip_prefix("client_public_key=")
        .unwrap()
        .to_owned();
    (path, public)
}

#[test]
fn bounded_tcp_multistream_loopback_is_ordered_and_json_evidenced() {
    let _port_guard = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let (server_identity, server_key) = identity(bin, "server");
    let (client_identity, client_key) = identity(bin, "client");
    let server = Command::new(bin)
        .args([
            "multistream",
            "--mode",
            "server",
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--streams",
            "3",
            "--records",
            "4",
            "--bytes",
            "17",
            "--session-window",
            "17",
            "--stream-window",
            "17",
            "--identity",
            server_identity.to_str().unwrap(),
            "--client-key",
            &client_key,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = ServerGuard(server);
    thread::sleep(Duration::from_millis(50));
    let client = bounded_client_output(
        Command::new(bin).args([
            "multistream",
            "--mode",
            "client",
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--streams",
            "3",
            "--records",
            "4",
            "--bytes",
            "17",
            "--session-window",
            "17",
            "--stream-window",
            "17",
            "--identity",
            client_identity.to_str().unwrap(),
            "--server-key",
            &server_key,
        ]),
        Duration::from_secs(10),
    );
    assert!(
        client.status.success(),
        "{}",
        String::from_utf8_lossy(&client.stderr)
    );
    let status = bounded_wait_with_output(&mut server, Duration::from_secs(10));
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let evidence = String::from_utf8(client.stdout).unwrap();
    assert!(evidence.contains("\"ok\":true"));
    assert!(evidence.contains("\"streams\":3"));
    assert!(evidence.contains("\"records\":12"));
    assert!(evidence.contains("\"payload_bytes\":204"));
    fn counter(evidence: &str, name: &str) -> u64 {
        evidence
            .split(&format!("\"{name}\":"))
            .nth(1)
            .unwrap()
            .split([',', '}'])
            .next()
            .unwrap()
            .parse()
            .unwrap()
    }
    assert!(counter(&evidence, "window_exhausted") > 0);
    assert_eq!(counter(&evidence, "ack_released"), 12);
    assert_eq!(counter(&evidence, "resumed"), 12);

    // --- server-side contract -------------------------------------------------
    // The test previously checked only the server's EXIT STATUS, so its entire
    // JSON line was unwitnessed: every key name, the `role` value, the `ok`
    // value, the field order and the separators could all change with nothing
    // failing. Its `peer` is the client's ephemeral loopback address, so the
    // line is pinned as an exact prefix and an exact suffix around that one
    // variable field - which still fixes every key, value and separator.
    let server_evidence = String::from_utf8(status.stdout.clone()).unwrap();
    let server_line = server_evidence.trim_end_matches('\n');
    let server_prefix = "{\"ok\":true,\"role\":\"server\",\"peer\":\"";
    let server_suffix = concat!(
        "\",\"streams\":3,\"records_per_stream\":4,\"bytes_per_record\":17,",
        "\"records\":12,\"payload_bytes\":204}"
    );
    assert!(
        server_line.starts_with(server_prefix),
        "server line must open the published envelope: {server_line}"
    );
    assert!(
        server_line.ends_with(server_suffix),
        "server line must carry the published fields, in order: {server_line}"
    );
    let peer = &server_line[server_prefix.len()..server_line.len() - server_suffix.len()];
    assert!(
        peer.strip_prefix("127.0.0.1:")
            .is_some_and(|p| { !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) }),
        "peer must be the loopback address with a numeric port: {peer}"
    );

    // --- client fields the existing assertions skipped -----------------------
    assert!(
        evidence.contains("\"role\":\"client\""),
        "the client line must state its role: {evidence}"
    );
    assert!(
        evidence.contains("\"records_per_stream\":4"),
        "records_per_stream echoes --records: {evidence}"
    );
    assert!(
        evidence.contains("\"bytes_per_record\":17"),
        "bytes_per_record echoes --bytes: {evidence}"
    );
    assert!(
        evidence.contains("\"events\":\"") && evidence.contains("stream_opened"),
        "the events field carries the joined event names: {evidence}"
    );

    let _ = fs::remove_file(server_identity);
    let _ = fs::remove_file(client_identity);
}

/// D078: the runtime event history is a fixed 4096-entry ring. The largest
/// default shape (16 streams × 64 records) emits more events than that, so a
/// tally that re-counts the retained log would silently truncate. The client
/// must report the true AckReleased/Resumed totals and expose the drop count.
#[test]
fn maximal_multistream_shape_keeps_event_tallies_past_the_ring_cap() {
    let _port_guard = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let (server_identity, server_key) = identity(bin, "ring-server");
    let (client_identity, client_key) = identity(bin, "ring-client");
    let shape = [
        "--streams",
        "16",
        "--records",
        "64",
        "--bytes",
        "1",
        "--session-window",
        "16",
        "--stream-window",
        "1",
    ];
    let server = Command::new(bin)
        .args([
            "multistream",
            "--mode",
            "server",
            "--addr",
            &format!("127.0.0.1:{port}"),
        ])
        .args(shape)
        .args(["--identity", server_identity.to_str().unwrap()])
        .args(["--client-key", &client_key])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = ServerGuard(server);
    thread::sleep(Duration::from_millis(50));
    let client = bounded_client_output(
        Command::new(bin)
            .args([
                "multistream",
                "--mode",
                "client",
                "--addr",
                &format!("127.0.0.1:{port}"),
            ])
            .args(shape)
            .args(["--identity", client_identity.to_str().unwrap()])
            .args(["--server-key", &server_key]),
        Duration::from_secs(30),
    );
    assert!(
        client.status.success(),
        "{}",
        String::from_utf8_lossy(&client.stderr)
    );
    let status = bounded_wait_with_output(&mut server, Duration::from_secs(30));
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let evidence = String::from_utf8(client.stdout).unwrap();
    assert!(evidence.contains("\"ok\":true"), "{evidence}");
    assert!(evidence.contains("\"streams\":16"), "{evidence}");
    assert!(evidence.contains("\"records\":1024"), "{evidence}");
    fn counter(evidence: &str, name: &str) -> u64 {
        evidence
            .split(&format!("\"{name}\":"))
            .nth(1)
            .unwrap()
            .split([',', '}'])
            .next()
            .unwrap()
            .parse()
            .unwrap()
    }
    // Every record's positive DeliveryAck emits AckReleased + Resumed.
    assert_eq!(counter(&evidence, "ack_released"), 1024);
    assert_eq!(counter(&evidence, "resumed"), 1024);
    assert!(counter(&evidence, "window_exhausted") > 0);
    // 1 opened + 16 streams + 1024 queue + 1024×3 ack + window_exhausted
    // events were emitted, well past the 4096 ring cap.
    assert!(
        counter(&evidence, "events_dropped") > 0,
        "the drop count must be explicit: {evidence}"
    );
    // The events string field stays the joined names of what the ring kept.
    let events = evidence
        .split("\"events\":\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert_eq!(events.split(',').count(), 4096);

    let _ = fs::remove_file(server_identity);
    let _ = fs::remove_file(client_identity);
}

#[test]
fn unauthorized_client_is_rejected_by_allowlist() {
    let _port_guard = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let (server_identity, server_key) = identity(bin, "negative-server");
    let (allowed_identity, allowed_key) = identity(bin, "allowed");
    let (unauthorized_identity, _) = identity(bin, "unauthorized");
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let server = Command::new(bin)
        .args([
            "multistream",
            "--mode",
            "server",
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--streams",
            "1",
            "--records",
            "1",
            "--bytes",
            "1",
            "--identity",
            server_identity.to_str().unwrap(),
            "--client-key",
            &allowed_key,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = ServerGuard(server);
    thread::sleep(Duration::from_millis(50));
    let client = bounded_client_output(
        Command::new(bin).args([
            "multistream",
            "--mode",
            "client",
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--streams",
            "1",
            "--records",
            "1",
            "--bytes",
            "1",
            "--identity",
            unauthorized_identity.to_str().unwrap(),
            "--server-key",
            &server_key,
        ]),
        Duration::from_secs(10),
    );
    assert!(!client.status.success());
    // P0/F1 (review-2026-10-07 lane-a): the unauthorized handshake must
    // close only that connection — the server stays alive and still serves
    // a legitimate client afterwards.
    let legitimate = bounded_client_output(
        Command::new(bin).args([
            "multistream",
            "--mode",
            "client",
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--streams",
            "1",
            "--records",
            "1",
            "--bytes",
            "1",
            "--identity",
            allowed_identity.to_str().unwrap(),
            "--server-key",
            &server_key,
        ]),
        Duration::from_secs(10),
    );
    assert!(
        legitimate.status.success(),
        "{}",
        String::from_utf8_lossy(&legitimate.stderr)
    );
    let status = bounded_wait_with_output(&mut server, Duration::from_secs(10));
    assert!(status.status.success());
    for path in [server_identity, allowed_identity, unauthorized_identity] {
        let _ = fs::remove_file(path);
    }
}

#[cfg(unix)]
#[test]
fn multistream_identity_and_config_fail_closed_before_network() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let (secure, server_key) = identity(bin, "secure-boundary");
    let permissive = std::env::temp_dir().join(format!(
        "neko-multistream-permissive-{}",
        std::process::id()
    ));
    let link = std::env::temp_dir().join(format!("neko-multistream-link-{}", std::process::id()));
    let absent =
        std::env::temp_dir().join(format!("neko-multistream-absent-{}", std::process::id()));
    for path in [&permissive, &link, &absent] {
        let _ = fs::remove_file(path);
    }
    fs::copy(&secure, &permissive).unwrap();
    fs::set_permissions(&permissive, fs::Permissions::from_mode(0o644)).unwrap();
    let before = fs::read(&permissive).unwrap();
    let rejected = Command::new(bin)
        .args([
            "multistream",
            "--mode",
            "client",
            "--addr",
            "127.0.0.1:40082",
            "--identity",
            permissive.to_str().unwrap(),
            "--server-key",
            &server_key,
        ])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert_eq!(fs::read(&permissive).unwrap(), before);
    assert_eq!(
        fs::metadata(&permissive).unwrap().permissions().mode() & 0o777,
        0o644
    );

    symlink(&secure, &link).unwrap();
    let target_before = fs::read(&secure).unwrap();
    let rejected = Command::new(bin)
        .args([
            "multistream",
            "--mode",
            "client",
            "--addr",
            "127.0.0.1:40082",
            "--identity",
            link.to_str().unwrap(),
            "--server-key",
            &server_key,
        ])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert_eq!(fs::read(&secure).unwrap(), target_before);

    for args in [
        vec![
            "multistream",
            "--mode",
            "client",
            "--addr",
            "not-an-address",
            "--identity",
            absent.to_str().unwrap(),
            "--server-key",
            &server_key,
        ],
        vec![
            "multistream",
            "--mode",
            "client",
            "--addr",
            "127.0.0.1:40082",
            "--identity",
            absent.to_str().unwrap(),
            "--server-key",
            "00",
        ],
    ] {
        let output = Command::new(bin).args(args).output().unwrap();
        assert!(!output.status.success());
        assert!(!absent.exists());
    }

    for path in [&secure, &permissive, &link, &absent] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn multistream_rejects_unbounded_payload_before_connecting() {
    let out = Command::new(env!("CARGO_BIN_EXE_neko-cli"))
        .args([
            "multistream",
            "--mode",
            "client",
            "--streams",
            "17",
            "--addr",
            "192.0.2.1:40082",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("streams outside 1-16"),
        "a bare prefix would let the numbers drift: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
}

const DOMAIN: &[u8] = b"nekomusume/neko-cli/multistream/v1";
const SCOPE: &[u8] = b"neko-cli/multistream";

fn decode_hex(value: &str) -> Vec<u8> {
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
        .collect()
}

fn load_identity(path: &Path) -> LocalIdentity {
    let text = fs::read_to_string(path).unwrap();
    let (private, public) = text.trim().split_once(':').unwrap();
    LocalIdentity::from_keypair(&decode_hex(private), &decode_hex(public)).unwrap()
}

fn frame_read(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut length = [0_u8; 4];
    stream.read_exact(&mut length)?;
    let mut frame = vec![0; u32::from_be_bytes(length) as usize];
    stream.read_exact(&mut frame)?;
    Ok(frame)
}

fn frame_write(stream: &mut TcpStream, frame: &[u8]) {
    stream
        .write_all(&(frame.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(frame).unwrap();
}

/// H-I4-107: run a networked client Command builder under a bounded wait —
/// spawn with piped pipes, then bounded_wait_with_output.
fn bounded_client_output(command: &mut Command, timeout: Duration) -> std::process::Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    bounded_wait_with_output(&mut child, timeout)
}

fn multistream_client(
    bin: &str,
    port: u16,
    identity: &Path,
    server_key: &str,
) -> std::process::Output {
    // H-I4-107: the networked client is a product process under test — its
    // termination cannot be the only oracle. Spawn + bounded wait so a
    // lifecycle regression becomes bounded negative evidence.
    let mut child = Command::new(bin)
        .args([
            "multistream",
            "--mode",
            "client",
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--streams",
            "1",
            "--records",
            "1",
            "--bytes",
            "1",
            "--identity",
            identity.to_str().unwrap(),
            "--server-key",
            server_key,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    bounded_wait_with_output(&mut child, Duration::from_secs(10))
}

fn assert_uniform_handshake_rejection(output: &std::process::Output) {
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "neko: handshake rejected\n"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("\"ok\":true"));
    assert!(!stdout.contains("records"));
}

#[test]
fn executable_rejects_one_byte_different_negotiation_binding_before_session_data() {
    let _port_guard = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let (server_identity_path, server_key) = identity(bin, "binding-server");
    let (client_identity_path, client_key) = identity(bin, "binding-client");
    let server_identity = load_identity(&server_identity_path);
    let client_key = decode_hex(&client_key);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let peer = thread::spawn(move || {
        // H-I4-105: bounded accept + read deadline so a never-connecting or
        // never-framing peer cannot strand the join.
        listener.set_nonblocking(true).unwrap();
        let accept_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let (mut socket, _) = loop {
            match listener.accept() {
                Ok(conn) => break conn,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < accept_deadline,
                        "tcp peer accept timed out"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("tcp peer accept failed: {e}"),
            }
        };
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let hello = frame_read(&mut socket).unwrap();
        let mut negotiation =
            VersionNegotiator::new(NegotiationRole::Server, &[NEGOTIATION_VERSION]).unwrap();
        let response = negotiation.server_accept_hello(&hello).unwrap();
        frame_write(&mut socket, &response);
        let mut binding = negotiation
            .authenticated_binding()
            .unwrap()
            .as_bytes()
            .to_vec();
        binding[0] ^= 1;
        let policy = TrustPolicy::new(vec![TrustRecord {
            version: 1,
            public_key: client_key,
            scope: SCOPE.to_vec(),
            status: TrustStatus::Active,
        }]);
        let handshake = ResponderHandshake::new_with_prologue_binding(
            &server_identity,
            policy,
            DOMAIN,
            &binding,
        )
        .unwrap();
        let first_noise_frame = frame_read(&mut socket).unwrap();
        assert!(
            handshake
                .receive_first(
                    &first_noise_frame,
                    RecordContext {
                        delivery_epoch: 1,
                        key_phase: 0,
                        path_generation: 1,
                        stream_id: 0,
                        direction: 0,
                    },
                )
                .is_err(),
            "a transcript-binding mismatch must fail before SecureSession exists"
        );
        // `receive_first` failed while consuming the first Noise frame, before it
        // could construct a SecureSession or read a ProcessMessage. Closing the
        // peer makes the executable surface its uniform handshake rejection.
    });

    let output = multistream_client(bin, port, &client_identity_path, &server_key);
    assert_uniform_handshake_rejection(&output);
    peer.join().unwrap();
    let _ = fs::remove_file(server_identity_path);
    let _ = fs::remove_file(client_identity_path);
}

#[test]
fn executable_rejects_unsupported_only_negotiation_before_noise_or_data() {
    let _port_guard = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let (server_identity_path, server_key) = identity(bin, "unsupported-server");
    let (client_identity_path, client_key) = identity(bin, "unsupported-client-key");
    let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);
    let server = Command::new(bin)
        .args([
            "multistream",
            "--mode",
            "server",
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--streams",
            "1",
            "--records",
            "1",
            "--bytes",
            "1",
            "--identity",
            server_identity_path.to_str().unwrap(),
            "--client-key",
            &client_key,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = ServerGuard(server);

    let mut socket =
        connect_with_startup_deadline(&format!("127.0.0.1:{port}"), Duration::from_secs(2));
    // A syntactically valid N1 hello whose only offer is unsupported by this executable.
    // The server may reject on the length prefix and close before this write lands
    // (ECONNRESET on the wire) — that is the same terminal outcome the read below
    // accepts, so the write must not fail the test on that race.
    let unsupported = [b'N', b'V', 1, 1, 0, 2];
    let mut unsupported_frame = Vec::with_capacity(4 + unsupported.len());
    unsupported_frame.extend_from_slice(&(unsupported.len() as u32).to_be_bytes());
    unsupported_frame.extend_from_slice(&unsupported);
    match socket.write_all(&unsupported_frame) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        Err(error) => panic!("unexpected unsupported hello write error: {error}"),
    }
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut byte = [0_u8; 1];
    match socket.read(&mut byte) {
        Ok(0) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        Ok(n) => panic!("server emitted {n} byte(s) after unsupported negotiation"),
        Err(error) => panic!("unexpected terminal-close error: {error}"),
    }
    // P0/F1 (review-2026-10-07 lane-a): the unsupported negotiation closes
    // only that connection — the server must stay alive. A bounded liveness
    // observation replaces the old exit-with-code-2 expectation (which was
    // the defect being fixed): the process is still running now.
    if let Some(exit) = server.0.try_wait().unwrap() {
        panic!("server exited {exit} after unsupported negotiation (must survive)");
    }
    let _ = socket.shutdown(std::net::Shutdown::Both);
    // A legitimate client still completes its exchange against the server.
    // `client_identity_path` is already allowlisted by the server.
    let legitimate = bounded_client_output(
        Command::new(bin).args([
            "multistream",
            "--mode",
            "client",
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--streams",
            "1",
            "--records",
            "1",
            "--bytes",
            "1",
            "--identity",
            client_identity_path.to_str().unwrap(),
            "--server-key",
            &server_key,
        ]),
        Duration::from_secs(10),
    );
    assert!(
        legitimate.status.success(),
        "{}",
        String::from_utf8_lossy(&legitimate.stderr)
    );
    let output = bounded_wait_with_output(&mut server, Duration::from_secs(10));
    assert!(output.status.success());
    let _ = fs::remove_file(server_identity_path);
    let _ = fs::remove_file(client_identity_path);
}
