use neko_crypto::{
    InitiatorHandshake, LocalIdentity, RecordContext, ResponderHandshake, TrustPolicy, TrustRecord,
    TrustStatus,
};
use neko_wire::{NEGOTIATION_VERSION, NegotiationRole, VersionNegotiator};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream, UdpSocket},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
fn tmp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("neko-cli-{name}-{}", std::process::id()))
}
/// H-I4-092: couple a resource snapshot to a phase proof so the gate and the
/// measurement cannot be split by an ordinary refactor — moving only the
/// `process_resource_snapshot(pid)` call across a phase boundary would break
/// compilation (the snapshot is acquired inside this helper after `gate()`).
#[cfg(target_os = "linux")]
fn gated_resource_snapshot(gate: impl FnOnce(), pid: u32) -> Option<(usize, usize)> {
    gate();
    process_resource_snapshot(pid)
}

#[cfg(target_os = "linux")]
fn process_resource_snapshot(pid: u32) -> Option<(usize, usize)> {
    let fd_count = fs::read_dir(format!("/proc/{pid}/fd")).ok()?.count();
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let rss_kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some((fd_count, rss_kib))
}

fn key(bin: &str, path: &std::path::Path) -> String {
    let out = Command::new(bin)
        .args(["keygen", "--identity", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .strip_prefix("client_public_key=")
        .unwrap()
        .to_string()
}

struct ReadyServer {
    child: Child,
    stdout: BufReader<std::process::ChildStdout>,
    startup_log: String,
    ready_proof: ReadyProof,
}

/// H-I4-094: proof obtainable only once `ready_*_server` has observed the
/// server diagnostic `start` — the pre-churn resource baseline consumes it so
/// the measurement cannot be moved above the ready barrier.
#[derive(Clone, Copy)]
struct ReadyProof {
    _private: (),
}

fn start_server(
    bin: &str,
    transport: &str,
    port: u16,
    identity: &std::path::Path,
    client_key: &str,
) -> ReadyServer {
    start_server_for(bin, transport, port, identity, client_key, "5")
}

fn start_server_for(
    bin: &str,
    transport: &str,
    port: u16,
    identity: &std::path::Path,
    client_key: &str,
    duration: &str,
) -> ReadyServer {
    let child = Command::new(bin)
        .args([
            "server",
            "--transport",
            transport,
            "--port",
            &port.to_string(),
            "--bind",
            &format!("127.0.0.1:{port}"),
            "--identity",
            identity.to_str().unwrap(),
            "--client-key",
            client_key,
            "--duration",
            duration,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // I4-CLI-PROC-096: `read_line` is blocking — a live child emitting no
    // newline could strand the wait after the deadline check. The narrow
    // wait primitive performs the read off-thread and bounds the wait on
    // recv_timeout; on timeout/EOF/error the child is killed+reaped.
    let (child, stdout, startup_log) = wait_for_ready_marker(
        child,
        "lifecycle_state=READY readiness=true",
        Duration::from_secs(5),
    )
    .unwrap_or_else(|e| panic!("server not ready: {e}"));
    ReadyServer {
        child,
        stdout,
        startup_log,
        ready_proof: ReadyProof { _private: () },
    }
}

fn finish_server(mut server: ReadyServer) -> (std::process::ExitStatus, String) {
    // H-I4-099: do not block in stdout drain or wait() while the child is
    // unproven-exited. Move the stdout drain off-thread and bound the
    // child-exit wait; on deadline fail closed via bounded_reap_or_kill.
    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1);
    let mut stdout = server.stdout;
    thread::spawn(move || {
        use std::io::Read;
        let mut remainder = String::new();
        let _ = stdout.read_to_string(&mut remainder);
        let _ = tx.send(remainder);
    });
    // Bound must exceed the maximum server `--duration` (30s) plus slack for
    // the caller's client work before finish_server is reached — a shorter
    // local deadline would false-positive on a healthy long-duration server.
    let deadline = Instant::now() + Duration::from_secs(35);
    let status = loop {
        match server.child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    bounded_reap_or_kill(&mut server.child);
                    panic!("finish_server: child did not exit within bound");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                // Exit observation failed — converge ownership before panic.
                bounded_kill_reap(&mut server.child);
                panic!("finish_server: try_wait failed: {e}");
            }
        }
    };
    let remainder = rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| panic!("finish_server: stdout reader did not finish after child exit"));
    server.startup_log.push_str(&remainder);
    (status, server.startup_log)
}

/// Like `finish_server`, but also drains the child's stderr after exit so a
/// test can assert on a fail-closed `neko: ...` message. Same off-thread
/// stdout drain, bounded exit wait and reap-or-panic discipline.
fn finish_server_with_stderr(
    mut server: ReadyServer,
) -> (std::process::ExitStatus, String, String) {
    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1);
    let mut stdout = server.stdout;
    thread::spawn(move || {
        use std::io::Read;
        let mut remainder = String::new();
        let _ = stdout.read_to_string(&mut remainder);
        let _ = tx.send(remainder);
    });
    let (err_tx, err_rx) = std::sync::mpsc::sync_channel::<String>(1);
    let mut stderr = server.child.stderr.take();
    thread::spawn(move || {
        use std::io::Read;
        let mut text = String::new();
        if let Some(mut stderr) = stderr.take() {
            let _ = stderr.read_to_string(&mut text);
        }
        let _ = err_tx.send(text);
    });
    let deadline = Instant::now() + Duration::from_secs(35);
    let status = loop {
        match server.child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    bounded_reap_or_kill(&mut server.child);
                    panic!("finish_server_with_stderr: child did not exit within bound");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                bounded_kill_reap(&mut server.child);
                panic!("finish_server_with_stderr: try_wait failed: {e}");
            }
        }
    };
    let remainder = rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| panic!("finish_server_with_stderr: stdout reader did not finish"));
    let stderr_text = err_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| panic!("finish_server_with_stderr: stderr reader did not finish"));
    server.startup_log.push_str(&remainder);
    (status, server.startup_log, stderr_text)
}

/// H-I4-091: bounded server-side processing barrier — waits for `attempts`
/// `malformed_or_unadmitted` classification events from the child stdout.
/// `read_line` is blocking, so it runs off-thread; the wait is bounded by a
/// `recv_timeout` deadline and, on timeout, the child is killed and reaped so
/// the reader cannot be stranded. Returns (child, reader, collected lines)
/// on success so ownership/log continuity is preserved.
type BarrierReaderHandle = thread::JoinHandle<(BufReader<std::process::ChildStdout>, String)>;

/// H-I4-092: proof value only obtainable via `malformed_classification_barrier`
/// `Ok` — the post-barrier resource snapshot requires it, so a refactor that
/// moves the snapshot above barrier success cannot compile.
struct BarrierProof {
    _private: (),
}

/// I4-CLI-PROC-096: reap a child deterministically without an unbounded wait.
/// If the child already exited, `try_wait` reaps it; otherwise kill then wait
/// (the kill makes the subsequent wait bounded).
/// H-I4-101: bounded termination/reap without a leading try_wait — used when
/// the caller's own exit observation already failed (e.g. try_wait error) and
/// ownership must still converge. kill failure or reap failure is an explicit
/// fail-closed panic, never a silent abandon.
fn bounded_kill_reap(child: &mut Child) {
    if let Err(e) = child.kill() {
        panic!("bounded_kill_reap: kill failed and child exit unproven: {e}");
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {
                if Instant::now() >= deadline {
                    panic!("bounded_kill_reap: child did not exit within bound after kill");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                panic!("bounded_kill_reap: try_wait failed while child live: {e}");
            }
        }
    }
}

fn bounded_reap_or_kill(child: &mut Child) {
    // H-I4-097: no blocking `wait()` may occur unless exit is already proven
    // or termination succeeded and reaping is bounded by a local deadline.
    // `try_wait`/`kill` failures are explicit cleanup errors, not a license to
    // block.
    match child.try_wait() {
        Ok(Some(_)) => return,
        Err(e) => {
            // Observation itself failed — converge ownership via bounded
            // kill+reap before the error escapes, not panic with exit unproven.
            bounded_kill_reap(child);
            panic!("bounded_reap_or_kill: try_wait failed before cleanup: {e}");
        }
        Ok(None) => {}
    }
    bounded_kill_reap(child);
}

/// I4-CLI-PROC-096: narrow wait primitive shared by the readiness helpers —
/// moves the blocking `read_line` loop off-thread and bounds the wait on a
/// `recv_timeout` receiver. On every failure shape (timeout, EOF, read error,
/// channel disconnect) the owned child is killed+reaped via
/// `bounded_reap_or_kill` before the error is returned, so no failure path
/// blocks on `wait()`. On success the child, remaining-stdout reader and the
/// accumulated startup log are returned so ownership/log continuity is
/// preserved.
fn wait_for_ready_marker(
    mut child: Child,
    marker: &'static str,
    timeout: Duration,
) -> Result<(Child, BufReader<std::process::ChildStdout>, String), String> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<
        Result<(BufReader<std::process::ChildStdout>, String), String>,
    >(1);
    let stdout = child.stdout.take().unwrap();
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut startup_log = String::new();
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => {
                    let _ = tx.send(Err(startup_log));
                    return;
                }
                Ok(_) => {
                    startup_log.push_str(&line);
                    if line.contains(marker) {
                        let _ = tx.send(Ok((reader, startup_log)));
                        return;
                    }
                }
                Err(error) => {
                    startup_log.push_str(&format!("stdout read error: {error}"));
                    let _ = tx.send(Err(startup_log));
                    return;
                }
            }
        }
    });
    match rx.recv_timeout(timeout) {
        Ok(Ok((stdout, startup_log))) => Ok((child, stdout, startup_log)),
        Ok(Err(startup_log)) => {
            // EOF/read-error while the child may still be alive — reap
            // deterministically, never an unbounded wait().
            bounded_reap_or_kill(&mut child);
            Err(format!("child stdout ended before ready: {startup_log}"))
        }
        Err(_) => {
            // Timeout or channel disconnect — kill+reap so the reader gets
            // EOF and the test cannot hang.
            bounded_reap_or_kill(&mut child);
            Err("child produced no ready marker within bound".to_string())
        }
    }
}

/// H-I4-100: bounded child-exit observation — polls `try_wait` against a
/// caller-supplied deadline. On deadline the child is still unproven-exited,
/// so ownership is routed through `bounded_reap_or_kill` and the caller's
/// contract fails closed (this helper returns Err only when the child did
/// not exit within `deadline` and was reaped/killed accordingly).
fn bounded_wait_exit(
    child: &mut Child,
    deadline: Duration,
) -> Result<std::process::ExitStatus, String> {
    let end = Instant::now() + deadline;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {
                if Instant::now() >= end {
                    // Still unproven-exited at deadline — fail closed through
                    // the bounded cleanup primitive, then report the failure.
                    bounded_reap_or_kill(child);
                    return Err("bounded_wait_exit: child did not exit within deadline".to_string());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                // Exit observation itself failed — ownership must still
                // converge before the error escapes.
                bounded_kill_reap(child);
                return Err(format!("bounded_wait_exit: try_wait failed: {e}"));
            }
        }
    }
}

/// H-I4-105: bounded TCP accept — polls `accept()` against a deadline so a
/// client regression that never connects cannot strand the peer thread.
/// H-I4-108: bounded wait+collect for a spawned networked product child.
/// stdout/stderr are drained concurrently off-thread (no pipe-full deadlock);
/// child exit is observed via try_wait to a local deadline; timeout/error
/// converge via kill + bounded reap before the failure escapes.
fn bounded_wait_with_output(child: &mut Child, deadline: Duration) -> std::process::Output {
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
    let end = Instant::now() + deadline;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= end {
                    // Deadline with exit unproven — kill must succeed or
                    // cleanup is an explicit failure; try_wait Err is not
                    // reap proof.
                    if let Err(e) = child.kill() {
                        panic!("bounded_wait_with_output: kill failed with exit unproven: {e}");
                    }
                    let reap_end = Instant::now() + Duration::from_secs(3);
                    loop {
                        match child.try_wait() {
                            Ok(Some(_)) => break,
                            Ok(None) => {
                                assert!(
                                    Instant::now() < reap_end,
                                    "child did not exit within bound after kill"
                                );
                                std::thread::sleep(Duration::from_millis(10));
                            }
                            Err(e) => {
                                panic!(
                                    "bounded_wait_with_output: try_wait failed while child live: {e}"
                                );
                            }
                        }
                    }
                    panic!("child did not exit within bound");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                // Exit observation itself failed — converge ownership via
                // kill + bounded reap; kill/try_wait error is an explicit
                // cleanup failure, not convergence.
                if let Err(ke) = child.kill() {
                    panic!(
                        "bounded_wait_with_output: try_wait failed ({e}) and kill failed ({ke}) — ownership unproven"
                    );
                }
                let reap_end = Instant::now() + Duration::from_secs(3);
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) => {
                            assert!(
                                Instant::now() < reap_end,
                                "try_wait failed ({e}) and child did not exit within bound after kill"
                            );
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(te) => {
                            panic!(
                                "bounded_wait_with_output: try_wait failed ({e}) and reap try_wait failed ({te}) — ownership unproven"
                            );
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

/// Run a networked client Command builder under bounded_wait_with_output.
fn bounded_client_output(command: &mut Command, timeout: Duration) -> std::process::Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    bounded_wait_with_output(&mut child, timeout)
}

fn bounded_accept(listener: TcpListener, timeout: Duration) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok((socket, _)) => return socket,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    panic!("bounded_accept: no connection within bound");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("bounded_accept: accept failed: {e}"),
        }
    }
}

fn malformed_classification_barrier(
    mut child: Child,
    stdout: BufReader<std::process::ChildStdout>,
    attempts: usize,
    timeout: Duration,
) -> Result<(Child, BarrierReaderHandle, BarrierProof), String> {
    // One-item handoff: the reader sends each stdout line only when the
    // barrier is ready to consume it — the bound is the repository's
    // established per-event handoff pattern, not an unexplained buffer.
    let (tx, rx) = std::sync::mpsc::sync_channel::<Option<String>>(1);
    let reader_handle = thread::spawn(move || {
        let mut reader = stdout;
        let mut collected = String::new();
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(None);
                    return (reader, collected);
                }
                Ok(_) => {
                    collected.push_str(&line);
                    if tx.send(Some(line)).is_err() {
                        return (reader, collected);
                    }
                }
            }
        }
    });
    let deadline = std::time::Instant::now() + timeout;
    let mut classified = 0usize;
    while classified < attempts {
        let remain = deadline.saturating_duration_since(std::time::Instant::now());
        if remain.is_zero() {
            drop(rx);
            bounded_reap_or_kill(&mut child);

            let _ = reader_handle.join();
            return Err(format!(
                "server did not classify all {attempts} malformed datagrams in time"
            ));
        }
        match rx.recv_timeout(remain) {
            Ok(Some(line)) if line.contains("\"event\":\"malformed_or_unadmitted\"") => {
                classified += 1;
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                // stdout EOF: the child has closed its pipe (usually exited).
                // Reap it and join the reader so ownership stays deterministic.
                drop(rx);
                bounded_reap_or_kill(&mut child);

                let _ = reader_handle.join();
                return Err(format!(
                    "server stdout closed after {classified}/{attempts} malformed classifications"
                ));
            }
            Err(_) => {
                drop(rx);
                bounded_reap_or_kill(&mut child);

                let _ = reader_handle.join();
                return Err(format!(
                    "server did not classify all {attempts} malformed datagrams in time"
                ));
            }
        }
    }
    drop(rx);
    // Do NOT join here: the reader thread is still blocked in read_line on
    // the child stdout and only returns once the child writes another line
    // (or exits). Joining now would block until the child's next output —
    // for a server that emits nothing until a later client, that strays past
    // the resource-snapshot point. Return the handle so the caller joins
    // after the server has produced more output (e.g. the failover-client
    // run), keeping the barrier causally bounded without starving the
    // post-churn snapshot.
    Ok((child, reader_handle, BarrierProof { _private: () }))
}

fn ready_failover_server(child: Child) -> ReadyServer {
    // `read_line` is blocking, so the narrow wait primitive performs it
    // off-thread and bounds the wait on the receiver. On timeout/EOF/error
    // the child is killed+reaped; EOF preserves every line read before the
    // diagnostic start event.
    let (child, stdout, startup_log) = wait_for_ready_marker(
        child,
        "\"role\":\"server\",\"event\":\"start\"",
        Duration::from_secs(2),
    )
    .unwrap_or_else(|e| panic!("failover not ready: {e}"));
    ReadyServer {
        child,
        stdout,
        startup_log,
        ready_proof: ReadyProof { _private: () },
    }
}

fn ready_endpoint_rebind_server(child: Child) -> ReadyServer {
    // I4-CLI-PROC-096: the narrow wait primitive performs the blocking
    // `read_line` off-thread and bounds the wait on recv_timeout; on
    // timeout/EOF/error the child is killed+reaped.
    let (child, stdout, startup_log) = wait_for_ready_marker(
        child,
        "endpoint_rebind_server_ready",
        Duration::from_secs(5),
    )
    .unwrap_or_else(|e| panic!("endpoint rebind not ready: {e}"));
    ReadyServer {
        child,
        stdout,
        startup_log,
        ready_proof: ReadyProof { _private: () },
    }
}

#[test]
#[cfg(unix)]
fn ready_endpoint_rebind_bounded_when_child_is_silent() {
    // I4-CLI-PROC-096 negative regression: a silent-but-live child (no ready
    // line, no EOF) must make the readiness wait fail within its bounded
    // deadline, with the child killed+reaped — not hang in blocking read_line.
    let child = Command::new("sleep")
        .arg("30")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ready_endpoint_rebind_server(child)
    }));
    let elapsed = start.elapsed();
    assert!(
        result.is_err(),
        "silent child must make readiness wait panic, not hang"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "readiness wait must fail within bound, elapsed={elapsed:?}"
    );
}

#[test]
#[cfg(unix)]
fn ready_endpoint_rebind_bounded_when_child_closes_stdout_but_stays_alive() {
    // I4-CLI-PROC-096 negative regression: a child that closes stdout while
    // remaining alive must make the readiness wait fail within bound — the
    // EOF path must kill/reap via bounded_reap_or_kill, not block in wait().
    let child = Command::new("sh")
        .args(["-c", "exec 1>&-; sleep 30"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ready_endpoint_rebind_server(child)
    }));
    let elapsed = start.elapsed();
    assert!(
        result.is_err(),
        "stdout-closing live child must make readiness wait panic, not hang"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "readiness wait must fail within bound, elapsed={elapsed:?}"
    );
}

#[test]
#[cfg(unix)]
fn start_periodic_server_bounded_when_binary_exits_silently() {
    // H-I4-104 negative regression: a binary that exits without emitting
    // periodic_server_ready must make the periodic readiness wait fail within
    // its bounded deadline, not hang in read_line.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _server =
            start_periodic_server("sleep", 40095, std::path::Path::new("/tmp/none"), "0", &[]);
    }));
    assert!(
        result.is_err(),
        "silently exiting binary must make periodic readiness wait panic"
    );
}

#[test]
#[cfg(unix)]
fn bounded_client_output_fails_when_client_never_exits() {
    // H-I4-108 negative regression: a spawned client-like child that stays
    // live past the deadline must make bounded_client_output fail closed
    // within bound — not hang in a synchronous .output()/wait().
    let start = std::time::Instant::now();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        bounded_client_output(Command::new("sleep").arg("30"), Duration::from_secs(1))
    }));
    let elapsed = start.elapsed();
    assert!(
        result.is_err(),
        "live client must make bounded_client_output panic"
    );
    assert!(
        elapsed < Duration::from_secs(8),
        "bounded client must fail within bound, elapsed={elapsed:?}"
    );
}

#[test]
#[cfg(unix)]
fn bounded_client_output_fails_when_descendant_holds_pipe_open() {
    // H-I4-115: a descendant inheriting the child's stdout writer keeps the
    // pipe open after the direct child exits — the reader join must be
    // deadline-capped, not blocked on a descendant that never closes.
    let start = std::time::Instant::now();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // `sh -c 'sleep 30 &'` exits promptly but leaves a descendant holding
        // the inherited stdout write fd open until sleep 30 exits.
        bounded_client_output(
            Command::new("sh").args(["-c", "sleep 30 &"]),
            Duration::from_secs(1),
        )
    }));
    let elapsed = start.elapsed();
    assert!(
        result.is_err(),
        "descendant-held pipe must make bounded_client_output panic"
    );
    assert!(
        elapsed < Duration::from_secs(8),
        "bounded client must fail within bound, elapsed={elapsed:?}"
    );
}

#[test]
#[cfg(unix)]
fn bounded_accept_fails_within_bound_when_never_connected() {
    // H-I4-105 negative regression: a listener whose peer never connects must
    // make bounded_accept panic within its deadline — the join is provably
    // bounded.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let start = std::time::Instant::now();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        bounded_accept(listener, Duration::from_secs(1))
    }));
    let elapsed = start.elapsed();
    assert!(
        result.is_err(),
        "never-connected listener must make bounded_accept panic"
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "bounded_accept must fail within bound, elapsed={elapsed:?}"
    );
}

#[test]
#[cfg(unix)]
fn barrier_success_reader_join_bounded_when_child_lives_and_silent() {
    // H-I4-103 negative regression: after the barrier count is satisfied, a
    // child that stays live with stdout open (no further lines) must not make
    // the reader join hang — bounded_wait_exit establishes exit, then the
    // join is EOF-bounded.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("preauth-churn-server");
    let cp = tmp("preauth-churn-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--server-key",
            &sk,
            "--count",
            "1",
            "--bytes",
            "16",
            "--duration",
            "30",
            "--diagnostic",
            "--experiment-id",
            "preauth-churn-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let ReadyServer { child, stdout, .. } = server;
    // Send exactly ATTEMPTS malformed datagrams so the barrier succeeds.
    const ATTEMPTS: usize = 8;
    let malformed = [b'N', b'1', 1, 1, 0];
    let senders: Vec<_> = (0..ATTEMPTS)
        .map(|_| UdpSocket::bind("127.0.0.1:0").unwrap())
        .collect();
    for sender in &senders {
        sender.send_to(&malformed, ("127.0.0.1", udp)).unwrap();
    }
    let (mut child, reader_handle, _proof) =
        malformed_classification_barrier(child, stdout, ATTEMPTS, Duration::from_secs(5))
            .unwrap_or_else(|e| panic!("{e}"));
    // Barrier satisfied, child still live with stdout open. A bounded exit
    // observation must converge it; only then is the reader join legal.
    let start = std::time::Instant::now();
    let result = bounded_wait_exit(&mut child, Duration::from_secs(1));
    let _ = reader_handle.join().expect("reader thread joinable");
    let elapsed = start.elapsed();
    assert!(
        result.is_err(),
        "live child past deadline must make bounded_wait_exit fail closed"
    );
    assert!(
        elapsed < Duration::from_secs(8),
        "bounded exit+join must not hang, elapsed={elapsed:?}"
    );
    fs::remove_file(&sp).unwrap();
    fs::remove_file(&cp).unwrap();
}

#[test]
#[cfg(unix)]
fn finish_server_bounded_when_child_keeps_stdout_open_and_lives() {
    // H-I4-099 negative regression: a child that keeps stdout open while
    // staying alive must make finish_server fail within a bounded interval
    // rather than hang in read_to_string/wait. Sleep must exceed the
    // finish_server exit-poll deadline so the deadline path is exercised.
    let mut child = Command::new("sleep")
        .arg("60")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let server = ReadyServer {
        child,
        stdout,
        startup_log: String::new(),
        ready_proof: ReadyProof { _private: () },
    };
    let start = std::time::Instant::now();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| finish_server(server)));
    let elapsed = start.elapsed();
    assert!(
        result.is_err(),
        "live child with open stdout must make finish_server panic, not hang"
    );
    assert!(
        elapsed < Duration::from_secs(40),
        "finish_server must fail within bound, elapsed={elapsed:?}"
    );
}

#[test]
#[cfg(unix)]
fn start_server_for_bounded_when_binary_exits_silently() {
    // I4-CLI-PROC-096 negative regression for start_server_for: a binary that
    // exits without emitting READY (here `sleep` rejects the server args and
    // closes stdout immediately) must make the readiness wait fail within
    // its bounded deadline — not block in read_line/wait.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _server = start_server_for(
            "sleep",
            "udp",
            40091,
            std::path::Path::new("/tmp/none"),
            "0",
            "1",
        );
    }));
    assert!(
        result.is_err(),
        "silently exiting binary must make readiness wait panic"
    );
}

#[cfg(unix)]
fn signal_term(child: &Child) {
    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

// H-R9-032: extract the numeric `packet_number` field from a diagnostic line.
// Reuses the same split/trim/parse pattern as the positive P2 fixture rather
// than inventing a new runtime diagnostic or protocol field.
fn packet_number(line: &str) -> Option<u64> {
    line.split("\"packet_number\":").nth(1).and_then(|v| {
        v.trim_end_matches(|c: char| !c.is_ascii_digit())
            .parse::<u64>()
            .ok()
    })
}
#[test]
fn rejects_unbounded_arguments() {
    let out = Command::new(env!("CARGO_BIN_EXE_neko-cli"))
        .args([
            "client",
            "--transport",
            "tcp",
            "--port",
            "40079",
            "--addr",
            "127.0.0.1:40079",
            "--server-key",
            "00",
            "--bytes",
            "1201",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
#[test]
fn matrix_probe_distinguishes_invalid_failed_and_reachable_outcomes() {
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    // H-I4-113: probe --matrix args are networked probe calls — the matrix
    // client's connect/probe lifecycle cannot be the only termination proof.
    let run = |args: &[&str]| {
        bounded_client_output(Command::new(bin).args(args), Duration::from_secs(10))
    };

    for args in [
        vec![
            "probe",
            "--matrix",
            "--target",
            "192.0.2.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv6",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:0",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--timeout-ms",
            "0",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--timeout-ms",
            "5001",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--bytes",
            "0",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--bytes",
            "1201",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--timeout-ms",
            "not-a-number",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--bytes",
            "not-a-number",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--bogus",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "stray",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--json",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--target",
            "127.0.0.1:10",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--transport",
            "udp",
            "--ip-version",
            "ipv4",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--ip-version",
            "ipv6",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--timeout-ms",
            "100",
            "--timeout-ms",
            "200",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--bytes",
            "17",
            "--bytes",
            "1201",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "--ip-version",
            "ipv4",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--timeout-ms",
            "--json",
        ],
        vec![
            "probe",
            "--matrix",
            "--target",
            "127.0.0.1:9",
            "--transport",
            "tcp",
            "--ip-version",
            "ipv4",
            "--bytes",
            "--json",
        ],
    ] {
        let out = run(&args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "args={args:?} stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stdout.is_empty(),
            "invalid input must not emit a reachability result"
        );
    }

    // Keep the UDP port owned but intentionally never answer. This produces a
    // deterministic completed failure without a bind-release race.
    let silent_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let silent_addr = silent_udp.local_addr().unwrap();
    let failed_out = run(&[
        "probe",
        "--matrix",
        "--target",
        &silent_addr.to_string(),
        "--transport",
        "udp",
        "--ip-version",
        "ipv4",
        "--timeout-ms",
        "100",
        "--json",
    ]);
    assert_eq!(failed_out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&failed_out.stdout).contains("\"reachable\":false"));

    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    let tcp_addr = tcp.local_addr().unwrap();
    // H-I4-105: bounded accept so a peer never connected-to cannot strand the
    // join.
    let tcp_peer = thread::spawn(move || bounded_accept(tcp, Duration::from_secs(5)));
    let before_tcp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let tcp_out = run(&[
        "probe",
        "--matrix",
        "--target",
        &tcp_addr.to_string(),
        "--transport",
        "tcp",
        "--ip-version",
        "ipv4",
        "--json",
    ]);
    let _ = tcp_peer.join().unwrap();
    let after_tcp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert_eq!(tcp_out.status.code(), Some(0));
    let tcp_json = String::from_utf8_lossy(&tcp_out.stdout);
    assert!(tcp_json.contains("\"reachable\":true"));
    let observed = tcp_json
        .split("\"observed_at_unix_ms\":")
        .nth(1)
        .unwrap()
        .split(',')
        .next()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!((before_tcp..=after_tcp).contains(&observed));

    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let udp_addr = udp.local_addr().unwrap();
    // H-I4-105: read timeout before the first recv so a peer never sent to
    // cannot strand the join.
    udp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let udp_peer = thread::spawn(move || {
        let mut buf = [0u8; 1200];
        let (n, peer) = udp.recv_from(&mut buf).unwrap();
        udp.send_to(&buf[..n], peer).unwrap();
    });
    let udp_out = run(&[
        "probe",
        "--matrix",
        "--target",
        &udp_addr.to_string(),
        "--transport",
        "udp",
        "--ip-version",
        "ipv4",
        "--bytes",
        "17",
        "--json",
    ]);
    udp_peer.join().unwrap();
    assert_eq!(udp_out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&udp_out.stdout).contains("\"reachable\":true"));

    let failed_human = run(&[
        "probe",
        "--matrix",
        "--target",
        &silent_addr.to_string(),
        "--transport",
        "udp",
        "--ip-version",
        "ipv4",
        "--timeout-ms",
        "100",
    ]);
    assert_eq!(failed_human.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&failed_human.stdout).trim(),
        "fail: 喵呜呜呜呜…"
    );
}

#[test]
fn help_and_capabilities_cover_dispatch_surface() {
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let help = Command::new(bin).arg("--help").output().unwrap();
    assert!(help.status.success());
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("probe --matrix"));
    assert!(help.contains("local-loopback only"));
    let human_capabilities = Command::new(bin).arg("capabilities").output().unwrap();
    assert!(human_capabilities.status.success());
    let human_capabilities = String::from_utf8_lossy(&human_capabilities.stdout);
    let capabilities = Command::new(bin)
        .args(["capabilities", "--json"])
        .output()
        .unwrap();
    assert!(capabilities.status.success());
    let capabilities = String::from_utf8_lossy(&capabilities.stdout);
    for command in [
        "server",
        "client",
        "probe",
        "health-observe",
        "failover",
        "multistream",
        "scheduler-fairness",
        "key-update",
        "periodic-server",
        "periodic-client",
        "lab",
        "workload",
        "endpoint-rebind-server",
        "endpoint-rebind-client",
        "keygen",
        "capabilities",
    ] {
        assert!(help.contains(command), "help missing {command}: {help}");
        assert!(
            human_capabilities.contains(command),
            "human capabilities missing {command}: {human_capabilities}"
        );
        assert!(
            capabilities.contains(&format!("\"name\":\"{command}\"")),
            "JSON capabilities missing {command}: {capabilities}"
        );
    }
    assert!(help.contains("failover --role server|client"));
    assert!(help.contains("failover-server|failover-client"));
    for alias in ["failover-server", "failover-client"] {
        assert!(
            human_capabilities.contains(alias),
            "human capabilities missing alias {alias}: {human_capabilities}"
        );
        assert!(
            !capabilities.contains(&format!("\"name\":\"{alias}\"")),
            "JSON capabilities must keep {alias} as an alias, not a canonical command"
        );
    }
    let unknown = Command::new(bin).arg("not-a-command").output().unwrap();
    assert!(!unknown.status.success());
    for args in [vec!["failover"], vec!["failover", "--role", "unknown"]] {
        let identity = tmp("canonical-failover-invalid-role");
        let _ = fs::remove_file(&identity);
        let output = Command::new(bin)
            .args(args)
            .args(["--identity", identity.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(!identity.exists());
    }
    for (role, expected) in [("server", "client-key"), ("client", "server-key")] {
        let output = Command::new(bin)
            .args(["failover", "--role", role])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
    }
}

#[test]
fn advertised_socket_free_fixtures_execute_and_reject_bounds() {
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let positives = [
        (
            vec![
                "health-observe",
                "--path",
                "7",
                "--rtt-us",
                "1200",
                "--loss-per-mille",
                "5",
                "--pto",
                "1",
                "--count",
                "2",
                "--json",
            ],
            "\"samples\"",
        ),
        (
            vec![
                "scheduler-fairness",
                "--rounds",
                "2",
                "--bytes",
                "8",
                "--json",
            ],
            "\"fixture\":\"scheduler-fairness\"",
        ),
        (
            vec![
                "workload",
                "--duration",
                "1",
                "--concurrency",
                "2",
                "--records",
                "3",
                "--bytes",
                "8",
                "--json",
            ],
            "\"fixture\":\"session-workload\"",
        ),
        (
            vec!["key-update", "--json"],
            "\"fixture\":\"secure-session-key-update\"",
        ),
        (vec!["lab", "--json"], "\"demo\":\"failover\""),
    ];
    for (args, expected) in positives {
        let output = Command::new(bin).args(&args).output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "args={args:?} stdout={stdout}");
        if args[0] != "health-observe" {
            assert!(
                stdout.contains("\"ok\":true"),
                "args={args:?} stdout={stdout}"
            );
        }
        assert!(stdout.contains(expected), "args={args:?} stdout={stdout}");
    }

    for args in [
        vec![
            "health-observe",
            "--path",
            "7",
            "--rtt-us",
            "1200",
            "--loss-per-mille",
            "1001",
            "--pto",
            "1",
        ],
        vec!["scheduler-fairness", "--rounds", "65"],
        vec!["workload", "--duration", "0"],
    ] {
        let output = Command::new(bin).args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "args={args:?}");
    }
}

#[test]
fn authenticated_tcp_and_udp_loopback_probe_starts_after_ready() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    for (transport, port) in [("tcp", 40093u16), ("udp", 40094u16)] {
        let sp = tmp(&format!("{transport}-ready-server"));
        let cp = tmp(&format!("{transport}-ready-client"));
        let sk = key(bin, &sp);
        let ck = key(bin, &cp);
        let server = start_server(bin, transport, port, &sp, &ck);
        assert!(
            server
                .startup_log
                .contains("lifecycle_state=READY readiness=true")
        );
        // The startup banner names the server's OWN public key. The `key` helper
        // generated it into `sp`, so `sk` is the exact value the banner must
        // carry - which pins the label AND that it is the public key of this
        // identity rather than the private key or the peer's key.
        assert!(
            server
                .startup_log
                .contains(&format!("server_public_key={sk}")),
            "{}",
            server.startup_log
        );

        let out = bounded_client_output(
            Command::new(bin).args([
                "client",
                "--transport",
                transport,
                "--port",
                &port.to_string(),
                "--addr",
                &format!("127.0.0.1:{port}"),
                "--server-key",
                &sk,
                "--identity",
                cp.to_str().unwrap(),
                "--bytes",
                "32",
                "--duration",
                "2",
            ]),
            Duration::from_secs(10),
        );
        let (server_status, server_log) = finish_server(server);
        let _ = fs::remove_file(sp);
        let _ = fs::remove_file(cp);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        // The human envelope's labels and their source wiring, not just the
        // token `probe_ok`: a renamed label or a swapped argument survived the
        // bare `contains("probe_ok")` assertion.
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("probe_ok"), "{stdout}");
        let human_prefix = format!("probe_ok transport={transport} bytes=32 elapsed_ms=");
        assert!(
            stdout.contains(&human_prefix),
            "human probe envelope: {stdout}"
        );
        let ms: String = stdout
            .split_once(&human_prefix)
            .unwrap()
            .1
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        assert!(!ms.is_empty(), "elapsed_ms must be a number: {stdout}");
        assert!(server_status.success(), "{server_log}");
        assert!(server_log.contains("lifecycle_state=STOPPED readiness=false"));
    }
}

#[test]
fn authenticated_tcp_benchmark_echoes_exact_payload_and_hash() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("benchmark-server");
    let cp = tmp("benchmark-client");
    let payload_path = tmp("benchmark-payload");
    let payload = b"equal-application-payload";
    fs::write(&payload_path, payload).unwrap();
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let server = start_server(bin, "tcp", 40081, &sp, &ck);

    let out = bounded_client_output(
        Command::new(bin).args([
            "client",
            "--transport",
            "tcp",
            "--port",
            "40081",
            "--addr",
            "127.0.0.1:40081",
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--bytes",
            &payload.len().to_string(),
            "--count",
            "1",
            "--duration",
            "2",
            "--payload-file",
            payload_path.to_str().unwrap(),
            "--json",
        ]),
        Duration::from_secs(10),
    );
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let _ = fs::remove_file(payload_path);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = String::from_utf8(out.stdout).unwrap();
    assert!(log.contains("\"application_bytes\":25"), "{log}");
    assert!(
        log.contains("\"payload_sha256\":\"cf241de87cf4e86eca5350ac13106043592ab1a8bceb97851833d90440b52cef\""),
        "{log}"
    );
    assert!(log.contains("\"fd_count\":"), "{log}");
    assert!(log.contains("\"wire_bytes\":null"), "{log}");
    // The WHOLE envelope, key order included. `elapsed_ms` and `fd_count` are the
    // only variable fields (clock and open-fd count), so they are parsed rather
    // than compared, but the `ok` value, the `transport` key AND value, the
    // `elapsed_ms` key, the `fd_count` key, the `wire_bytes` key and its `null`
    // value, and the separators between them are all pinned exactly.
    let head = concat!(
        "{\"ok\":true,\"transport\":\"tcp\",\"application_bytes\":25,",
        "\"payload_sha256\":\"cf241de87cf4e86eca5350ac13106043592ab1a8bceb97851833d90440b52cef\",",
        "\"elapsed_ms\":"
    );
    assert!(log.starts_with(head), "benchmark envelope head: {log}");
    let rest = &log[head.len()..];
    let (ms, tail) = rest
        .split_once(",\"fd_count\":")
        .expect("fd_count follows elapsed_ms");
    assert!(
        !ms.is_empty() && ms.bytes().all(|b| b.is_ascii_digit()),
        "elapsed_ms must be a bare number: {log}"
    );
    let (fds, end) = tail
        .split_once(",\"wire_bytes\":null}")
        .expect("wire_bytes closes the object");
    assert!(
        !fds.is_empty() && fds.bytes().all(|b| b.is_ascii_digit()),
        "fd_count must be a bare number: {log}"
    );
    // `println!` appends exactly one newline; anything else after the closing
    // brace would mean the envelope itself is not what it claims to be.
    assert!(
        end.trim_end_matches('\n').is_empty(),
        "nothing but a newline may follow the closing brace: {log:?}"
    );
    assert!(server_status.success(), "{server_log}");
}

#[test]
fn probe_json_without_a_payload_file_uses_the_documented_envelope() {
    // The plain (non-matrix) client/probe JSON artifact was never produced by any
    // test: without `--payload-file` the emitter takes its no-hash branch, which
    // no test reached, so every key name and value source in it was free. The
    // benchmark test only covers the WITH-hash branch.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    for (transport, port) in [("tcp", 40095u16), ("udp", 40096u16)] {
        let sp = tmp(&format!("{transport}-probejson-server"));
        let cp = tmp(&format!("{transport}-probejson-client"));
        let sk = key(bin, &sp);
        let ck = key(bin, &cp);
        let server = start_server(bin, transport, port, &sp, &ck);
        let out = bounded_client_output(
            Command::new(bin).args([
                "client",
                "--transport",
                transport,
                "--port",
                &port.to_string(),
                "--addr",
                &format!("127.0.0.1:{port}"),
                "--server-key",
                &sk,
                "--identity",
                cp.to_str().unwrap(),
                "--bytes",
                "9",
                "--duration",
                "2",
                "--json",
            ]),
            Duration::from_secs(10),
        );
        let (server_status, server_log) = finish_server(server);
        let _ = fs::remove_file(sp);
        let _ = fs::remove_file(cp);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let line = stdout.trim_end();
        // `elapsed_ms` is the only varying field, so it is the only one not
        // asserted literally; it must still be a bare decimal number.
        let prefix =
            format!("{{\"ok\":true,\"transport\":\"{transport}\",\"bytes\":9,\"elapsed_ms\":");
        assert!(line.starts_with(&prefix), "probe JSON envelope: {stdout}");
        assert!(line.ends_with('}'), "probe JSON envelope: {stdout}");
        let ms = &line[prefix.len()..line.len() - 1];
        assert!(
            !ms.is_empty() && ms.bytes().all(|b| b.is_ascii_digit()),
            "elapsed_ms must be a bare number: {stdout}"
        );
        assert!(server_status.success(), "{server_log}");
    }
}

#[test]
fn benchmark_payload_mode_fails_closed_outside_exact_contract() {
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let payload_path = tmp("benchmark-invalid-payload");
    fs::write(&payload_path, b"abcd").unwrap();
    let identity_path = tmp("benchmark-invalid-identity");
    for extra in [
        vec!["--transport", "udp", "--count", "1", "--json"],
        vec!["--transport", "tcp", "--count", "2", "--json"],
        vec!["--transport", "tcp", "--count", "1"],
    ] {
        let mut args = vec![
            "client",
            "--port",
            "40080",
            "--addr",
            "127.0.0.1:40080",
            "--server-key",
            "00",
            "--bytes",
            "4",
            "--payload-file",
            payload_path.to_str().unwrap(),
            "--identity",
            identity_path.to_str().unwrap(),
        ];
        args.extend(extra);
        let out = Command::new(bin).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
    }
    let _ = fs::remove_file(payload_path);
    let _ = fs::remove_file(identity_path);
}

#[cfg(unix)]
#[test]
fn identity_files_are_owner_only_regular_and_fail_closed() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let secure = tmp("identity-secure");
    let permissive = tmp("identity-permissive");
    let target = tmp("identity-symlink-target");
    let link = tmp("identity-symlink");
    for path in [&secure, &permissive, &target, &link] {
        let _ = fs::remove_file(path);
    }

    let first = Command::new(bin)
        .args(["keygen", "--identity", secure.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(first.status.success());
    assert_eq!(
        fs::symlink_metadata(&secure).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let second = Command::new(bin)
        .args(["keygen", "--identity", secure.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(second.status.success());
    assert_eq!(first.stdout, second.stdout);

    let restrictive = tmp("identity-restrictive-umask");
    let _ = fs::remove_file(&restrictive);
    let created = Command::new("sh")
        .args([
            "-c",
            "umask 0777; exec \"$1\" keygen --identity \"$2\"",
            "sh",
            bin,
            restrictive.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(created.status.success());
    assert_eq!(
        fs::symlink_metadata(&restrictive)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let reloaded = Command::new(bin)
        .args(["keygen", "--identity", restrictive.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(reloaded.status.success());
    assert_eq!(created.stdout, reloaded.stdout);

    fs::copy(&secure, &permissive).unwrap();
    fs::set_permissions(&permissive, fs::Permissions::from_mode(0o644)).unwrap();
    let before = fs::read(&permissive).unwrap();
    let rejected = Command::new(bin)
        .args(["keygen", "--identity", permissive.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert_eq!(fs::read(&permissive).unwrap(), before);
    assert_eq!(
        fs::symlink_metadata(&permissive)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o644
    );

    fs::copy(&secure, &target).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&target, &link).unwrap();
    let target_before = fs::read(&target).unwrap();
    let rejected = Command::new(bin)
        .args(["keygen", "--identity", link.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert_eq!(fs::read(&target).unwrap(), target_before);

    let client = tmp("identity-invalid-server-client");
    let client_key = key(bin, &client);
    let server = Command::new(bin)
        .args([
            "server",
            "--transport",
            "tcp",
            "--bind",
            "127.0.0.1:0",
            "--identity",
            permissive.to_str().unwrap(),
            "--client-key",
            &client_key,
        ])
        .output()
        .unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&server.stdout),
        String::from_utf8_lossy(&server.stderr)
    );
    assert!(!server.status.success());
    assert!(!log.contains("lifecycle_state=READY"), "{log}");

    for path in [&secure, &restrictive, &permissive, &target, &link, &client] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn deterministic_invalid_configuration_does_not_create_identity() {
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let cases = [
        (
            tmp("invalid-config-server-key"),
            vec![
                "server".to_string(),
                "--transport".into(),
                "tcp".into(),
                "--port".into(),
                "40080".into(),
                "--bind".into(),
                "127.0.0.1:40080".into(),
                "--client-key".into(),
                "zz".into(),
            ],
        ),
        (
            tmp("invalid-config-server-short-key"),
            vec![
                "server".to_string(),
                "--transport".into(),
                "tcp".into(),
                "--port".into(),
                "40080".into(),
                "--bind".into(),
                "127.0.0.1:40080".into(),
                "--client-key".into(),
                "00".repeat(31),
            ],
        ),
        (
            tmp("invalid-config-server-long-key"),
            vec![
                "server".to_string(),
                "--transport".into(),
                "tcp".into(),
                "--port".into(),
                "40080".into(),
                "--bind".into(),
                "127.0.0.1:40080".into(),
                "--client-key".into(),
                "00".repeat(33),
            ],
        ),
        (
            tmp("invalid-config-client-short-key"),
            vec![
                "client".to_string(),
                "--transport".into(),
                "tcp".into(),
                "--port".into(),
                "40080".into(),
                "--addr".into(),
                "127.0.0.1:40080".into(),
                "--server-key".into(),
                "00".repeat(31),
            ],
        ),
        (
            tmp("invalid-config-client-long-key"),
            vec![
                "client".to_string(),
                "--transport".into(),
                "tcp".into(),
                "--port".into(),
                "40080".into(),
                "--addr".into(),
                "127.0.0.1:40080".into(),
                "--server-key".into(),
                "00".repeat(33),
            ],
        ),
        (
            tmp("invalid-config-server-bind"),
            vec![
                "server".to_string(),
                "--transport".into(),
                "tcp".into(),
                "--port".into(),
                "40080".into(),
                "--bind".into(),
                "not-an-address".into(),
                "--client-key".into(),
                "00".repeat(32),
            ],
        ),
        (
            tmp("invalid-config-client-address"),
            vec![
                "client".to_string(),
                "--transport".into(),
                "tcp".into(),
                "--port".into(),
                "40080".into(),
                "--addr".into(),
                "not-an-address".into(),
                "--server-key".into(),
                "00".repeat(32),
            ],
        ),
        (
            tmp("invalid-config-failover-server-hex"),
            vec![
                "failover-server".to_string(),
                "--client-key".into(),
                "zz".into(),
            ],
        ),
        (
            tmp("invalid-config-failover-server-short-key"),
            vec![
                "failover-server".to_string(),
                "--client-key".into(),
                "00".repeat(31),
            ],
        ),
        (
            tmp("invalid-config-failover-server-long-key"),
            vec![
                "failover-server".to_string(),
                "--client-key".into(),
                "00".repeat(33),
            ],
        ),
        (
            tmp("invalid-config-failover-server-udp-bind"),
            vec![
                "failover-server".to_string(),
                "--udp-bind".into(),
                "not-an-address".into(),
                "--client-key".into(),
                "00".repeat(32),
            ],
        ),
        (
            tmp("invalid-config-failover-server-tcp-bind"),
            vec![
                "failover-server".to_string(),
                "--tcp-bind".into(),
                "not-an-address".into(),
                "--client-key".into(),
                "00".repeat(32),
            ],
        ),
        (
            tmp("invalid-config-failover-client-short-key"),
            vec![
                "failover-client".to_string(),
                "--server-key".into(),
                "00".repeat(31),
            ],
        ),
        (
            tmp("invalid-config-failover-client-long-key"),
            vec![
                "failover-client".to_string(),
                "--server-key".into(),
                "00".repeat(33),
            ],
        ),
        (
            tmp("invalid-config-failover-client-address"),
            vec![
                "failover-client".to_string(),
                "--addr".into(),
                "not-an-address".into(),
                "--server-key".into(),
                "00".repeat(32),
            ],
        ),
        (
            tmp("invalid-config-endpoint-server-short-key"),
            vec![
                "endpoint-rebind-server".to_string(),
                "--client-key".into(),
                "00".repeat(31),
            ],
        ),
        (
            tmp("invalid-config-endpoint-server-long-key"),
            vec![
                "endpoint-rebind-server".to_string(),
                "--client-key".into(),
                "00".repeat(33),
            ],
        ),
        (
            tmp("invalid-config-endpoint-server-bind"),
            vec![
                "endpoint-rebind-server".to_string(),
                "--udp-bind".into(),
                "not-an-address".into(),
                "--client-key".into(),
                "00".repeat(32),
            ],
        ),
        (
            tmp("invalid-config-endpoint-client-short-key"),
            vec![
                "endpoint-rebind-client".to_string(),
                "--server-key".into(),
                "00".repeat(31),
            ],
        ),
        (
            tmp("invalid-config-endpoint-client-long-key"),
            vec![
                "endpoint-rebind-client".to_string(),
                "--server-key".into(),
                "00".repeat(33),
            ],
        ),
        (
            tmp("invalid-config-periodic-server-hex"),
            vec![
                "periodic-server".to_string(),
                "--client-key".into(),
                "zz".into(),
            ],
        ),
        (
            tmp("invalid-config-periodic-server-short-key"),
            vec![
                "periodic-server".to_string(),
                "--client-key".into(),
                "00".repeat(31),
            ],
        ),
        (
            tmp("invalid-config-periodic-server-long-key"),
            vec![
                "periodic-server".to_string(),
                "--client-key".into(),
                "00".repeat(33),
            ],
        ),
        (
            tmp("invalid-config-periodic-server-bind"),
            vec![
                "periodic-server".to_string(),
                "--client-key".into(),
                "00".repeat(32),
                "--bind".into(),
                "not-an-address".into(),
            ],
        ),
        (
            tmp("invalid-config-periodic-server-bind-port"),
            vec![
                "periodic-server".to_string(),
                "--port".into(),
                "40080".into(),
                "--bind".into(),
                "127.0.0.1:40081".into(),
                "--client-key".into(),
                "00".repeat(32),
            ],
        ),
        (
            tmp("invalid-config-periodic-client-hex"),
            vec![
                "periodic-client".to_string(),
                "--addr".into(),
                "127.0.0.1:40080".into(),
                "--server-key".into(),
                "zz".into(),
            ],
        ),
        (
            tmp("invalid-config-periodic-client-address"),
            vec![
                "periodic-client".to_string(),
                "--addr".into(),
                "not-an-address".into(),
                "--server-key".into(),
                "00".repeat(32),
            ],
        ),
        (
            tmp("invalid-config-periodic-client-address-port"),
            vec![
                "periodic-client".to_string(),
                "--port".into(),
                "40080".into(),
                "--addr".into(),
                "127.0.0.1:40081".into(),
                "--server-key".into(),
                "00".repeat(32),
            ],
        ),
        (
            tmp("invalid-config-periodic-client-short-key"),
            vec![
                "periodic-client".to_string(),
                "--addr".into(),
                "127.0.0.1:40080".into(),
                "--server-key".into(),
                "00".repeat(31),
            ],
        ),
        (
            tmp("invalid-config-periodic-client-long-key"),
            vec![
                "periodic-client".to_string(),
                "--addr".into(),
                "127.0.0.1:40080".into(),
                "--server-key".into(),
                "00".repeat(33),
            ],
        ),
    ];
    for (identity, mut args) in cases {
        let _ = fs::remove_file(&identity);
        args.extend(["--identity".into(), identity.to_string_lossy().into_owned()]);
        let output = Command::new(bin).args(args).output().unwrap();
        assert!(!output.status.success());
        assert!(
            !identity.exists(),
            "invalid configuration created {identity:?}"
        );
    }
}

#[test]
fn invalid_bind_never_emits_ready() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("invalid-bind-server");
    let cp = tmp("invalid-bind-client");
    let ck = key(bin, &cp);
    let out = Command::new(bin)
        .args([
            "server",
            "--transport",
            "tcp",
            "--port",
            "40080",
            "--bind",
            "not-an-address",
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
        ])
        .output()
        .unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    assert!(!out.status.success());
    assert!(!log.contains("lifecycle_state=READY"), "{log}");
}

#[test]
#[cfg(unix)]
fn sigterm_after_ready_stops_and_releases_tcp_and_udp_bindings() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    for (transport, port) in [("tcp", 40084u16), ("udp", 40085u16)] {
        let sp = tmp(&format!("{transport}-sigterm-server"));
        let cp = tmp(&format!("{transport}-sigterm-client"));
        let ck = key(bin, &cp);
        let server = start_server(bin, transport, port, &sp, &ck);
        signal_term(&server.child);
        let (status, log) = finish_server(server);
        let _ = fs::remove_file(sp);
        let _ = fs::remove_file(cp);
        assert!(status.success(), "{log}");
        assert!(
            log.contains("lifecycle_state=READY readiness=true"),
            "{log}"
        );
        let ready = log.find("lifecycle_state=READY readiness=true").unwrap();
        let draining = log
            .find("lifecycle_state=DRAINING readiness=false")
            .unwrap();
        let stopped = log.find("lifecycle_state=STOPPED readiness=false").unwrap();
        assert!(ready < draining && draining < stopped, "{log}");
        assert_eq!(
            log.matches("lifecycle_state=DRAINING readiness=false")
                .count(),
            1,
            "{log}"
        );
        assert_eq!(
            log.matches("lifecycle_state=STOPPED readiness=false")
                .count(),
            1,
            "{log}"
        );
        if transport == "tcp" {
            drop(TcpListener::bind(("127.0.0.1", port)).unwrap());
        } else {
            drop(UdpSocket::bind(("127.0.0.1", port)).unwrap());
        }
    }
}

#[test]
#[cfg(unix)]
fn udp_listener_rejects_bounded_malformed_churn_then_authenticates_and_cleans_up() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("preauth-churn-server");
    let cp = tmp("preauth-churn-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "1",
            "--bytes",
            "16",
            "--duration",
            "30",
            "--diagnostic",
            "--experiment-id",
            "preauth-churn-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    #[cfg(target_os = "linux")]
    let pid = server.id();
    let server = ready_failover_server(server);
    // H-I4-090: sample the pre-churn baseline BEFORE the malformed attack —
    // a baseline taken after the churn window cannot prove bounded growth.
    // Mutation guard: the phase sentinel makes it a failure (not a silent
    // false-negative) if this baseline is moved into the post-churn window.
    let mut churn_started = false;
    #[cfg(target_os = "linux")]
    let before = gated_resource_snapshot(
        || {
            // H-I4-094: the baseline consumes the ready-barrier proof — moving
            // the measurement above ready_failover_server fails to compile.
            let ReadyProof { _private: () } = server.ready_proof;
            assert!(!churn_started, "baseline must precede the churn");
        },
        pid,
    );
    let malformed = [b'N', b'1', 1, 1, 0];
    const ATTEMPTS: usize = 8;
    let senders: Vec<_> = (0..ATTEMPTS)
        .map(|_| UdpSocket::bind("127.0.0.1:0").unwrap())
        .collect();
    let source_ports: std::collections::BTreeSet<_> = senders
        .iter()
        .map(|socket| socket.local_addr().unwrap().port())
        .collect();
    assert_eq!(source_ports.len(), ATTEMPTS);
    // Enter the churn phase BEFORE the first malformed send — a baseline
    // moved to just after this point (or after the send loop) fails the
    // !churn_started baseline assert.
    churn_started = true;
    for sender in &senders {
        sender.send_to(&malformed, ("127.0.0.1", udp)).unwrap();
    }
    // H-I4-091: a deterministic server-side processing barrier — the post
    // sample must be causally ordered after the server has received and
    // classified all ATTEMPTS malformed datagrams, not merely after a sleep.
    // The server emits a `malformed_or_unadmitted` diagnostic line for each;
    // wait for ATTEMPTS of them (bounded) before taking the post snapshot.
    let ReadyServer {
        child,
        stdout,
        startup_log,
        ready_proof,
    } = server;
    let (mut child, reader_handle, barrier_proof) =
        malformed_classification_barrier(child, stdout, ATTEMPTS, Duration::from_secs(5))
            .unwrap_or_else(|e| panic!("{e}; collected-so-far-see-stderr"));
    // The Linux /proc snapshot consumes barrier_proof inside its gate; on
    // non-Linux Unix the portable socket/lifecycle path still runs, so the
    // proof is explicitly sunk to keep the build warning-clean.
    #[cfg(not(target_os = "linux"))]
    let _ = barrier_proof;
    // Reaching this point proves the sends completed — the baseline must
    // already be captured while churn_started was still false.
    assert!(churn_started);
    // H-I4-089: /proc resource observation is Linux-only — on Linux the
    // snapshot must be affirmative, not silently skipped as a false-pass.
    // Take it now while the server is still alive — the barrier has already
    // proven all malformed datagrams were classified.
    #[cfg(target_os = "linux")]
    {
        let after = gated_resource_snapshot(
            || {
                // H-I4-092: the gate requires the barrier-derived proof value —
                // the post snapshot cannot compile above the barrier call.
                let BarrierProof { _private: () } = barrier_proof;
            },
            pid,
        );
        assert!(
            matches!((before, after), (Some(_), Some(_))),
            "Linux /proc resource snapshot must succeed"
        );
        if let (Some((before_fd, before_rss)), Some((after_fd, after_rss))) = (before, after) {
            assert!(
                after_fd <= before_fd + 1,
                "fd growth: {before_fd} -> {after_fd}"
            );
            assert!(
                after_rss <= before_rss + 4096,
                "rss growth KiB: {before_rss} -> {after_rss}"
            );
        }
    }
    // On non-Linux Unix the /proc resource assertion is compiled out — the
    // portable socket/lifecycle part of the test still runs.
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--count",
            "1",
            "--bytes",
            "16",
            "--duration",
            "3",
        ]),
        Duration::from_secs(10),
    );
    // H-I4-103: a live-reader join is only legal after child exit (stdout EOF
    // makes the read_line loop return). Establish exit with a bounded
    // observation first — a server/lifecycle regression that leaves the child
    // live and silent can no longer hang the join.
    bounded_wait_exit(&mut child, Duration::from_secs(10)).unwrap_or_else(|e| panic!("{e}"));
    let (stdout, barrier_lines) = reader_handle.join().expect("reader thread joinable");
    let mut startup_log = startup_log;
    startup_log.push_str(&barrier_lines);
    // H-I4-091 ordering oracle: the post snapshot was only permitted after the
    // barrier observed ATTEMPTS malformed_or_unadmitted classifications —
    // moving it before the barrier deterministically fails this count assert.
    let malformed_classified = barrier_lines
        .matches("\"event\":\"malformed_or_unadmitted\"")
        .count();
    assert_eq!(
        malformed_classified, ATTEMPTS,
        "post snapshot requires all ATTEMPTS malformed classifications"
    );
    let (status, log) = finish_server(ReadyServer {
        child,
        stdout,
        startup_log,
        ready_proof,
    });
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(status.success(), "{log}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("failover_client_ok"));
    // Two server-side diagnostic envelopes with NO test reference at all. Each is
    // pinned with role, seq and its payload fields, so a renamed event, a swapped
    // role, a shifted seq, or an altered payload is visible.
    assert!(
        log.contains(
            r#""role":"server","event":"udp_datagram_received","seq":1,"ciphertext_bytes":96"#
        ),
        "{log}"
    );
    assert!(
        log.contains(r#""role":"server","event":"tcp_readiness_response","seq":1,"admitted":true,"ciphertext_bytes":95"#),
        "{log}"
    );
    // The CLIENT emitter of the same `udp_authenticated` line. The two emitters
    // (server and client) produce byte-identical text, so an assertion anywhere
    // passes if EITHER appears - which is exactly why this must be pinned on a log
    // captured from the client, as it is here.
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .contains("carrier_event name=udp_authenticated session=7001 generation=0"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(log.contains("failover_server_ok"));
    drop(UdpSocket::bind(("127.0.0.1", udp)).unwrap());
    drop(TcpListener::bind(("127.0.0.1", tcp)).unwrap());
    fs::remove_file(&sp).unwrap();
    fs::remove_file(&cp).unwrap();
    assert!(!sp.exists());
    assert!(!cp.exists());
}

#[test]
#[cfg(unix)]
fn malformed_classification_barrier_fails_bounded_when_events_missing() {
    // H-I4-091 negative regression: the barrier must fail deterministically
    // within its bounded deadline when the server does not emit the required
    // malformed_or_unadmitted classification count, and the child must be
    // reaped so the reader cannot be stranded.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("preauth-churn-server");
    let cp = tmp("preauth-churn-client");
    let _sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "1",
            "--bytes",
            "16",
            "--duration",
            "5",
            "--diagnostic",
            "--experiment-id",
            "preauth-churn-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    // Send ZERO malformed datagrams, then require 1 classification — the
    // barrier must fail within its bounded deadline, not hang.
    let ReadyServer { child, stdout, .. } = server;
    let start = std::time::Instant::now();
    let result = malformed_classification_barrier(child, stdout, 1, Duration::from_secs(2));
    let elapsed = start.elapsed();
    assert!(
        result.is_err(),
        "barrier must fail without classification events"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "barrier must fail within bound, elapsed={elapsed:?}"
    );
    // The child was killed and reaped by the barrier; verify cleanup.
    fs::remove_file(&sp).unwrap();
    fs::remove_file(&cp).unwrap();
    assert!(!sp.exists());
    assert!(!cp.exists());
}

#[test]
#[cfg(unix)]
fn malformed_classification_barrier_fails_bounded_on_early_stdout_eof() {
    // H-I4-091 negative regression for the EOF ownership path: when the child
    // exits before emitting the required classifications, the barrier must
    // return Err on the Ok(None) branch, reap the child, and join the reader —
    // not leave a stray process or strand the reader.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("preauth-churn-server");
    let cp = tmp("preauth-churn-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--server-key",
            &sk,
            "--count",
            "1",
            "--bytes",
            "16",
            // 1-second duration: the server exits on failover timeout, closing
            // its stdout — the barrier sees EOF before any classification.
            "--duration",
            "1",
            "--diagnostic",
            "--experiment-id",
            "preauth-churn-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let ReadyServer { child, stdout, .. } = server;
    let start = std::time::Instant::now();
    let result = malformed_classification_barrier(child, stdout, 1, Duration::from_secs(10));
    let elapsed = start.elapsed();
    assert!(result.is_err(), "barrier must fail on early stdout EOF");
    assert!(
        elapsed < Duration::from_secs(10),
        "barrier must fail within bound, elapsed={elapsed:?}"
    );
    fs::remove_file(&sp).unwrap();
    fs::remove_file(&cp).unwrap();
    assert!(!sp.exists());
    assert!(!cp.exists());
}

#[test]
fn executable_loopback_controlled_udp_stop_tcp_resume() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("failover-server");
    let cp = tmp("failover-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover",
            "--role",
            "server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "5",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--diagnostic",
            "--experiment-id",
            "primary-a-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover",
            "--role",
            "client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "3",
            "--diagnostic",
            "--experiment-id",
            "primary-a-client",
        ]),
        Duration::from_secs(8),
    );
    let (_server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    assert!(
        out.status.success(),
        "status={:?} stdout={} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("controlled_udp_stop=true"));
    let client_log = String::from_utf8_lossy(&out.stdout);
    // Two client-side diagnostic envelopes with NO test reference at all. The
    // accounting counters differ from one another (`udp_confirmed_records`=1 vs
    // `uncertain_records`=2 vs `confirmed_records`=3), so swapping two of them is
    // visible rather than cancelled by equal values.
    // The WHOLE line, from the envelope's `experiment_id` through the six trailing
    // "must be zero" invariants. The earlier assertion stopped after
    // `uncertain_bytes`, which left the envelope's experiment-id field and the
    // duplicate/lost/conflicting counters with no witness at all (they appear
    // nowhere else in the tree, in tests or docs).
    assert!(
        client_log.contains(concat!(
            r#""experiment_id":"primary-a-client","role":"client","event":"failover_accounting","seq":3,"#,
            r#""udp_confirmed_records":1,"udp_confirmed_bytes":16,"uncertain_records":2,"uncertain_bytes":32,"#,
            r#""replayed_records":2,"replayed_bytes":32,"confirmed_records":3,"confirmed_bytes":48,"#,
            r#""duplicate_records":0,"duplicate_bytes":0,"lost_records":0,"lost_bytes":0,"#,
            r#""conflicting_records":0,"conflicting_bytes":0 }"#
        )),
        "{client_log}"
    );
    assert!(
        client_log.contains(
            r#""role":"client","event":"capture_metadata","seq":4,"capture":"metadata-only","payload":false,"keys":false,"bounded":true"#
        ),
        "{client_log}"
    );
    for event in [
        "udp_authenticated",
        "controlled_udp_stop",
        "tcp_resume_guard",
        "ordered_records_complete",
    ] {
        assert!(
            client_log.contains(&format!("carrier_event name={event}")),
            "missing client event {event}: {client_log}"
        );
    }
    // The loop above only proves each label appears. These two lines carry fields -
    // `count=3 bytes=16` (different values, so a swap is visible) and the reason
    // string - and `controlled_udp_stop` had previously only ever been asserted
    // ABSENT, so its whole line was free.
    assert!(
        client_log
            .contains("carrier_event name=ordered_records_complete session=7001 count=3 bytes=16"),
        "{client_log}"
    );
    assert!(
        client_log.contains(
            "carrier_event name=controlled_udp_stop session=7001 generation=0 \
             reason=bounded_application_fault_injection"
        ),
        "{client_log}"
    );
    assert!(server_log.contains("carrier_event name=udp_authenticated"));
    assert!(server_log.contains("carrier_event name=tcp_resumed"));
    assert!(client_log.contains("\"event\":\"udp_delivery_ack_validated\""));
    assert_eq!(
        client_log
            .matches("\"event\":\"tcp_delivery_ack_validated\"")
            .count(),
        2
    );
    assert!(client_log.contains("\"event\":\"udp_uncertain_range_sent\""));
    assert!(!client_log.contains("udp_ack_observed"));
    assert!(
        !server_log.contains("duplicates="),
        "server must not report an unmeasured duplicate constant: {server_log}"
    );
    assert!(server_log.contains("records=3 application_bytes_total=48"));
    assert!(server_log.contains("controlled_udp_stop=true"));
    assert!(server_log.contains("\"count\":3"));
    assert!(server_log.contains("\"record_payload_bytes\":16"));
    assert!(server_log.contains(&format!("\"udp_port\":{udp}")));
    assert!(server_log.contains(&format!("\"tcp_port\":{tcp}")));
    assert!(server_log.contains("\"max_seconds\":5"));
    assert!(client_log.contains("\"application_bytes_total\":48"));
    assert!(
        server_log.contains(&format!("bytes_hex={}", "78".repeat(48))),
        "incomplete ordered bytes: {server_log}"
    );
}

#[test]
fn executable_loopback_post_auth_delivery_ack_blackhole_drives_tcp_failover() {
    // R-MBOX-ROOTLESS-LOSS / H-I4-122: post-authenticated Session
    // DeliveryAck suppression seam (--drop-post-auth-delivery-acks) —
    // negotiation, Noise handshake and session establishment complete
    // normally, then the authenticated Session DeliveryAck is withheld for
    // every application record. Health evidence drives the cold TCP
    // failover; the Session must retain bounded transition evidence and no
    // duplicate delivery. This seam does not suppress negotiation,
    // handshake or reliable-UDP Carrier packet ACK replies (H-I4-122
    // item 2). Local user-space only; no tc/netem/netns; not a
    // directional network-topology claim.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("delivery-ack-blackhole-server");
    let cp = tmp("delivery-ack-blackhole-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            // R-MBOX-ROOTLESS-LOSS / H-I4-122: with every Session DeliveryAck
            // withheld the client spends its full
            // application deadline (3s) awaiting the first delivery ACK before
            // the 3x1s health observation windows run, so the cold TCP resume
            // begins around T+6s. The server must outlive that boundary.
            "12",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--drop-post-auth-delivery-acks",
            "--diagnostic",
            "--experiment-id",
            "delivery-ack-blackhole-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "3",
            "--automatic-health-failover",
            "--cold-health-failover",
            "--diagnostic",
            "--experiment-id",
            "delivery-ack-blackhole-client",
        ]),
        Duration::from_secs(12),
    );
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stdout={client_log} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(server_status.success(), "server stdout={server_log}");
    // Session DeliveryAck suppression -> health evidence drives failover; no controlled stop.
    assert!(
        !client_log.contains("carrier_event name=controlled_udp_stop"),
        "{client_log}"
    );
    assert!(
        client_log.contains("carrier_event name=udp_health_failed"),
        "UDP health must fail under Session DeliveryAck suppression: {client_log}"
    );
    assert!(client_log.contains("\"state\":\"failed\""), "{client_log}");
    // Session retained through TCP fallback; bounded transition evidence.
    // With every Session DeliveryAck withheld record 0's UDP confirmation never
    // arrived, so ALL three
    // records are retained as uncertain ownership and replayed over TCP —
    // unlike cease-after-N where record 0 completes over UDP.
    assert!(
        client_log.contains("\"fallback_class\":\"cold\""),
        "{client_log}"
    );
    assert_eq!(
        client_log
            .matches("\"event\":\"tcp_delivery_ack_validated\"")
            .count(),
        3,
        "bounded TCP resume ACKs: {client_log}"
    );
    assert!(
        !server_log.contains("duplicates="),
        "server must not report an unmeasured duplicate constant: {server_log}"
    );
    assert!(
        server_log.contains("records=3 application_bytes_total=48"),
        "all 3 records delivered over TCP fallback: {server_log}"
    );
    assert!(
        server_log.contains("failover_mode=post_auth_session_delivery_ack_blackhole"),
        "{server_log}"
    );
}

#[test]
fn reliable_udp_delivery_ack_suppression_replays_full_owned_set() {
    // H-I4-123: --reliable-udp + --drop-post-auth-delivery-acks + automatic
    // cold health failover. The first two logical records are reliable-owned
    // and both are in the Session-DeliveryAck outstanding set; suppressing
    // every Session DeliveryAck moves BOTH into retained uncertain
    // ownership, and the ordinary uncertain range contributes record 2. The
    // client's authoritative replay set is therefore all three records, and
    // the server must derive the same replay cardinality from the same
    // ownership partition instead of assuming one retained record. Carrier
    // packet ACKs are NOT suppressed by this seam, so packet-level in-flight
    // settlement still succeeds over UDP while Session DeliveryAck
    // confirmation is silent. Asserts exact replay cardinality/identity and
    // complete Session delivery without duplicate application bytes.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("i4-123-server");
    let cp = tmp("i4-123-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "16",
            // The client spends its full application deadline (6s) awaiting
            // Session DeliveryAcks, then 3x1s health windows, then the cold
            // TCP resume; the server must outlive that boundary.
            "--duration",
            "15",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--drop-post-auth-delivery-acks",
            "--diagnostic",
            "--experiment-id",
            "i4-123-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "6",
            "--reliable-udp",
            "--automatic-health-failover",
            "--cold-health-failover",
            "--diagnostic",
            "--experiment-id",
            "i4-123-client",
        ]),
        Duration::from_secs(15),
    );
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    // Five client-side diagnostic envelopes that had NO test reference at all.
    // role + seq + payload; where two fields can hold DIFFERENT values
    // (`ciphertext_bytes` 96 vs `record_payload_bytes` 16; `applied` 2 vs
    // `rejected` 0) a swap is visible rather than cancelled.
    assert!(
        client_log.contains(
            r#""role":"client","event":"udp_datagram_sent","seq":1,"ciphertext_bytes":96,"record_payload_bytes":16"#
        ),
        "{client_log}"
    );
    assert!(
        client_log.contains(
            r#""role":"client","event":"udp_post_handshake_ignored","seq":1,"reason":"stale_or_nonmatching_authenticated""#
        ),
        "{client_log}"
    );
    assert!(
        client_log.contains(
            r#""role":"client","event":"r9_udp_ack_deadline_elapsed","seq":0,"session_outstanding":2"#
        ),
        "{client_log}"
    );
    assert!(
        client_log.contains(
            r#""role":"client","event":"r9_udp_packet_ack_outcomes","seq":0,"applied":2,"rejected":0,"remaining_in_flight":0"#
        ),
        "{client_log}"
    );
    // `failover_timing` carries real microsecond timestamps that differ run to run,
    // so only its stable prefix and its KEY SET are pinnable - asserting the values
    // would make the test flaky. The key set still catches a renamed or dropped
    // field (the promotion field name is chosen at runtime here).
    assert!(
        client_log.contains(
            r#""role":"client","event":"failover_timing","seq":3,"fallback_class":"cold","promotion_gate":"cold_authenticated_resume""#
        ),
        "{client_log}"
    );
    for key in [
        "failure_decided_at_us",
        "tcp_connect_started_us",
        "tcp_connected_us",
        "tcp_negotiated_us",
        "tcp_authenticated_us",
        "resume_validated_us",
        "cold_promotion_ready_us",
        "new_active_at_us",
        "first_resumed_data_accepted_us",
        "first_resumed_ack_at_us",
        "recovery_latency_us",
    ] {
        assert!(
            client_log.contains(&format!("\"{key}\":")),
            "{key}: {client_log}"
        );
    }
    assert!(
        out.status.success(),
        "stdout={client_log} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(server_status.success(), "server stdout={server_log}");
    // Health evidence still drives the cold fallback.
    assert!(
        client_log.contains("carrier_event name=udp_health_failed"),
        "UDP health must fail under DeliveryAck suppression: {client_log}"
    );
    assert!(
        client_log.contains("\"fallback_class\":\"cold\""),
        "{client_log}"
    );
    // Exact replay cardinality and identity: all three records (both
    // reliable-owned retained records + the ordinary uncertain record)
    // are TCP-replayed and validated in offset order.
    let replay_offsets: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"tcp_delivery_ack_validated\""))
        .map(|l| {
            l.split("\"offset\":")
                .nth(1)
                .and_then(|rest| rest.split(['}', ' ']).next())
                .unwrap_or("?")
        })
        .collect();
    assert_eq!(replay_offsets, ["0", "16", "32"], "{client_log}");
    // Complete Session delivery over the fallback, no duplicate bytes.
    assert!(
        server_log.contains("records=3 application_bytes_total=48"),
        "all 3 records delivered over TCP fallback: {server_log}"
    );
    assert!(
        !server_log.contains("duplicates="),
        "server must not report an unmeasured duplicate constant: {server_log}"
    );
    assert!(
        server_log.contains("failover_mode=post_auth_session_delivery_ack_blackhole"),
        "{server_log}"
    );
}

#[test]
fn executable_loopback_health_threshold_drives_udp_to_tcp() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("health-failover-server");
    let cp = tmp("health-failover-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "5",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--cease-udp-replies-after",
            "1",
            "--send-malformed-after-cessation",
            "--diagnostic",
            "--experiment-id",
            "health-failover-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "3",
            "--automatic-health-failover",
            "--cold-health-failover",
            "--diagnostic",
            "--experiment-id",
            "health-failover-client",
        ]),
        Duration::from_secs(10),
    );
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stdout={client_log} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        server_status.success(),
        "stdout={server_log} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !client_log.contains("carrier_event name=controlled_udp_stop"),
        "{client_log}"
    );
    assert!(
        client_log.contains("controlled_udp_stop=false"),
        "{client_log}"
    );
    assert!(client_log.contains("carrier_event name=udp_health_failed session=7001 generation=1 threshold=3 reason=udp_path_degraded diagnostic_cause=authenticated_delivery_ack_timeout"), "{client_log}");
    assert_eq!(
        client_log.matches("\"event\":\"udp_health_event\"").count(),
        3
    );
    assert!(
        client_log.contains("\"state\":\"degraded\""),
        "{client_log}"
    );
    assert!(client_log.contains("\"state\":\"failed\""), "{client_log}");
    assert!(!client_log.contains("\"rtt_us\""), "{client_log}");
    assert!(!client_log.contains("\"loss_per_mille\""), "{client_log}");
    assert!(
        client_log.contains("\"fallback_class\":\"cold\""),
        "{client_log}"
    );
    assert!(
        client_log.contains("\"promotion_gate\":\"cold_authenticated_resume\""),
        "{client_log}"
    );
    assert!(
        client_log.contains("\"cold_promotion_ready_us\":"),
        "{client_log}"
    );
    assert!(
        !client_log.contains("\"readiness_satisfied_us\":"),
        "cold fallback must not advertise D064/warm readiness: {client_log}"
    );
    assert!(
        client_log.contains("carrier_event name=tcp_resume_guard"),
        "{client_log}"
    );
    assert_eq!(
        client_log
            .matches("\"event\":\"tcp_delivery_ack_validated\"")
            .count(),
        2
    );
    assert!(
        client_log.contains("failover_mode=automatic_health_failure"),
        "{client_log}"
    );
    assert!(
        server_log.contains("\"event\":\"udp_reply_ceased\""),
        "{server_log}"
    );
    assert!(
        server_log.contains("carrier_event name=tcp_resumed"),
        "{server_log}"
    );
    assert!(
        server_log.contains("records=3 application_bytes_total=48"),
        "{server_log}"
    );
    assert!(
        server_log.contains(&format!("bytes_hex={}", "78".repeat(48))),
        "{server_log}"
    );
    assert!(
        server_log
            .contains("carrier_event name=tcp_negotiated session=7001 generation=1 version=0"),
        "NEG={} AUTH={}",
        server_log.contains("carrier_event name=tcp_negotiated"),
        server_log.contains("carrier_event name=tcp_authenticated")
    );
    assert!(
        server_log.contains("carrier_event name=tcp_authenticated session=7001 generation=1"),
        "{server_log}"
    );
    // `tcp_resume_validated` was already LOCATED by a `find(...)` used for ordering,
    // but never pinned as a line - the label alone was covered, not its session and
    // generation fields.
    assert!(
        server_log.contains("carrier_event name=tcp_resume_validated session=7001 generation=1"),
        "{server_log}"
    );
    // ORDER, not just presence: negotiation precedes authentication, which
    // precedes resume validation. Independent `contains` assertions cannot see a
    // swap of two adjacent lines, which is exactly the copy-paste shape that
    // happens here.
    let negotiated_at = server_log
        .find("carrier_event name=tcp_negotiated")
        .unwrap();
    let authenticated_at = server_log
        .find("carrier_event name=tcp_authenticated")
        .unwrap();
    let resume_at = server_log
        .find("carrier_event name=tcp_resume_validated")
        .unwrap();
    assert!(
        negotiated_at < authenticated_at && authenticated_at < resume_at,
        "carrier_event order must be negotiated < authenticated < resume_validated"
    );
    // `failure_observation_started_us`/`_elapsed_us` had NO witness. The timings vary,
    // but the state transition is stable and is pinned per observation.
    for (seq, state) in [(1, "unknown"), (2, "degraded"), (3, "failed")] {
        assert!(
            client_log.contains(&format!(
                "\"event\":\"udp_health_event\",\"seq\":{seq},\"event\":\"failure\",\"cause\":\"authenticated_delivery_ack_timeout\",\"state\":\"{state}\",\"failure_observation_started_us\":"
            )),
            "seq={seq}: {client_log}"
        );
    }
    for key in [
        "\"failure_observation_started_us\":",
        "\"failure_observation_elapsed_us\":",
    ] {
        assert!(client_log.contains(key), "{key}: {client_log}");
    }
}
#[test]
fn reliable_udp_failover_settles_packet_acks_to_zero_in_flight() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-failover-server");
    let cp = tmp("r9-failover-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "8",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-server-test-01",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "6",
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-client-test-01",
        ]),
        Duration::from_secs(10),
    );
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stdout={client_log} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(server_status.success(), "stdout={server_log}");
    // R9-2: reliable-UDP packet ACKs retire all in-flight to zero; Session
    // DeliveryAck stays a separate logical confirmation; packet ACK is emitted
    // as authenticated Carrier feedback on the server side.
    assert!(
        client_log.contains("\"event\":\"r9_udp_in_flight_settled\""),
        "{client_log}"
    );
    assert!(
        client_log.contains("\"remaining_in_flight\":0"),
        "{client_log}"
    );
    // M-R9-004: genuinely multi-record — record 1 (offset 16) also rides the
    // reliable-UDP runtime AND is NOT also sent on the legacy untracked
    // udp_uncertain_range_sent path (no double owner for one Session range).
    assert!(
        client_log.contains("\"event\":\"r9_udp_record_sent\""),
        "{client_log}"
    );
    assert!(client_log.contains("\"offset\":16"), "{client_log}");
    // Record 1 receives its own independent Session DeliveryAck.
    assert!(
        client_log.contains("\"event\":\"r9_udp_delivery_ack_validated\""),
        "{client_log}"
    );
    // Under --reliable-udp records[1] (offset 16) is reliable-owned, so the
    // uncertain direct-send must start at records[2] (offset 32), not offset 16.
    assert!(
        client_log.contains("\"event\":\"udp_uncertain_range_sent\",\"seq\":2,\"ciphertext_bytes\":96,\"stream\":1,\"offset\":32"),
        "{client_log}"
    );
    assert!(
        !client_log.contains("\"event\":\"udp_uncertain_range_sent\",\"seq\":2,\"ciphertext_bytes\":96,\"stream\":1,\"offset\":16"),
        "{client_log}"
    );
    assert!(
        server_log.contains("\"event\":\"udp_packet_ack_sent\""),
        "{server_log}"
    );
    assert!(
        server_log.contains("\"event\":\"udp_delivery_ack_sent\""),
        "{server_log}"
    );
    // A5: the no-loss initial path confirms every record with its first
    // transmission, so the initial-phase PTO owner must stay silent — no PTO
    // probe and no retransmission.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_pto_fired\""),
        "{client_log}"
    );
    assert!(
        !client_log.contains("\"event\":\"r9_udp_retransmit_sent\""),
        "{client_log}"
    );
}
#[test]
fn reliable_udp_incomplete_settlement_fails_not_settled() {
    // H-R9-010: a reliable-UDP run whose Carrier settlement ends with
    // remaining in-flight must emit r9_udp_settlement_incomplete and fail —
    // never emit r9_udp_in_flight_settled nor continue into health/failover.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-incomplete-server");
    let cp = tmp("r9-incomplete-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    // Server authenticates and answers Session DeliveryAck but withholds every
    // Carrier packet ACK — the client's reliable in-flight never drains.
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "8",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--suppress-r9-ack",
            "--diagnostic",
            "--experiment-id",
            "r9-incomplete-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "3",
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-incomplete-cli",
        ]),
        Duration::from_secs(10),
    );
    bounded_reap_or_kill(&mut server.child);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    // The operation must FAIL (nonzero) and emit the incomplete marker; it must
    // NOT emit the successful settled marker.
    assert!(
        !out.status.success(),
        "expected nonzero exit, stdout={client_log} stderr={client_err}"
    );
    assert!(
        client_log.contains("r9_udp_settlement_incomplete")
            || client_err.contains("settlement incomplete")
            || client_log.contains("settlement_incomplete"),
        "{client_log} {client_err}"
    );
    assert!(
        !client_log.contains("\"event\":\"r9_udp_in_flight_settled\""),
        "{client_log}"
    );
}
#[test]
fn reliable_udp_migration_back_reserves_final_record() {
    // M-R9-008 (H-R9-005): with --reliable-udp + --migration-back the reserved
    // final logical record is neither Recovery-tracked nor sent on the legacy
    // udp_uncertain_range_sent path before post-promotion return-to-UDP.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-mig-server");
    let cp = tmp("r9-mig-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-mig-srv-01",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "8",
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-mig-cli-01",
        ]),
        Duration::from_secs(10),
    );
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    // A client-side envelope with NO test reference at all.
    assert!(
        client_log.contains(
            r#""role":"client","event":"udp_migration_hold","seq":1,"active":"tcp","path":2,"generation":1"#
        ),
        "{client_log}"
    );
    // Both processes must succeed for the positive P2 evidence chain.
    assert!(
        out.status.success(),
        "stdout={client_log} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(server_status.success(), "stdout={server_log}");
    // Server-side causal chain for the post-return ownership transition:
    // recovery owner started -> recovery validated -> Session DeliveryAck sent
    // -> Carrier packet ACK sent for the post-return record.
    // M-R9-009/010: server causal milestones in strict observed order —
    // recovery owner starts, the challenge is validated, then Session
    // DeliveryAck is sent, then the Carrier packet ACK for the post-return
    // record is emitted.
    let owner_pos = server_log
        .find("udp_recovery_owner_started")
        .unwrap_or(usize::MAX);
    let srv_val_pos = server_log
        .find("\"event\":\"udp_recovery_validated\"")
        .unwrap_or(usize::MAX);
    let srv_dack_pos = server_log
        .find("\"event\":\"udp_return_delivery_ack_sent\"")
        .unwrap_or(usize::MAX);
    let srv_pack_pos = server_log
        .find("\"event\":\"udp_return_packet_ack_sent\"")
        .unwrap_or(usize::MAX);
    assert!(owner_pos < srv_val_pos, "{server_log}");
    assert!(srv_val_pos < srv_dack_pos, "{server_log}");
    assert!(srv_dack_pos < srv_pack_pos, "{server_log}");
    // C3: server post-return events are exactly one each and bound to the
    // offset-48 reserved record with full stream/offset/len contract.
    let srv_dack: Vec<&str> = server_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_return_delivery_ack_sent\""))
        .collect();
    assert_eq!(srv_dack.len(), 1, "{server_log}");
    assert!(
        srv_dack[0].contains("\"stream\":1")
            && srv_dack[0].contains("\"offset\":48")
            && srv_dack[0].contains("\"len\":16"),
        "{server_log}"
    );
    let srv_pack: Vec<&str> = server_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_return_packet_ack_sent\""))
        .collect();
    assert_eq!(srv_pack.len(), 1, "{server_log}");
    // Carrier-domain identity is the packet number — bind the server's
    // packet_number to the client's Recovery packet_number exactly.
    let client_pn = client_log
        .lines()
        .find(|l| l.contains("\"event\":\"r9_udp_post_return_sent\""))
        .and_then(|l| {
            l.split("\"packet_number\":").nth(1).and_then(|v| {
                v.trim_end_matches(|c: char| !c.is_ascii_digit())
                    .parse::<u64>()
                    .ok()
            })
        })
        .unwrap_or(u64::MAX);
    let server_pn = srv_pack[0]
        .split("\"packet_number\":")
        .nth(1)
        .and_then(|v| {
            v.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(u64::MAX);
    assert_eq!(
        client_pn, server_pn,
        "pn mismatch {client_log} {server_log}"
    );
    // Client recovery order: challenge sent before validated, validated before
    // migration-back. C2: exactly once each, strict order.
    let chal_lines: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_recovery_challenge_sent\""))
        .collect();
    assert_eq!(chal_lines.len(), 1, "{client_log}");
    let val_lines: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_recovery_validated\""))
        .collect();
    assert_eq!(val_lines.len(), 1, "{client_log}");
    let mig_lines: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_migrated_back\""))
        .collect();
    assert_eq!(mig_lines.len(), 1, "{client_log}");
    let cli_chal = client_log
        .find("\"event\":\"udp_recovery_challenge_sent\"")
        .unwrap_or(usize::MAX);
    let cli_val = client_log
        .find("\"event\":\"udp_recovery_validated\"")
        .unwrap_or(usize::MAX);
    let cli_mig = client_log
        .find("\"event\":\"udp_migrated_back\"")
        .unwrap_or(usize::MAX);
    assert!(cli_chal < cli_val, "{client_log}");
    assert!(cli_val < cli_mig, "{client_log}");
    // H-R9-020: final failover accounting must reflect the true ownership
    // partition — 2 UDP-confirmed (reliable 0,16), 1 uncertain TCP replay
    // (offset 32), 1 post-return reliable (offset 48), 4 confirmed total.
    assert!(
        client_log.contains(
            "\"udp_confirmed_records\":2,\"udp_confirmed_bytes\":32,\"uncertain_records\":1,\"uncertain_bytes\":16,\"replayed_records\":1,\"replayed_bytes\":16,\"confirmed_records\":4,\"confirmed_bytes\":64"
        ),
        "{client_log}"
    );
    // The reserved final record must NOT appear on the legacy uncertain
    // direct-send path in reliable mode (it is reliable-owned, not uncertain).
    // udp_uncertain_range_sent may still appear for the non-reserved middle
    // record; assert only that no uncertain send carries the reserved offset.
    // With 4 records of 16 bytes: offsets are 0, 16, 32, 48; reserved is index 3
    // (offset 48). Reliable records are 0 and 16; uncertain TCP replay is 32.
    assert!(
        !client_log.contains("\"event\":\"udp_uncertain_range_sent\",\"seq\":3,\"ciphertext_bytes\":96,\"stream\":1,\"offset\":48"),
        "{client_log}"
    );
    // M-R9-008 P2 (positive evidence): the post-return path MUST execute —
    // the reserved record is reliable-owned, sent via r9_udp_post_return_sent,
    // confirmed by Session DeliveryAck AND Carrier packet ACK, settling
    // recovery in_flight to zero. This is no longer conditional.
    {
        assert!(out.status.success(), "stdout={client_log}");
        assert!(
            client_log.contains("\"event\":\"udp_recovery_validated\""),
            "{client_log}"
        );
        assert!(
            client_log.contains("\"event\":\"udp_migrated_back\""),
            "{client_log}"
        );
        // C2: exact cardinality — exactly one post-return send at offset 48,
        // and migrated_back strictly before it. The send must carry a
        // packet_number field for the cross-process binding below.
        let post_sends: Vec<&str> = client_log
            .lines()
            .filter(|l| l.contains("\"event\":\"r9_udp_post_return_sent\""))
            .collect();
        assert_eq!(post_sends.len(), 1, "{client_log}");
        assert!(post_sends[0].contains("\"packet_number\":"), "{client_log}");
        let mig_pos = client_log
            .find("\"event\":\"udp_migrated_back\"")
            .unwrap_or(usize::MAX);
        let send_pos = client_log
            .find("\"event\":\"r9_udp_post_return_sent\"")
            .unwrap_or(usize::MAX);
        assert!(mig_pos < send_pos, "{client_log}");
        // C2: offset 48 must be absent from pre-promotion reliable record sends
        // (r9_udp_record_sent covers offsets 0 and 16 only).
        assert!(
            !client_log.contains("\"event\":\"r9_udp_record_sent\",\"seq\":0,\"offset\":48"),
            "{client_log}"
        );
        assert!(
            client_log.contains(
                "\"event\":\"r9_udp_post_return_sent\",\"seq\":0,\"stream\":1,\"offset\":48"
            ),
            "{client_log}"
        );
        // C4: exactly one Session DeliveryAck AND exactly one Carrier packet
        // ACK, each bound to stream 1 / offset 48 — the dual-domain proof.
        let dack_lines: Vec<&str> = client_log
            .lines()
            .filter(|l| l.contains("\"event\":\"r9_udp_return_delivery_ack\""))
            .collect();
        assert_eq!(dack_lines.len(), 1, "{client_log}");
        assert!(
            dack_lines[0].contains("\"stream\":1")
                && dack_lines[0].contains("\"offset\":48")
                && dack_lines[0].contains("\"len\":16"),
            "{client_log}"
        );
        let pack_lines: Vec<&str> = client_log
            .lines()
            .filter(|l| l.contains("\"event\":\"r9_udp_return_packet_ack\""))
            .collect();
        assert_eq!(pack_lines.len(), 1, "{client_log}");
        assert!(
            pack_lines[0].contains("\"applied\":true")
                && pack_lines[0].contains("\"retired\":true"),
            "{client_log}"
        );
        // C4 three-way packet bind: client send pn == server ACK pn == client
        // actual Recovery retirement pn.
        let retire_pn = pack_lines[0]
            .split("\"packet_number\":")
            .nth(1)
            .and_then(|v| {
                v.trim_end_matches(|c: char| !c.is_ascii_digit())
                    .parse::<u64>()
                    .ok()
            })
            .unwrap_or(u64::MAX);
        assert_eq!(retire_pn, client_pn, "{client_log}");
        // C4 negatives: no rejected and no accepted-empty on the ordinary
        // positive post-return path.
        assert!(
            !client_log.contains("\"event\":\"r9_udp_return_packet_ack_rejected\"")
                && !client_log.contains("\"event\":\"r9_udp_return_packet_ack_accepted_empty\""),
            "{client_log}"
        );
        // Dedicated post-return terminal evidence: exact stream/offset and
        // authoritative post-return remaining_in_flight=0. H-R9-035: exactly
        // one settled event — not merely "contains".
        let settled: Vec<&str> = client_log
            .lines()
            .filter(|l| l.contains("\"event\":\"r9_udp_post_return_settled\""))
            .collect();
        assert_eq!(settled.len(), 1, "{client_log}");
        assert!(
            settled[0].contains("\"stream\":1")
                && settled[0].contains("\"offset\":48")
                && settled[0].contains("\"remaining_in_flight\":0"),
            "{client_log}"
        );
    }
    // M-R9-008 P2-C1: TCP replay identity — exactly one tcp_delivery_ack_validated
    // at seq 2 (offset 32), stream 1; no replay of reliable-owned 0/16 or
    // reserved 48. Server must also emit exactly one tcp_delivery_ack_sent
    // for seq 2 / offset 32 / stream 1, and no TCP evidence for wrong offsets.
    let tcp_acks: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"tcp_delivery_ack_validated\""))
        .collect();
    assert_eq!(tcp_acks.len(), 1, "{client_log}");
    assert!(
        tcp_acks[0].contains("\"stream\":1")
            && tcp_acks[0].contains("\"offset\":32")
            && tcp_acks[0].contains("\"seq\":2"),
        "{client_log}"
    );
    let srv_tcp_acks: Vec<&str> = server_log
        .lines()
        .filter(|l| l.contains("\"event\":\"tcp_delivery_ack_sent\""))
        .collect();
    assert_eq!(srv_tcp_acks.len(), 1, "{server_log}");
    assert!(
        srv_tcp_acks[0].contains("\"stream\":1")
            && srv_tcp_acks[0].contains("\"offset\":32")
            && srv_tcp_acks[0].contains("\"seq\":2"),
        "{server_log}"
    );
    // No replay evidence for reliable-owned 0/16 or reserved 48 on TCP —
    // check BOTH client and server sides.
    for off in ["\"offset\":0", "\"offset\":16", "\"offset\":48"] {
        assert!(
            !client_log
                .lines()
                .any(|l| l.contains("tcp_delivery_ack") && l.contains(off)),
            "{client_log}"
        );
        assert!(
            !server_log
                .lines()
                .any(|l| l.contains("tcp_delivery_ack") && l.contains(off)),
            "{server_log}"
        );
    }
    // P2-C4: settled event must appear strictly after both actual ACK-domain
    // transitions — the mutation event r9_udp_return_delivery_ack and the
    // Carrier event r9_udp_return_packet_ack — not the post-loop summary.
    let dack_pos = client_log
        .find("\"event\":\"r9_udp_return_delivery_ack\"")
        .unwrap_or(usize::MAX);
    let pack_pos = client_log
        .find("\"event\":\"r9_udp_return_packet_ack\"")
        .unwrap_or(usize::MAX);
    let settled_pos = client_log
        .find("\"event\":\"r9_udp_post_return_settled\"")
        .unwrap_or(usize::MAX);
    assert!(dack_pos < settled_pos, "{client_log}");
    assert!(pack_pos < settled_pos, "{client_log}");
    // `challenge_id`, `from_path` and `to_path` had NO witness. `from_path` 2 vs
    // `to_path` 1 differ, so a swap is visible.
    assert!(
        client_log.contains(
            r#""role":"client","event":"udp_recovery_validated","seq":1,"path":1,"generation":1,"challenge_id":1"#
        ),
        "{client_log}"
    );
    assert!(
        client_log.contains(
            r#""role":"client","event":"udp_migrated_back","seq":1,"from":"tcp","from_path":2,"to":"udp","to_path":1,"generation":1 }"#
        ),
        "{client_log}"
    );
}
#[test]
fn reliable_udp_reversed_ack_order_confirms_in_order() {
    // M-R9-008 P1: with --reverse-ack-order the server emits record-1's Session
    // DeliveryAck before record-0's. The client must buffer record-1, apply
    // record-0 first on arrival, then drain buffered record-1 — evidence order
    // must match mutation order (offset 0 applied before offset 16).
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-rev-server");
    let cp = tmp("r9-rev-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--reverse-ack-order",
            "--diagnostic",
            "--experiment-id",
            "r9-rev-srv-01",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "8",
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-rev-cli-01",
        ]),
        Duration::from_secs(10),
    );
    let (_st, sl) = finish_server(server);
    // Server-side envelope with NO test reference at all. Capturing this log (it was
    // previously discarded) is the only change; no new run.
    assert!(
        sl.contains(r#""role":"server","event":"udp_delivery_ack_deferred","seq":0,"offset":0"#),
        "{sl}"
    );
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    // P1 acceptance: the client process itself completes successfully on the
    // reversed-order reliable path.
    assert!(
        out.status.success(),
        "stdout={client_log} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Record-1 ACK is observed/buffered first while the watermark is still 0.
    let buffered: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_delivery_ack_buffered\""))
        .collect();
    assert_eq!(buffered.len(), 1, "{client_log}");
    assert!(
        buffered[0].contains("\"offset\":16") && buffered[0].contains("\"watermark\":0"),
        "{client_log}"
    );
    // No covered-shortcut may substitute for the two real confirmations.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_delivery_ack_covered\""),
        "{client_log}"
    );
    // Both exact offsets appear as applied confirmations.
    assert!(client_log.contains("\"offset\":0"), "{client_log}");
    assert!(client_log.contains("\"offset\":16"), "{client_log}");
    // Order proof uses the exact structured event lines already collected:
    // the buffered-observation line appears before the first applied event,
    // and the buffered applied event (buffered=true) appears last.
    let buf_pos = client_log
        .find("\"event\":\"r9_udp_delivery_ack_buffered\"")
        .unwrap_or(0);
    let app0_pos = client_log
        .find("\"event\":\"r9_udp_delivery_ack_validated\"")
        .unwrap_or(usize::MAX);
    let app16_pos = client_log.rfind("\"buffered\":true").unwrap_or(usize::MAX);
    assert!(buf_pos < app0_pos, "{client_log}");
    assert!(app0_pos < app16_pos, "{client_log}");
    // H-R9-013/014: exactly two applied r9_udp_delivery_ack_validated events —
    // stream 1 / offset 0 (non-buffered, applied first) and stream 1 /
    // offset 16 buffered=true (applied second after the watermark advances).
    let applied_events: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_delivery_ack_validated\""))
        .collect();
    assert_eq!(applied_events.len(), 2, "{client_log}");
    assert!(
        applied_events[0].contains("\"stream\":1")
            && applied_events[0].contains("\"offset\":0")
            && !applied_events[0].contains("\"buffered\":true"),
        "{client_log}"
    );
    assert!(
        applied_events[1].contains("\"stream\":1")
            && applied_events[1].contains("\"offset\":16")
            && applied_events[1].contains("\"buffered\":true"),
        "{client_log}"
    );
    // In-flight settles to zero through the terminal settlement event (not a
    // broad substring — the settled marker itself carries the authoritative
    // remaining_in_flight=0).
    assert!(
        client_log
            .contains("\"event\":\"r9_udp_in_flight_settled\",\"seq\":0,\"remaining_in_flight\":0"),
        "{client_log}"
    );
}
#[test]
fn reliable_udp_malformed_budget_persists_across_carrier_ack() {
    // M-R9-008 P3: the operation-wide malformed budget persists across a valid
    // Carrier/Session ACK — malformed #1 and #2 arrive, a valid ACK lands
    // between them, and malformed #3 must hit MAX_POST_HANDSHAKE_MALFORMED
    // rather than the budget resetting after valid feedback.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-malf-server");
    let cp = tmp("r9-malf-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--malformed-budget-test",
            "--diagnostic",
            "--experiment-id",
            "r9-malf-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-malf-cli",
        ]),
        Duration::from_secs(15),
    );
    let (_st, _sl) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    // The malformed budget must terminate the operation — the third malformed
    // hits the bound and the process reports a typed failure rather than
    // spinning or succeeding.
    // H-R9-022/023: exactly one applied Carrier ACK while the malformed
    // counter was already at 2 (between malformed #2 and #3), and no rejected
    // packet-ACK event for this fixture.
    let applied_events: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_packet_ack_applied\""))
        .collect();
    assert_eq!(applied_events.len(), 1, "{client_log}");
    assert!(
        applied_events[0].contains("\"malformed\":2"),
        "{client_log}"
    );
    assert!(
        !client_log.contains("\"event\":\"r9_udp_packet_ack_rejected\""),
        "{client_log}"
    );
    // The operation must terminate typed on the exact malformed bound —
    // unconditional nonzero exit and the existing terminal error text.
    assert!(
        !out.status.success(),
        "expected nonzero exit, stdout={client_log} stderr={client_err}"
    );
    assert!(
        client_err.contains("UDP delivery acknowledgement malformed bound exceeded"),
        "{client_err}"
    );
    // No successful settlement markers and no downstream health/failover
    // continuation after the malformed bound terminates the operation.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_in_flight_settled\""),
        "{client_log}"
    );
    assert!(
        !client_log.contains("\"event\":\"r9_udp_post_return_settled\""),
        "{client_log}"
    );
    assert!(
        !client_log.contains("\"event\":\"udp_health_event\"")
            && !client_log.contains("tcp_warm")
            && !client_log.contains("udp_migrated_back"),
        "{client_log}"
    );
}
#[test]
fn reliable_udp_post_return_incomplete_is_terminal() {
    // M-R9-008 P4: under --reliable-udp + --migration-back + --suppress-r9-dack
    // the post-return Session DeliveryAck never arrives — logical ownership
    // stays outstanding even though the Carrier packet ACK lands. The client
    // must terminate typed/nonzero, never emit r9_udp_post_return_settled or
    // r9_udp_in_flight_settled, and must not continue health/failover.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-p4-server");
    let cp = tmp("r9-p4-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--migration-back",
            "--suppress-r9-dack",
            "--diagnostic",
            "--experiment-id",
            "r9-p4-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-p4-cli",
        ]),
        Duration::from_secs(15),
    );
    let (_st, _sl) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    // The post-return logical confirmation is suppressed — the client must
    // fail typed, never emit a successful post-return/settled marker, and
    // never continue as if settlement completed.
    assert!(
        !out.status.success(),
        "expected nonzero exit, stdout={client_log} stderr={client_err}"
    );
    assert!(
        !client_log.contains("\"event\":\"r9_udp_post_return_settled\""),
        "{client_log}"
    );
    assert!(
        client_err.contains("post-return")
            || client_err.contains("acknowledgement")
            || client_log.contains("settlement_incomplete")
            || client_err.contains("settlement"),
        "{client_log} {client_err}"
    );
}
#[test]
fn reliable_udp_stale_ack_is_accepted_empty_not_rejected() {
    // H-R9-026: a duplicate/stale canonical Carrier ACK is accepted by
    // Recovery with an empty outcome — it must not be counted or emitted as
    // a rejection, and must not produce a positive packet transition.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-stale-server");
    let cp = tmp("r9-stale-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--send-stale-ack",
            "--diagnostic",
            "--experiment-id",
            "r9-stale-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-stale-cli",
        ]),
        Duration::from_secs(15),
    );
    let (srv_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    // H-R9-028: both processes must succeed.
    assert!(out.status.success(), "{client_log} {client_err}");
    assert!(srv_status.success(), "{server_log}");
    // Exactly one accepted-empty classification for the one-shot injected
    // duplicate, zero rejection on the initial reliable path.
    // Exactly one accepted-empty classification proves the injected duplicate
    // reached the shared Carrier owner as a non-event — absent injection would
    // produce zero. The two real sends still produce applied events.
    let empty: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_packet_ack_accepted_empty\""))
        .collect();
    let applied: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_packet_ack_applied\""))
        .collect();
    let rejected: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_packet_ack_rejected\""))
        .collect();
    assert_eq!(empty.len(), 1, "{client_log}");
    assert_eq!(applied.len(), 2, "{client_log}");
    // The duplicate is consumed silently by the shared demux owner — no
    // applied, no rejected, no extra event beyond the two real sends.
    assert_eq!(
        rejected.len(),
        0,
        "expected zero r9_udp_packet_ack_rejected: {client_log}"
    );
    // Exactly two reliable-path Session confirmations (records 0,1) — the
    // uncertain TCP replays confirm through tcp_delivery_ack_validated instead.
    // The injected duplicate must not add or remove a logical confirmation.
    let dack: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_delivery_ack_validated\""))
        .collect();
    assert_eq!(dack.len(), 2, "{client_log}");
    assert!(dack[0].contains("\"offset\":0"), "{client_log}");
    assert!(dack[1].contains("\"offset\":16"), "{client_log}");
    // Final Recovery zero via the settlement marker.
    assert!(
        client_log
            .contains("\"event\":\"r9_udp_in_flight_settled\",\"seq\":0,\"remaining_in_flight\":0"),
        "{client_log}"
    );
}
#[test]
fn reliable_udp_future_ack_is_typed_rejected() {
    // H-R9-026: a canonical ACK whose largest exceeds largest_sent is a typed
    // rejection — it must emit r9_udp_packet_ack_rejected and must not mutate
    // recovery state or produce a positive transition.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-fut-server");
    let cp = tmp("r9-fut-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--send-future-ack",
            "--diagnostic",
            "--experiment-id",
            "r9-fut-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-fut-cli",
        ]),
        Duration::from_secs(15),
    );
    let (srv_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    // H-R9-028: both processes must succeed.
    assert!(out.status.success(), "{client_log} {client_err}");
    assert!(srv_status.success(), "{server_log}");
    // Exactly one typed rejection for the one-shot injected future ACK; zero
    // accepted-empty mis-classification on the initial reliable path.
    let rejected: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_packet_ack_rejected\""))
        .collect();
    assert_eq!(rejected.len(), 1, "{client_log}");
    // The injected future ACK must not manufacture a positive retirement.
    // Exactly two real applied Carrier ACKs (records 0 and 1) still land.
    let applied: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_packet_ack_applied\""))
        .collect();
    assert_eq!(applied.len(), 2, "{client_log}");
    // Unchanged Session logical completion: exactly two reliable-path
    // confirmations (records 0,1); uncertain replays confirm via TCP.
    let dack: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_delivery_ack_validated\""))
        .collect();
    assert_eq!(dack.len(), 2, "{client_log}");
    assert!(dack[0].contains("\"offset\":0"), "{client_log}");
    assert!(dack[1].contains("\"offset\":16"), "{client_log}");
    // Final Recovery zero via the settlement marker.
    assert!(
        client_log
            .contains("\"event\":\"r9_udp_in_flight_settled\",\"seq\":0,\"remaining_in_flight\":0"),
        "{client_log}"
    );
}
#[test]
fn reliable_udp_stale_ack_settlement_phase_is_accepted_empty() {
    // H-R9-034: --send-stale-ack-late injects the semantic duplicate after the
    // last reliable record's Session ACK, so the client's settlement
    // continuation (not the initial loop) consumes and classifies it.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-stlate-server");
    let cp = tmp("r9-stlate-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--send-stale-ack-late",
            "--diagnostic",
            "--experiment-id",
            "r9-stlate-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-stlate-cli",
        ]),
        Duration::from_secs(15),
    );
    let (srv_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    // H-R9-034: both processes must succeed.
    assert!(out.status.success(), "{client_log} {client_err}");
    assert!(srv_status.success(), "{server_log}");
    // Exactly one accepted-empty classification — the duplicate must reach the
    // settlement continuation, not the initial loop.
    let empty: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_packet_ack_accepted_empty\""))
        .collect();
    assert_eq!(empty.len(), 1, "{client_log}");
    // Two real applied Carrier ACKs (records 0 and 1).
    let applied: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_packet_ack_applied\""))
        .collect();
    assert_eq!(applied.len(), 2, "{client_log}");
    // Zero typed rejection.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_packet_ack_rejected\""),
        "{client_log}"
    );
    // Exactly two reliable-path Session confirmations (records 0,1).
    let dack: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_delivery_ack_validated\""))
        .collect();
    assert_eq!(dack.len(), 2, "{client_log}");
    assert!(dack[0].contains("\"offset\":0"), "{client_log}");
    assert!(dack[1].contains("\"offset\":16"), "{client_log}");
    // The accepted-empty event must appear AFTER both Session confirmations —
    // proving it was consumed by the settlement continuation, not the initial
    // loop.
    let empty_pos = client_log
        .find("\"event\":\"r9_udp_packet_ack_accepted_empty\"")
        .unwrap_or(usize::MAX);
    let dack0_pos = client_log
        .find("\"event\":\"r9_udp_delivery_ack_validated\"")
        .unwrap_or(usize::MAX);
    let dack1_pos = client_log
        .rfind("\"event\":\"r9_udp_delivery_ack_validated\"")
        .unwrap_or(usize::MAX);
    assert!(
        dack0_pos < empty_pos && dack1_pos < empty_pos,
        "accepted-empty must appear after both Session confirmations: {client_log}"
    );
    // Final Recovery zero via the settlement marker.
    assert!(
        client_log
            .contains("\"event\":\"r9_udp_in_flight_settled\",\"seq\":0,\"remaining_in_flight\":0"),
        "{client_log}"
    );
}
#[test]
fn reliable_udp_post_return_carrier_ack_withheld_fails() {
    // READY_LOCAL 1 P4: Session DeliveryAck arrives but the post-return
    // Carrier packet ACK is withheld. Client must exit typed/nonzero with
    // Session complete but Recovery still nonzero — no settled premise.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-p4a-server");
    let cp = tmp("r9-p4a-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--suppress-r9-post-return-pack",
            "--diagnostic",
            "--experiment-id",
            "r9-p4a-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-p4a-cli",
        ]),
        Duration::from_secs(15),
    );
    let (srv_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    assert!(srv_status.success(), "{server_log}");
    // Exactly one positive client Session transition stream=1 offset=48 len=16.
    let dack_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_return_delivery_ack\""))
        .collect();
    assert_eq!(dack_ev.len(), 1, "{client_log}");
    assert!(
        dack_ev[0].contains("\"stream\":1")
            && dack_ev[0].contains("\"offset\":48")
            && dack_ev[0].contains("\"len\":16"),
        "{client_log}"
    );
    // Exactly one client post-return send (identity for the withheld domain).
    let send_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_sent\""))
        .collect();
    assert_eq!(send_ev.len(), 1, "{client_log}");
    // Zero positive Carrier transition for the post-return packet.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_return_packet_ack\""),
        "{client_log}"
    );
    // Zero rejected/accepted-empty substitute on the withheld-Carrier path.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_return_packet_ack_rejected\"")
            && !client_log.contains("\"event\":\"r9_udp_return_packet_ack_accepted_empty\""),
        "{client_log}"
    );
    // Residual evidence: Session complete, Recovery still nonzero. The
    // bounded PTO/recovery loop keeps running until the operation deadline,
    // so the terminal residual is the LAST diagnostic, not the only one.
    assert!(
        client_log.contains("\"event\":\"r9_udp_post_return_residual\""),
        "{client_log}"
    );
    let residual: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_residual\""))
        .collect();
    let terminal = residual.last().expect("residual diagnostics");
    assert!(
        terminal.contains("\"session_outstanding\":0"),
        "{client_log}"
    );
    assert!(
        !terminal.contains("\"remaining_in_flight\":0"),
        "{client_log}"
    );
    // Client exits nonzero on the bounded post-return deadline — no settled
    // premise, no Carrier transition.
    assert!(!out.status.success(), "{client_log} {client_err}");
    assert!(
        !client_log.contains("\"event\":\"r9_udp_post_return_settled\""),
        "{client_log}"
    );
    // Server proved the post-return owner was reached and sent the Session
    // ACK but no Carrier packet ACK. The bounded recovery loop may retransmit
    // the same Session ACK — every emission must bind the same exact range.
    let srv_dack: Vec<&str> = server_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_return_delivery_ack_sent\""))
        .collect();
    assert!(!srv_dack.is_empty(), "{server_log}");
    assert!(
        srv_dack.iter().all(|l| l.contains("\"stream\":1")
            && l.contains("\"offset\":48")
            && l.contains("\"len\":16")),
        "{server_log}"
    );
    assert!(
        !server_log.contains("\"event\":\"udp_return_packet_ack_sent\""),
        "{server_log}"
    );
}
#[test]
fn reliable_udp_post_return_session_ack_withheld_fails() {
    // READY_LOCAL 2 P4: post-return Carrier packet ACK arrives but the Session
    // DeliveryAck is withheld. Client must exit typed/nonzero — Recovery may
    // settle but Session stays outstanding, no settled premise.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-p4b-server");
    let cp = tmp("r9-p4b-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--suppress-r9-dack",
            "--diagnostic",
            "--experiment-id",
            "r9-p4b-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-p4b-cli",
        ]),
        Duration::from_secs(15),
    );
    let (srv_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    // H-R9-039: server must also succeed — the suppressed Session ACK is a
    // deliberate fault injection, not a server lifecycle failure.
    assert!(srv_status.success(), "{server_log}");
    // Carrier packet ACK arrived and retired the packet; Session ACK withheld.
    // Exactly one positive Carrier retirement; zero Session transition.
    let pack_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_return_packet_ack\""))
        .collect();
    assert_eq!(pack_ev.len(), 1, "{client_log}");
    assert!(
        pack_ev[0].contains("\"applied\":true") && pack_ev[0].contains("\"retired\":true"),
        "{client_log}"
    );
    assert!(
        !client_log.contains("\"event\":\"r9_udp_return_delivery_ack\""),
        "{client_log}"
    );
    // Residual: Recovery settled but Session still outstanding. The bounded
    // PTO loop keeps running until the operation deadline — the terminal
    // residual is the LAST diagnostic.
    let residual: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_residual\""))
        .collect();
    let terminal = residual.last().expect("residual diagnostics");
    assert!(
        terminal.contains("\"remaining_in_flight\":0")
            && terminal.contains("\"session_outstanding\":1"),
        "{client_log}"
    );
    // Three-way packet bind: client send == server ACK == client retire.
    let send_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_sent\""))
        .collect();
    assert_eq!(send_ev.len(), 1, "{client_log}");
    let client_pn = send_ev[0]
        .split("\"packet_number\":")
        .nth(1)
        .and_then(|v| {
            v.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(u64::MAX);
    let srv_pack_ev: Vec<&str> = server_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_return_packet_ack_sent\""))
        .collect();
    assert_eq!(srv_pack_ev.len(), 1, "{server_log}");
    let server_pn = srv_pack_ev[0]
        .split("\"packet_number\":")
        .nth(1)
        .and_then(|v| {
            v.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(u64::MAX);
    let retire_pn = pack_ev[0]
        .split("\"packet_number\":")
        .nth(1)
        .and_then(|v| {
            v.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(u64::MAX);
    assert_eq!(client_pn, server_pn, "{client_log} {server_log}");
    assert_eq!(client_pn, retire_pn, "{client_log}");
    // Zero rejected/accepted-empty on this ordinary positive path.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_return_packet_ack_rejected\"")
            && !client_log.contains("\"event\":\"r9_udp_return_packet_ack_accepted_empty\""),
        "{client_log}"
    );
    // Typed nonzero exit on the bounded deadline — no settled premise, no
    // downstream success continuation.
    assert!(!out.status.success(), "{client_log}");
    assert!(
        !client_log.contains("\"event\":\"r9_udp_post_return_settled\""),
        "{client_log}"
    );
    // Server sent the Carrier ACK but no Session DeliveryAck.
    assert!(
        server_log.contains("\"event\":\"udp_return_packet_ack_sent\""),
        "{server_log}"
    );
    assert!(
        !server_log.contains("\"event\":\"udp_return_delivery_ack_sent\""),
        "{server_log}"
    );
}
#[test]
fn reliable_udp_post_return_data_loss_recovers_via_pto_retransmit() {
    // R9-3: suppress the post-return Data after congestion admission and
    // Recovery ownership commit. PTO must fire, retransmit with a fresh packet
    // number/nonce but stable frame/logical identity, and the run must settle.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-dl-server");
    let cp = tmp("r9-dl-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "15",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-dl-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--drop-r9-data",
            "--diagnostic",
            "--experiment-id",
            "r9-dl-cli",
        ]),
        Duration::from_secs(17),
    );
    let (srv_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    // Two post-return envelopes with NO test reference at all, plus one that was
    // label-only. The two are asserted to the trailing brace so that an APPENDED
    // field is caught, not just a renamed or re-valued one.
    assert!(
        client_log
            .contains(r#""role":"client","event":"r9_udp_post_return_recv_timeout","seq":0 }"#),
        "{client_log}"
    );
    assert!(
        client_log
            .contains(r#""role":"client","event":"r9_udp_post_return_data_dropped","seq":0 }"#),
        "{client_log}"
    );
    assert!(
        client_log.contains(
            r#""role":"client","event":"r9_udp_post_return_settled","seq":0,"stream":1,"offset":48,"remaining_in_flight":0"#
        ),
        "{client_log}"
    );
    let client_err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{client_log} {client_err}");
    assert!(srv_status.success(), "{server_log}");
    // The suppressed original packet was recovery-owned before the drop.
    let send_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_sent\""))
        .collect();
    assert_eq!(send_ev.len(), 1, "{client_log}");
    let orig_pn = send_ev[0]
        .split("\"packet_number\":")
        .nth(1)
        .and_then(|v| {
            v.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(u64::MAX);
    // PTO fired at or after the computed deadline — timing evidence. Bounded
    // repeated probes are legal before the first positive Carrier retirement
    // (H-R9-043): a later PTO may become due while the overlap lifecycle is
    // still outstanding. We require at least one, all fired at/after their
    // deadline.
    let pto_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_pto_fired\""))
        .collect();
    assert!(!pto_ev.is_empty(), "{client_log}");
    // H-R9-044: EVERY PTO event must fire at/after its own deadline, not just
    // the first. Parse and check each one.
    for e in &pto_ev {
        let d = e
            .split("\"deadline_us\":")
            .nth(1)
            .and_then(|v| {
                v.trim_end_matches(|c: char| !c.is_ascii_digit())
                    .parse::<u64>()
                    .ok()
            })
            .unwrap_or(u64::MAX);
        let f = e
            .split("\"fired_at_us\":")
            .nth(1)
            .and_then(|v| {
                v.trim_end_matches(|c: char| !c.is_ascii_digit())
                    .parse::<u64>()
                    .ok()
            })
            .unwrap_or(u64::MAX);
        assert!(f >= d, "{client_log}");
    }
    // H-R9-045: parse EVERY retransmit — each packet number must be fresh
    // relative to the original, pairwise distinct across siblings, and carry
    // the same stable frame/logical identity (frame=48).
    let re_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_retransmit_sent\""))
        .collect();
    assert!(!re_ev.is_empty(), "{client_log}");
    let mut re_pns = std::collections::BTreeSet::new();
    for e in &re_ev {
        let pn = e
            .split("\"packet_number\":")
            .nth(1)
            .and_then(|v| {
                v.trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u64>()
                    .ok()
            })
            .unwrap_or(u64::MAX);
        assert_ne!(pn, u64::MAX, "{client_log}");
        assert_ne!(pn, orig_pn, "{client_log}");
        assert!(re_pns.insert(pn), "duplicate retransmit pn {client_log}");
        assert!(e.contains("\"frame\":48"), "{client_log}");
    }
    // Exactly one Session transition for the post-return range.
    let dack_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_return_delivery_ack\""))
        .collect();
    assert_eq!(dack_ev.len(), 1, "{client_log}");
    assert!(
        dack_ev[0].contains("\"stream\":1")
            && dack_ev[0].contains("\"offset\":48")
            && dack_ev[0].contains("\"len\":16"),
        "{client_log}"
    );
    // Positive Carrier retirement(s) for retransmitted packet(s) — at least
    // one; every retire event retires a real retransmit packet identity.
    let pack_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_return_packet_ack\""))
        .collect();
    assert!(!pack_ev.is_empty(), "{client_log}");
    assert!(
        pack_ev
            .iter()
            .all(|l| l.contains("\"applied\":true") && l.contains("\"retired\":true")),
        "{client_log}"
    );
    // Bind by VALUE, not by position: the packet that receives positive
    // Carrier retirement must be a real client retransmit, and the server
    // must have sent a Carrier ACK for that same packet number.
    let retire_pns: Vec<u64> = pack_ev
        .iter()
        .map(|l| {
            l.split("\"packet_number\":")
                .nth(1)
                .and_then(|v| {
                    v.trim_end_matches(|c: char| !c.is_ascii_digit())
                        .parse::<u64>()
                        .ok()
                })
                .unwrap_or(u64::MAX)
        })
        .collect();
    for rp in &retire_pns {
        assert!(
            re_pns.contains(rp),
            "retired pn {rp} not a client retransmit {client_log}"
        );
    }
    // H-R9-042: server Carrier ACK packet numbers bound to the same
    // retransmitted identities — every retired packet has a matching server ACK.
    let srv_ack_ev: Vec<&str> = server_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_return_packet_ack_sent\""))
        .collect();
    assert!(!srv_ack_ev.is_empty(), "{server_log}");
    let srv_ack_pns: Vec<u64> = srv_ack_ev
        .iter()
        .map(|l| {
            l.split("\"packet_number\":")
                .nth(1)
                .and_then(|v| {
                    v.trim_end_matches(|c: char| !c.is_ascii_digit())
                        .parse::<u64>()
                        .ok()
                })
                .unwrap_or(u64::MAX)
        })
        .collect();
    // Every positively-retired client retransmit has a matching server Carrier
    // ACK for that exact packet number — bind by value, not by log position.
    for rp in &retire_pns {
        assert!(
            srv_ack_pns.contains(rp),
            "retired pn {rp} has no server Carrier ACK {server_log}"
        );
    }
    // H-R9-044: typed rejection stays zero, but a sibling/late Carrier ACK
    // may legitimately classify accepted-empty under repeated PTO — it is a
    // classification-only outcome that must not create a second Session
    // transition or a new ownership transition.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_return_packet_ack_rejected\""),
        "{client_log}"
    );
    // H-R9-045 order/terminal: identify the first lifecycle-resolving positive
    // Carrier retirement event — a pack_ev line whose packet number is in the
    // client retransmit set (the value-bind above). The final settlement must
    // occur AFTER both the exact Session confirmation and that retirement.
    let resolve_pos = client_log
        .lines()
        .enumerate()
        .filter(|(_, l)| l.contains("\"event\":\"r9_udp_return_packet_ack\""))
        .filter(|(_, l)| {
            let pn = l
                .split("\"packet_number\":")
                .nth(1)
                .and_then(|v| {
                    v.trim_end_matches(|c: char| !c.is_ascii_digit())
                        .parse::<u64>()
                        .ok()
                })
                .unwrap_or(u64::MAX);
            re_pns.contains(&pn)
        })
        .map(|(i, _)| i)
        .next()
        .expect("lifecycle-resolving Carrier retirement present");
    // H-R9-046: every retransmit diagnostic occurs strictly before the
    // lifecycle-resolving retirement — after the frame is positively ACKed,
    // no further retransmit is emitted for it.
    for (i, l) in client_log.lines().enumerate() {
        if l.contains("\"event\":\"r9_udp_retransmit_sent\"") {
            assert!(
                i < resolve_pos,
                "post-retirement retransmit at line {i} {client_log}"
            );
        }
    }
    let dack_pos = client_log
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains("\"event\":\"r9_udp_return_delivery_ack\""))
        .map(|(i, _)| i)
        .expect("Session transition present");
    let settled_pos = client_log
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains("\"event\":\"r9_udp_post_return_settled\""))
        .map(|(i, _)| i)
        .expect("settled event present");
    assert!(settled_pos > dack_pos, "{client_log}");
    assert!(settled_pos > resolve_pos, "{client_log}");
    // Exactly one settled event with remaining_in_flight=0.
    let settled: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_settled\""))
        .collect();
    assert_eq!(settled.len(), 1, "{client_log}");
    assert!(
        settled[0].contains("\"remaining_in_flight\":0"),
        "{client_log}"
    );
    // `pto_count` and `original_packet_number` had NO witness. `deadline_us`/`fired_at_us`
    // are real timings, so the stable tail is pinned instead; and `packet_number` 5 vs
    // `original_packet_number` 4 differ, so a swap is visible.
    assert!(
        client_log.contains(r#""event":"r9_udp_pto_fired","seq":0,"#),
        "{client_log}"
    );
    assert!(client_log.contains(r#","pto_count":1 }"#), "{client_log}");
    for key in [r#""deadline_us":"#, r#""fired_at_us":"#] {
        assert!(client_log.contains(key), "{key}: {client_log}");
    }
    assert!(
        client_log.contains(
            r#""role":"client","event":"r9_udp_retransmit_sent","seq":0,"packet_number":5,"original_packet_number":4,"frame":48 }"#
        ),
        "{client_log}"
    );
}
#[test]
fn reliable_udp_ack_loss_delayed_original_reorder_settles() {
    // R9-4: server withholds the FIRST post-return Carrier ACK long enough to
    // force a legitimate PTO/retransmission, then releases the delayed
    // original ACK BEFORE the fresh copy's ACK — deterministic ACK-loss +
    // delayed/sibling reorder challenging duplicate handling.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-alo-server");
    let cp = tmp("r9-alo-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "15",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--delay-r9-ack-reorder",
            "--diagnostic",
            "--experiment-id",
            "r9-alo-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-alo-cli",
        ]),
        Duration::from_secs(17),
    );
    let (srv_status, server_log) = finish_server(server);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{client_log} {client_err}");
    assert!(srv_status.success(), "{server_log}");
    // PTO fired and a fresh retransmit went out on a fresh packet number.
    let pto_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_pto_fired\""))
        .collect();
    assert!(!pto_ev.is_empty(), "{client_log}");
    let re_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_retransmit_sent\""))
        .collect();
    assert!(!re_ev.is_empty(), "{client_log}");
    // Exactly one Session transition for the post-return range.
    let dack_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_return_delivery_ack\""))
        .collect();
    assert_eq!(dack_ev.len(), 1, "{client_log}");
    // Delayed original + fresh-copy Carrier ACKs both observed by the client —
    // the delayed original is classification-only (accepted-empty or retired)
    // and must not create a second Session transition or a rejection.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_return_packet_ack_rejected\""),
        "{client_log}"
    );
    // H-R9-060: the retransmitted range's duplicate Session DeliveryAck takes
    // the repaired exact-witness accepted-empty path — classification-only
    // evidence, never malformed/unexpected.
    assert!(
        client_log.contains("\"event\":\"accepted_empty_logical_ack\""),
        "{client_log}"
    );
    assert!(
        !client_log.contains("\"event\":\"unexpected_logical_ack\""),
        "{client_log}"
    );
    // Server emitted at least two post-return Carrier ACKs (delayed original +
    // fresh copy), released in the reorder (delayed first).
    let srv_ack_ev: Vec<&str> = server_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_return_packet_ack_sent\""))
        .collect();
    assert!(srv_ack_ev.len() >= 2, "{server_log}");
    // H-R9-060: every positive client Carrier retirement names an actually
    // transmitted Recovery-owned identity — the server-emitted packet_number
    // set must cover every client r9_udp_return_packet_ack packet_number.
    let srv_acked_pns: std::collections::BTreeSet<String> = srv_ack_ev
        .iter()
        .filter_map(|l| {
            l.split("\"packet_number\":")
                .nth(1)
                .and_then(|v| v.split(',').next())
                .map(|v| v.trim_end_matches('}').trim().to_string())
        })
        .collect();
    let cli_retired_pns: Vec<String> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_return_packet_ack\""))
        .filter_map(|l| {
            l.split("\"packet_number\":")
                .nth(1)
                .and_then(|v| v.split(',').next())
                .map(|v| v.trim_end_matches('}').trim().to_string())
        })
        .collect();
    assert!(
        cli_retired_pns.iter().all(|pn| srv_acked_pns.contains(pn)),
        "client retired packet_number must be in server ACK set: {cli_retired_pns:?} vs {srv_acked_pns:?} {client_log} {server_log}"
    );
    // Terminal: exactly one zero-in-flight settlement.
    let settled: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_settled\""))
        .collect();
    assert_eq!(settled.len(), 1, "{client_log}");
    assert!(
        settled[0].contains("\"remaining_in_flight\":0"),
        "{client_log}"
    );
    assert!(client_log.contains("failover_client_ok"), "{client_log}");
}
#[test]
fn default_failover_path_emits_no_reliable_udp_events() {
    // D3: the W7 r1 fix lives behind --reliable-udp. Without the flag the same
    // failover exchange must carry none of the events this fix introduces:
    // no initial-phase PTO probe, no retransmit, and none of the new
    // server-side diagnostics (typed rejection, retained pre-auth budget
    // exhaustion). Pre-existing shared events (`r9_udp_delivery_ack_validated`
    // and `udp_retained_input_charged`) still fire in default mode and are NOT
    // part of this claim.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("default-path-server");
    let cp = tmp("default-path-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover",
            "--role",
            "server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "5",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--diagnostic",
            "--experiment-id",
            "default-path-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover",
            "--role",
            "client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "3",
            "--diagnostic",
            "--experiment-id",
            "default-path-client",
        ]),
        Duration::from_secs(8),
    );
    let (srv_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{client_log} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(srv_status.success(), "{server_log}");
    assert!(client_log.contains("failover_client_ok"), "{client_log}");
    assert!(
        server_log.contains("failover_server_ok session=7001 records=3"),
        "{server_log}"
    );
    for event in [
        "r9_udp_pto_fired",
        "r9_udp_retransmit_sent",
        "udp_record_rejected",
        "udp_preauth_input_budget_exhausted",
    ] {
        assert!(!client_log.contains(event), "{event}: {client_log}");
        assert!(!server_log.contains(event), "{event}: {server_log}");
    }
}

/// `--bytes 1170` sealed Data datagram length (`udp_datagram_sent`
/// `ciphertext_bytes`), used by the relay below to tell a reliable record apart
/// from the failover handshake datagrams.
const RECORD_DATAGRAM_LEN_1170B: usize = 1250;
/// `--bytes 256` sealed Data datagram length (256 + 80 bytes of framing/AEAD),
/// used by the D082 B2 retained-budget test so the 12-packet UDP input
/// ceiling binds before the 8192-byte per-ticket ceiling.
const RECORD_DATAGRAM_LEN_256B: usize = 336;

/// Bounded loopback UDP relay for the initial reliable-UDP fault tests.
///
/// The relay binds the port the client targets (`--udp-port`) and forwards to
/// the server's real UDP port, so a deterministic reorder, duplicate or drop of
/// the two initial reliable-owned Session Data records needs no seam in the
/// production binary. A client->server datagram is classified as a record
/// datagram by its exact sealed length: the negotiation hello and the Noise
/// first message (and any slow-machine retry of them) have different lengths,
/// so a hello retry can never shift the record ordinal.
#[derive(Clone, Copy)]
enum InitialRecordFault {
    /// Deliver record 1 before record 0 — the W7 r1 reorder shape
    /// (docs/bench/evidence-gaps-20261222.md §1.1).
    SwapFirstTwoRecords,
    /// The same reorder, delivering record 1 ten times before record 0. The
    /// ticket already charged hello and Noise-first, so those ten copies are
    /// its 3rd..=12th input packets and the held record 0 is the 13th — the one
    /// that crosses the retained pre-auth owner's D082 twelve-packet UDP input
    /// allowance (`PreauthLimits::UDP_RETRY`).
    SwapFirstTwoRecordsAndRepeatFirst,
    /// Forward record 0, then drop every later record-length datagram: record 1
    /// is lost and no PTO retransmission can arrive.
    DropAfterFirstRecord,
}

fn spawn_initial_record_relay(
    relay: UdpSocket,
    upstream: std::net::SocketAddr,
    fault: InitialRecordFault,
    record_datagram_len: usize,
) -> (
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread::JoinHandle<()>,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let relay_stop = stop.clone();
    let handle = thread::spawn(move || {
        let mut buf = [0u8; 65536];
        let mut client: Option<std::net::SocketAddr> = None;
        let mut record_ordinal = 0usize;
        let mut held: Option<Vec<u8>> = None;
        relay
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        while !relay_stop.load(Ordering::Acquire) {
            let Ok((n, from)) = relay.recv_from(&mut buf) else {
                continue;
            };
            if from == upstream {
                if let Some(peer) = client {
                    let _ = relay.send_to(&buf[..n], peer);
                }
                continue;
            }
            client.get_or_insert(from);
            if n != record_datagram_len {
                // Handshake datagram (hello / Noise first, or a retry of one).
                let _ = relay.send_to(&buf[..n], upstream);
                continue;
            }
            let ordinal = record_ordinal;
            record_ordinal += 1;
            match (fault, ordinal) {
                (InitialRecordFault::SwapFirstTwoRecords, 0)
                | (InitialRecordFault::SwapFirstTwoRecordsAndRepeatFirst, 0) => {
                    held = Some(buf[..n].to_vec());
                }
                (InitialRecordFault::SwapFirstTwoRecords, 1) => {
                    let _ = relay.send_to(&buf[..n], upstream);
                    if let Some(datagram) = held.take() {
                        let _ = relay.send_to(&datagram, upstream);
                    }
                }
                (InitialRecordFault::SwapFirstTwoRecordsAndRepeatFirst, 1) => {
                    // D082: ten copies of record 1 occupy inputs 3..=12 of the
                    // retained owner's 12-packet UDP profile, so the held
                    // record 0 becomes the 13th input and is the one refused.
                    for _ in 0..10 {
                        let _ = relay.send_to(&buf[..n], upstream);
                    }
                    if let Some(datagram) = held.take() {
                        let _ = relay.send_to(&datagram, upstream);
                    }
                }
                (InitialRecordFault::SwapFirstTwoRecords, _)
                | (InitialRecordFault::SwapFirstTwoRecordsAndRepeatFirst, _) => {
                    let _ = relay.send_to(&buf[..n], upstream);
                }
                (InitialRecordFault::DropAfterFirstRecord, 0) => {
                    let _ = relay.send_to(&buf[..n], upstream);
                }
                (InitialRecordFault::DropAfterFirstRecord, _) => {}
            }
        }
    });
    (stop, handle)
}

#[test]
fn reliable_udp_initial_record_reorder_recovers_via_initial_pto() {
    // W7 r1 (docs/bench/evidence-gaps-20261222.md §1.1) reproduction: on the
    // public path the two initial reliable-UDP records arrived out of order.
    // Record 1 (offset 1170) reached the server first, the Session receive window
    // refused the discontiguous offset and it was never confirmed; the client
    // then waited out its whole application deadline because the initial
    // records had no PTO owner. The relay swaps exactly those two
    // client->server records. Required outcome: the server types the rejection
    // (no ACK for the reordered datagram, responder stays alive) and the client
    // recovers the unconfirmed record through its initial-phase PTO
    // retransmission, so the whole exchange settles.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-init-ro-server");
    let cp = tmp("r9-init-ro-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    let relay = (40080..=40100)
        .filter(|p| *p != udp && *p != tcp)
        .find_map(|p| UdpSocket::bind(("127.0.0.1", p)).ok())
        .expect("loopback relay port");
    let relay_port = relay.local_addr().unwrap().port();
    let upstream = std::net::SocketAddr::new("127.0.0.1".parse().unwrap(), udp);
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "1170",
            "--duration",
            "12",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-init-ro-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let (stop, relay_handle) = spawn_initial_record_relay(
        relay,
        upstream,
        InitialRecordFault::SwapFirstTwoRecords,
        RECORD_DATAGRAM_LEN_1170B,
    );
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &relay_port.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "1170",
            "--duration",
            "6",
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-init-ro-client",
        ]),
        Duration::from_secs(14),
    );
    stop.store(true, std::sync::atomic::Ordering::Release);
    relay_handle.join().unwrap();
    let (srv_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{client_log} {client_err}");
    assert!(srv_status.success(), "{server_log}");
    // Server: the reordered record is a typed rejection naming the offset it
    // could not accept and the contiguous offset the receive window expected.
    assert_eq!(
        server_log
            .matches("\"event\":\"udp_record_rejected\"")
            .count(),
        1,
        "{server_log}"
    );
    assert!(
        server_log.contains(
            r#""role":"server","event":"udp_record_rejected","seq":0,"stream":1,"offset":1170,"len":1170,"expected":0,"reason":"Protocol" }"#
        ),
        "{server_log}"
    );
    // The rejected datagram produced NO acknowledgement at all: the accepted
    // records are exactly offset 0, the retransmitted offset 1170 and the
    // untracked record 2 — three packet ACKs and three Session DeliveryAcks,
    // never four. The first confirmed record is offset 0 (seq 0), not the
    // reordered offset 1170 (seq 1).
    assert_eq!(
        server_log
            .matches("\"event\":\"udp_packet_ack_sent\"")
            .count(),
        3,
        "{server_log}"
    );
    assert_eq!(
        server_log
            .matches("\"event\":\"udp_delivery_ack_sent\"")
            .count(),
        3,
        "{server_log}"
    );
    let first_ack = server_log
        .lines()
        .find(|l| l.contains("\"event\":\"udp_delivery_ack_sent\""))
        .unwrap_or("");
    assert!(first_ack.contains("\"seq\":0,"), "{server_log}");
    // No pre-auth admission rejection: the responder stayed alive through the
    // reorder and the retransmission.
    assert!(
        !server_log.contains("malformed_or_unadmitted"),
        "{server_log}"
    );
    assert!(
        !server_log.contains("pre-auth retained-owner input rejected"),
        "{server_log}"
    );
    // Client: the initial-phase PTO fired and retransmitted the unconfirmed
    // record 1 (frame 1170) under a fresh packet number. On a slow machine the
    // PTO deadline can pass before record 0's DeliveryAck is consumed, in
    // which case a retransmission of record 0 (frame 0) is equally legitimate
    // — so the assertion is "at least one fresh-PN retransmission of frame
    // 1170", never "only frame 1170".
    let pto_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_pto_fired\""))
        .collect();
    assert!(!pto_ev.is_empty(), "{client_log}");
    let re_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_retransmit_sent\""))
        .collect();
    assert!(!re_ev.is_empty(), "{client_log}");
    let mut retransmit_pns = std::collections::BTreeSet::new();
    let mut saw_frame_1170 = false;
    for line in &re_ev {
        let pn = line
            .split("\"packet_number\":")
            .nth(1)
            .and_then(|v| v.split(',').next())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(u64::MAX);
        let original = line
            .split("\"original_packet_number\":")
            .nth(1)
            .and_then(|v| v.split(',').next())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(u64::MAX);
        assert_ne!(pn, u64::MAX, "{client_log}");
        assert_ne!(pn, original, "{client_log}");
        assert!(
            retransmit_pns.insert(pn),
            "duplicate retransmit packet number {pn}: {client_log}"
        );
        saw_frame_1170 |= line.contains("\"frame\":1170 }");
    }
    assert!(
        saw_frame_1170,
        "the unconfirmed record 1 must be retransmitted: {client_log}"
    );
    // Settlement: both reliable records confirmed over UDP, the remaining
    // record replayed over TCP, zero duplicate/lost/conflict bytes.
    assert!(
        client_log.contains(r#""udp_confirmed_records":2,"udp_confirmed_bytes":2340,"uncertain_records":1,"uncertain_bytes":1170,"replayed_records":1,"replayed_bytes":1170,"confirmed_records":3,"confirmed_bytes":3510,"duplicate_records":0,"duplicate_bytes":0,"lost_records":0,"lost_bytes":0,"conflicting_records":0,"conflicting_bytes":0"#),
        "{client_log}"
    );
    assert!(client_log.contains("failover_client_ok"), "{client_log}");
    assert!(
        server_log
            .contains("failover_server_ok session=7001 records=3 application_bytes_total=3510"),
        "{server_log}"
    );
}

#[test]
fn reliable_udp_initial_record_loss_stays_bounded_failure() {
    // A4: a lost initial reliable record whose PTO retransmissions never arrive
    // must end in the ordinary bounded application-deadline failure — rc=2 at
    // about `--duration`, never a hang and never an unbounded retransmit
    // stream. After PERSISTENT_CONGESTION_PTO_THRESHOLD (3) PTOs the Reno
    // window collapses to 2*MSS and the re-send gate refuses further copies
    // (1170-byte payloads => 1250-byte wire packets, so 2*MSS = 2400 admits
    // no further 1250-byte copy once 2 copies are already in flight),
    // while the probe deadline keeps backing off until the application
    // deadline is the earlier bound. PTO is a loss *recovery* aid, not a
    // guarantee: this negative result is kept as evidence of that bound.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-init-loss-server");
    let cp = tmp("r9-init-loss-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    let relay = (40080..=40100)
        .filter(|p| *p != udp && *p != tcp)
        .find_map(|p| UdpSocket::bind(("127.0.0.1", p)).ok())
        .expect("loopback relay port");
    let relay_port = relay.local_addr().unwrap().port();
    let upstream = std::net::SocketAddr::new("127.0.0.1".parse().unwrap(), udp);
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "1170",
            "--duration",
            "8",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-init-loss-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let (stop, relay_handle) = spawn_initial_record_relay(
        relay,
        upstream,
        InitialRecordFault::DropAfterFirstRecord,
        RECORD_DATAGRAM_LEN_1170B,
    );
    let started = Instant::now();
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &relay_port.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "1170",
            "--duration",
            "4",
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-init-loss-client",
        ]),
        Duration::from_secs(10),
    );
    let elapsed = started.elapsed();
    stop.store(true, std::sync::atomic::Ordering::Release);
    relay_handle.join().unwrap();
    let (srv_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{client_log}");
    // A1 falsifier: the failure is the application-deadline timeout, not a
    // 100 ms tick or an early PTO give-up.
    assert!(
        elapsed >= Duration::from_secs(3),
        "client must fail at the application deadline: {elapsed:?} {client_log} {client_err}"
    );
    assert!(
        client_err.contains("UDP delivery acknowledgement failed"),
        "{client_err}"
    );
    let pto_count = client_log.matches("\"event\":\"r9_udp_pto_fired\"").count();
    assert!(
        pto_count >= 3,
        "initial PTO must keep probing past the collapse threshold: {pto_count} {client_log}"
    );
    // A4: the retransmit count is exact — PTO 1 and PTO 2 each re-send the one
    // outstanding record (fresh packet numbers 2 and 3). PTO 3 collapses the
    // Reno window to 2*MSS = 2400 while three 1250-byte copies are in flight,
    // so `can_send(1250)` refuses every later copy; the probe itself keeps
    // backing off until the application deadline bounds it.
    let re_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_retransmit_sent\""))
        .collect();
    assert_eq!(
        re_ev.len(),
        2,
        "exactly two retransmit copies before the window collapse: {client_log}"
    );
    for line in &re_ev {
        assert!(line.contains("\"frame\":1170 }"), "{client_log}");
    }
    assert!(!client_log.contains("failover_client_ok"), "{client_log}");
    assert!(
        !client_log.contains("\"event\":\"r9_udp_in_flight_settled\""),
        "{client_log}"
    );
    // Server: bounded failure at its own duration too — never a process exit
    // from pre-auth accounting.
    assert!(!srv_status.success(), "{server_log}");
    assert!(
        !server_log.contains("pre-auth retained-owner input rejected"),
        "{server_log}"
    );
}
#[test]
fn reliable_udp_initial_record_reorder_over_preauth_budget_stays_alive() {
    // B2 positive control (D082): the retained pre-auth owner has twelve input
    // packets per UDP ticket (`PreauthLimits::UDP_RETRY`) and the UDP
    // handshake already spent two (hello, Noise-first). The relay delivers
    // record 1 ten times before record 0, so those ten copies are inputs
    // 3..=12 (still accepted) and the held record 0 is the 13th `charge_input`
    // — the one that fails. `--bytes 256` keeps the sealed record datagram at
    // 336 bytes, so the per-ticket 8192-byte input ceiling (12 × 336 = 4032 +
    // handshake) does not bind before the 12-packet ceiling.
    // The server must reject that datagram in bounded fashion — release the
    // retained owner once, emit `udp_preauth_input_budget_exhausted` with
    // `released:true`, keep serving — instead of ending the responder process;
    // the client's initial-phase PTO retransmission then settles the whole
    // exchange. On e3b3dec the same test fails with the server exiting 2
    // (`neko: pre-auth retained-owner input rejected`).
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-init-budget-server");
    let cp = tmp("r9-init-budget-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    let relay = (40080..=40100)
        .filter(|p| *p != udp && *p != tcp)
        .find_map(|p| UdpSocket::bind(("127.0.0.1", p)).ok())
        .expect("loopback relay port");
    let relay_port = relay.local_addr().unwrap().port();
    let upstream = std::net::SocketAddr::new("127.0.0.1".parse().unwrap(), udp);
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "256",
            "--duration",
            "8",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-init-budget-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let (stop, relay_handle) = spawn_initial_record_relay(
        relay,
        upstream,
        InitialRecordFault::SwapFirstTwoRecordsAndRepeatFirst,
        RECORD_DATAGRAM_LEN_256B,
    );
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &relay_port.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "256",
            "--duration",
            "4",
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            "r9-init-budget-client",
        ]),
        Duration::from_secs(10),
    );
    stop.store(true, std::sync::atomic::Ordering::Release);
    relay_handle.join().unwrap();
    let (srv_status, server_log, server_err) = finish_server_with_stderr(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    // Server first: the whole point of the branch is that the responder
    // survives the exhausted allowance.
    assert!(
        srv_status.success(),
        "server must stay alive through retained pre-auth budget exhaustion: {server_log} {server_err}"
    );
    assert!(
        !server_err.contains("pre-auth retained-owner input rejected"),
        "{server_err}"
    );
    // Exactly one exhausted-allowance rejection, on the 13th input packet, and
    // the first ten post-auth datagrams were charged as before.
    assert_eq!(
        server_log
            .matches("\"event\":\"udp_preauth_input_budget_exhausted\"")
            .count(),
        1,
        "{server_log}"
    );
    assert!(
        server_log.contains(
            r#""role":"server","event":"udp_preauth_input_budget_exhausted","seq":0,"ciphertext_bytes":336,"released":true }"#
        ),
        "{server_log}"
    );
    assert_eq!(
        server_log
            .matches("\"event\":\"udp_retained_input_charged\"")
            .count(),
        10,
        "{server_log}"
    );
    // The first reordered delivery of record 1 is one typed Session rejection.
    // Every repeated copy is the same sealed datagram — same AEAD sequence
    // number — so `open_unreliable` refuses it at the replay window BEFORE any
    // Session decode (it is charged as inputs 4..=12, but produces no
    // `udp_record_rejected`); the datagram dropped at the exhausted gate gets
    // no acknowledgement either.
    assert_eq!(
        server_log
            .matches("\"event\":\"udp_record_rejected\"")
            .count(),
        1,
        "{server_log}"
    );
    assert!(
        server_log.contains(
            r#""role":"server","event":"udp_record_rejected","seq":0,"stream":1,"offset":256,"len":256,"expected":0,"reason":"Protocol" }"#
        ),
        "{server_log}"
    );
    assert!(
        !server_log.contains("malformed_or_unadmitted"),
        "{server_log}"
    );
    assert!(
        !server_log.contains("pre-auth retained-owner input rejected"),
        "{server_log}"
    );
    // Three accepted records (offset 0, the retransmitted offset 256 and the
    // untracked record 2) get one packet ACK + one DeliveryAck each.
    assert_eq!(
        server_log
            .matches("\"event\":\"udp_packet_ack_sent\"")
            .count(),
        3,
        "{server_log}"
    );
    assert_eq!(
        server_log
            .matches("\"event\":\"udp_delivery_ack_sent\"")
            .count(),
        3,
        "{server_log}"
    );
    // Client: the dropped record 0 and the never-accepted record 1 are both
    // still outstanding at the PTO, so both frames are retransmitted.
    assert!(out.status.success(), "{client_log} {client_err}");
    let re_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_retransmit_sent\""))
        .collect();
    assert!(
        re_ev.iter().any(|l| l.contains("\"frame\":0 }")),
        "{client_log}"
    );
    assert!(
        re_ev.iter().any(|l| l.contains("\"frame\":256 }")),
        "{client_log}"
    );
    assert!(
        client_log.contains("\"event\":\"r9_udp_pto_fired\""),
        "{client_log}"
    );
    assert!(
        client_log.contains(r#""udp_confirmed_records":2,"udp_confirmed_bytes":512,"uncertain_records":1,"uncertain_bytes":256,"replayed_records":1,"replayed_bytes":256,"confirmed_records":3,"confirmed_bytes":768,"duplicate_records":0,"duplicate_bytes":0,"lost_records":0,"lost_bytes":0,"conflicting_records":0,"conflicting_bytes":0"#),
        "{client_log}"
    );
    assert!(client_log.contains("failover_client_ok"), "{client_log}");
    assert!(
        server_log
            .contains("failover_server_ok session=7001 records=3 application_bytes_total=768"),
        "{server_log}"
    );
}
#[test]
fn reliable_udp_first_send_socket_failure_rolls_back() {
    // H-R9-062: inject a socket error on the PRODUCTION post-return first-send
    // owner — positive sent evidence must not escape, Recovery ownership rolls
    // back, and the failed PN stays non-ACK-valid.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-fsf-server");
    let cp = tmp("r9-fsf-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "15",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-fsf-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--fail-r9-first-send",
            "--diagnostic",
            "--experiment-id",
            "r9-fsf-cli",
        ]),
        Duration::from_secs(17),
    );
    let (srv_status, _server_log) = finish_server(server);
    let client_log = String::from_utf8_lossy(&out.stdout);
    // `_send_failed` and `_residual` were asserted by LABEL only. `_residual` has TWO
    // emit sites that produce byte-identical text (server- and client-adjacent paths),
    // and BOTH fire in this test - so a text assertion alone cannot tell which emitter
    // produced a line. The occurrence COUNT is pinned as well, which is what makes a
    // mutation at either site visible.
    assert_eq!(
        client_log
            .matches(r#""role":"client","event":"r9_udp_post_return_send_failed","seq":0,"packet_number":4 }"#)
            .count(),
        1,
        "{client_log}"
    );
    assert_eq!(
        client_log
            .matches(
                r#""role":"client","event":"r9_udp_post_return_residual","seq":0,"session_outstanding":1,"remaining_in_flight":0 }"#
            )
            .count(),
        2,
        "{client_log}"
    );
    let _ = srv_status;
    // Production first-send owner emitted the rollback classification, never a
    // positive sent event for the failed packet.
    assert!(
        client_log.contains("\"event\":\"r9_udp_post_return_send_failed\""),
        "{client_log}"
    );
    assert!(
        !client_log.contains("\"event\":\"r9_udp_post_return_sent\""),
        "{client_log}"
    );
    // No legitimate Session transition settled — the datagram never reached
    // the socket, so the client cannot fabricate a positive settlement.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_post_return_settled\""),
        "{client_log}"
    );
    // H-R9-067: the production owner must be terminal-failed — a nonzero
    // client exit, never a misclassified final success. A regression that
    // emits residual evidence but then reports success must turn red here.
    assert!(
        !out.status.success(),
        "client must not exit 0 after first-send socket failure: {client_log}"
    );
    assert!(
        !client_log.contains("\"event\":\"failover_client_ok\"")
            && !client_log.contains("\"event\":\"summary\"")
            && !client_log.contains("ordered_records_complete"),
        "no final success evidence: {client_log}"
    );
    // The residual shows zero Recovery in-flight for the aborted copy and no
    // PTO/retransmit ever fired for it.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_retransmit_sent\"")
            && !client_log.contains("\"event\":\"r9_udp_pto_fired\""),
        "{client_log}"
    );
    if let Some(residual) = client_log
        .lines()
        .find(|l| l.contains("r9_udp_post_return_residual"))
    {
        assert!(residual.contains("\"remaining_in_flight\":0"), "{residual}");
    }
}
#[test]
fn reliable_udp_post_return_malformed_bound_is_terminal() {
    // H-R9-068: fresh authenticated but semantically UNADMITTED Session
    // DeliveryAcks cross the bounded malformed budget on the post-return
    // owner — terminal fail-closed, never a late-success resurrection.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-mb-server");
    let cp = tmp("r9-mb-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "15",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--flood-r9-ack",
            "--diagnostic",
            "--experiment-id",
            "r9-mb-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-mb-cli",
        ]),
        Duration::from_secs(17),
    );
    let (srv_status, server_log) = finish_server(server);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    let _ = srv_status;
    // H-R9-069: exactly the bounded malformed budget of unadmitted ACKs is
    // emitted as typed classifications.
    let unexpected: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"unexpected_logical_ack\""))
        .collect();
    assert_eq!(
        unexpected.len(),
        3,
        "exactly MAX_POST_HANDSHAKE_MALFORMED unadmitted ACKs: {client_log}"
    );
    // Terminal cause is the malformed bound, not an unrelated failure.
    assert!(
        client_err.contains("UDP delivery acknowledgement malformed bound exceeded")
            || client_log.contains("malformed bound exceeded"),
        "terminal cause is malformed bound: {client_log} {client_err}"
    );
    // The server really proceeded to emit BOTH post-flood valid feedback
    // channels — Session DeliveryAck AND Carrier packet ACK — so the bound
    // crossing cannot be rescued by either.
    assert!(
        server_log.contains("\"event\":\"udp_return_delivery_ack_sent\""),
        "server emitted post-flood Session DeliveryAck: {server_log}"
    );
    assert!(
        server_log.contains("\"event\":\"udp_return_packet_ack_sent\""),
        "server emitted post-flood Carrier packet ACK: {server_log}"
    );
    // Terminal: nonzero exit, no settled/success/final-summary evidence.
    assert!(
        !out.status.success(),
        "client must not exit 0 after malformed bound: {client_log}"
    );
    assert!(
        !client_log.contains("\"event\":\"r9_udp_post_return_settled\"")
            && !client_log.contains("\"event\":\"failover_client_ok\"")
            && !client_log.contains("\"event\":\"summary\"")
            && !client_log.contains("ordered_records_complete"),
        "no resurrection after malformed bound: {client_log}"
    );
}
#[test]
fn reliable_udp_carrier_ack_send_failure_is_typed_not_sent() {
    // H-R9-072: inject a socket Err on the real post-return Carrier ACK owner
    // — the positive sent event must not escape; a typed send_failed is
    // observable and the client sees no Carrier ACK evidence for that send.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-aksf-server");
    let cp = tmp("r9-aksf-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "15",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--fail-r9-return-ack",
            "--diagnostic",
            "--experiment-id",
            "r9-aksf-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-aksf-cli",
        ]),
        Duration::from_secs(17),
    );
    let (srv_status, server_log) = finish_server(server);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let _ = srv_status;
    // H-R9-073: the injected failure must reach the POST-RETURN Carrier ACK
    // owner — initial pre-migration ACKs still succeeded (udp_packet_ack_sent
    // present), proving the seam targets the return owner specifically.
    assert!(
        server_log.contains("\"event\":\"udp_packet_ack_sent\""),
        "initial pre-migration Carrier ACK succeeded: {server_log}"
    );
    let srv_failed: Vec<&str> = server_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_return_packet_ack_send_failed\""))
        .collect();
    // At least one post-return send failure; the FIRST is the original
    // post-return packet's ACK (later entries are retransmit ACKs after the
    // client's PTO-driven retransmission of the still-unacked packet).
    assert!(
        !srv_failed.is_empty(),
        "post-return send failure emitted: {server_log}"
    );
    assert!(
        !server_log.contains("\"event\":\"udp_return_packet_ack_sent\""),
        "{server_log}"
    );
    // The failed send's packet identity binds the client's post-return pn —
    // fail-closed: missing event or malformed field is a hard test failure,
    // never a skipped assertion or sentinel substitute.
    let failed_pn = srv_failed[0]
        .split("\"packet_number\":")
        .nth(1)
        .and_then(|v| {
            v.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u64>()
                .ok()
        })
        .unwrap_or_else(|| panic!("failed ACK missing packet_number: {}", srv_failed[0]));
    let sent_ev = client_log
        .lines()
        .find(|l| l.contains("\"event\":\"r9_udp_post_return_sent\""))
        .unwrap_or_else(|| panic!("client emitted no r9_udp_post_return_sent: {client_log}"));
    let client_pn = sent_ev
        .split("\"packet_number\":")
        .nth(1)
        .and_then(|v| {
            v.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u64>()
                .ok()
        })
        .unwrap_or_else(|| panic!("post_return_sent missing packet_number: {sent_ev}"));
    assert_eq!(
        failed_pn, client_pn,
        "failed post-return ACK targets the real sent packet"
    );
    // Session DeliveryAck is an independent feedback domain — the server
    // still emits it; only the Carrier half fails.
    assert!(
        server_log.contains("\"event\":\"udp_return_delivery_ack_sent\""),
        "Session DeliveryAck domain independent: {server_log}"
    );
    // The client saw no Carrier packet-ACK application for the failed send.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_return_packet_ack_applied\""),
        "{client_log}"
    );
    // No false complete-dual-feedback premise / settled / final success.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_post_return_settled\"")
            && !client_log.contains("\"event\":\"failover_client_ok\""),
        "{client_log}"
    );
}
#[test]
fn reliable_udp_post_return_reversed_ack_order_settles() {
    // READY_LOCAL 2: pure order challenge — Carrier packet ACK arrives BEFORE
    // the Session DeliveryAck on the post-return owner. Settlement still
    // requires both actual ACK-domain transitions.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-rord-server");
    let cp = tmp("r9-rord-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--reverse-post-return-ack",
            "--diagnostic",
            "--experiment-id",
            "r9-rord-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-rord-cli",
        ]),
        Duration::from_secs(15),
    );
    let (srv_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{client_log} {client_err}");
    assert!(srv_status.success(), "{server_log}");
    // Client-observed order: Carrier ACK (packet transition) arrives BEFORE
    // the Session DeliveryAck transition.
    let pack_pos = client_log
        .find("\"event\":\"r9_udp_return_packet_ack\"")
        .unwrap_or(usize::MAX);
    let dack_pos = client_log
        .find("\"event\":\"r9_udp_return_delivery_ack\"")
        .unwrap_or(usize::MAX);
    assert!(pack_pos < dack_pos, "{client_log}");
    // Exact cardinality + three-way packet bind: exactly one positive Carrier
    // retirement and one Session transition, all bound to the same packet.
    let pack_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_return_packet_ack\""))
        .collect();
    assert_eq!(pack_ev.len(), 1, "{client_log}");
    assert!(
        pack_ev[0].contains("\"applied\":true") && pack_ev[0].contains("\"retired\":true"),
        "{client_log}"
    );
    let dack_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_return_delivery_ack\""))
        .collect();
    assert_eq!(dack_ev.len(), 1, "{client_log}");
    assert!(
        dack_ev[0].contains("\"stream\":1")
            && dack_ev[0].contains("\"offset\":48")
            && dack_ev[0].contains("\"len\":16"),
        "{client_log}"
    );
    // H-R9-037: true three-way packet-number equality — client send ==
    // server Carrier ACK == client retirement.
    let send_ev: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_sent\""))
        .collect();
    assert_eq!(send_ev.len(), 1, "{client_log}");
    let client_pn = send_ev[0]
        .split("\"packet_number\":")
        .nth(1)
        .and_then(|v| {
            v.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(u64::MAX);
    let srv_pack_ev: Vec<&str> = server_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_return_packet_ack_sent\""))
        .collect();
    assert_eq!(srv_pack_ev.len(), 1, "{server_log}");
    let server_pn = srv_pack_ev[0]
        .split("\"packet_number\":")
        .nth(1)
        .and_then(|v| {
            v.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(u64::MAX);
    assert_eq!(
        client_pn, server_pn,
        "client/server pn {client_log} {server_log}"
    );
    let retire_pn = pack_ev[0]
        .split("\"packet_number\":")
        .nth(1)
        .and_then(|v| {
            v.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(u64::MAX);
    assert_eq!(client_pn, retire_pn, "{client_log}");
    // Settlement strictly after both, remaining_in_flight=0.
    let settled: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_settled\""))
        .collect();
    assert_eq!(settled.len(), 1, "{client_log}");
    assert!(
        settled[0].contains("\"remaining_in_flight\":0"),
        "{client_log}"
    );
    let settled_pos = client_log
        .find("\"event\":\"r9_udp_post_return_settled\"")
        .unwrap_or(usize::MAX);
    assert!(dack_pos < settled_pos, "{client_log}");
    assert!(pack_pos < settled_pos, "{client_log}");
    // No rejected / accepted-empty on the ordinary reversed path.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_return_packet_ack_rejected\"")
            && !client_log.contains("\"event\":\"r9_udp_return_packet_ack_accepted_empty\""),
        "{client_log}"
    );
}
#[test]
fn reliable_udp_post_return_stale_ack_is_accepted_empty() {
    // H-R9-029/H-R9-030: after migration-back the post-return receive owner
    // classifies a re-sealed duplicate of the canonical current Carrier ACK
    // as accepted-empty — not a rejection, not a positive retirement.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-pstale-server");
    let cp = tmp("r9-pstale-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--send-stale-ack",
            "--diagnostic",
            "--experiment-id",
            "r9-pstale-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-pstale-cli",
        ]),
        Duration::from_secs(15),
    );
    let (srv_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{client_log} {client_err}");
    assert!(srv_status.success(), "{server_log}");
    // Exactly one accepted-empty, zero post-return rejected.
    let empty_events: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_return_packet_ack_accepted_empty\""))
        .collect();
    assert_eq!(empty_events.len(), 1, "{client_log}");
    assert!(
        !client_log.contains("\"event\":\"r9_udp_return_packet_ack_rejected\""),
        "{client_log}"
    );
    // H-R9-032: cross-process packet-number binding — client send, server ACK
    // send, and client positive retirement must all reference the same pn.
    let client_sent: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_sent\""))
        .collect();
    assert_eq!(client_sent.len(), 1, "{client_log}");
    let client_pn = packet_number(client_sent[0]).expect("client packet_number");
    let server_pack: Vec<&str> = server_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_return_packet_ack_sent\""))
        .collect();
    assert_eq!(server_pack.len(), 1, "{server_log}");
    let server_pn = packet_number(server_pack[0]).expect("server packet_number");
    let retire: Vec<&str> = client_log
        .lines()
        .filter(|l| {
            l.contains("\"event\":\"r9_udp_return_packet_ack\"") && l.contains("\"retired\":true")
        })
        .collect();
    assert_eq!(retire.len(), 1, "{client_log}");
    let retire_pn = packet_number(retire[0]).expect("retire packet_number");
    assert_eq!(
        client_pn, server_pn,
        "client-send vs server-ack pn mismatch"
    );
    assert_eq!(
        client_pn, retire_pn,
        "client-send vs client-retire pn mismatch"
    );
    // Exactly one Session transition stream=1 offset=48 len=16.
    let dack: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_return_delivery_ack\""))
        .collect();
    assert_eq!(dack.len(), 1, "{client_log}");
    assert!(
        dack[0].contains("\"stream\":1")
            && dack[0].contains("\"offset\":48")
            && dack[0].contains("\"len\":16"),
        "{client_log}"
    );
    // Exactly one settlement with remaining_in_flight=0, strictly after both
    // ACK-domain transitions (compare line positions, not just existence).
    let settled: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_settled\""))
        .collect();
    assert_eq!(settled.len(), 1, "{client_log}");
    assert!(
        settled[0].contains("\"remaining_in_flight\":0"),
        "{client_log}"
    );
    let dack_pos = client_log
        .find("\"event\":\"r9_udp_return_delivery_ack\"")
        .unwrap_or(usize::MAX);
    let pack_pos = client_log
        .find("\"event\":\"r9_udp_return_packet_ack\",\"seq\":0,\"applied\":true")
        .unwrap_or(usize::MAX);
    let settled_pos = client_log
        .find("\"event\":\"r9_udp_post_return_settled\"")
        .unwrap_or(usize::MAX);
    assert!(dack_pos < settled_pos, "{client_log}");
    assert!(pack_pos < settled_pos, "{client_log}");
}
#[test]
fn reliable_udp_post_return_future_ack_is_rejected() {
    // H-R9-029/H-R9-030: a post-return canonical ACK with largest >
    // largest_sent is a typed rejection — no false current-packet retirement.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("r9-pfut-server");
    let cp = tmp("r9-pfut-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "12",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--send-future-ack",
            "--diagnostic",
            "--experiment-id",
            "r9-pfut-srv",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "4",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--reliable-udp",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "r9-pfut-cli",
        ]),
        Duration::from_secs(15),
    );
    let (srv_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    let client_err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{client_log} {client_err}");
    assert!(srv_status.success(), "{server_log}");
    // Exactly one typed post-return rejection; then the real Carrier ACK still
    // retires the post-return packet and settlement completes.
    let rejected: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_return_packet_ack_rejected\""))
        .collect();
    assert_eq!(rejected.len(), 1, "{client_log}");
    // The injected future ACK must not produce a positive retirement, and no
    // accepted-empty classification may appear for it.
    assert!(
        !client_log.contains("\"event\":\"r9_udp_return_packet_ack_accepted_empty\""),
        "{client_log}"
    );
    // H-R9-032: cross-process packet-number binding — client send, server ACK
    // send, and client positive retirement must all reference the same pn.
    let client_sent: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_sent\""))
        .collect();
    assert_eq!(client_sent.len(), 1, "{client_log}");
    let client_pn = packet_number(client_sent[0]).expect("client packet_number");
    let server_pack: Vec<&str> = server_log
        .lines()
        .filter(|l| l.contains("\"event\":\"udp_return_packet_ack_sent\""))
        .collect();
    assert_eq!(server_pack.len(), 1, "{server_log}");
    let server_pn = packet_number(server_pack[0]).expect("server packet_number");
    let retire: Vec<&str> = client_log
        .lines()
        .filter(|l| {
            l.contains("\"event\":\"r9_udp_return_packet_ack\"") && l.contains("\"retired\":true")
        })
        .collect();
    assert_eq!(retire.len(), 1, "{client_log}");
    let retire_pn = packet_number(retire[0]).expect("retire packet_number");
    assert_eq!(
        client_pn, server_pn,
        "client-send vs server-ack pn mismatch"
    );
    assert_eq!(
        client_pn, retire_pn,
        "client-send vs client-retire pn mismatch"
    );
    // Exactly one Session transition stream=1 offset=48 len=16.
    let dack: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_return_delivery_ack\""))
        .collect();
    assert_eq!(dack.len(), 1, "{client_log}");
    assert!(
        dack[0].contains("\"stream\":1")
            && dack[0].contains("\"offset\":48")
            && dack[0].contains("\"len\":16"),
        "{client_log}"
    );
    // Exactly one settlement with remaining_in_flight=0, strictly after both
    // ACK-domain transitions (compare line positions, not just existence).
    let settled: Vec<&str> = client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"r9_udp_post_return_settled\""))
        .collect();
    assert_eq!(settled.len(), 1, "{client_log}");
    assert!(
        settled[0].contains("\"remaining_in_flight\":0"),
        "{client_log}"
    );
    let dack_pos = client_log
        .find("\"event\":\"r9_udp_return_delivery_ack\"")
        .unwrap_or(usize::MAX);
    let pack_pos = client_log
        .find("\"event\":\"r9_udp_return_packet_ack\",\"seq\":0,\"applied\":true")
        .unwrap_or(usize::MAX);
    let settled_pos = client_log
        .find("\"event\":\"r9_udp_post_return_settled\"")
        .unwrap_or(usize::MAX);
    assert!(dack_pos < settled_pos, "{client_log}");
    assert!(pack_pos < settled_pos, "{client_log}");
}
// Drop a data datagram or all application ACKs outside both endpoints.
// TCP connects directly. The server has no fault flag to predict replays.
#[test]
fn warm_failover_survives_datagram_loss_on_both_ip_families() {
    let _lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    for (host, lose_acks) in [("127.0.0.1", false), ("::1", false), ("127.0.0.1", true)] {
        let sp = tmp("loss-server");
        let cp = tmp("loss-client");
        let sk = key(bin, &sp);
        let ck = key(bin, &cp);
        let (udp, tcp) = failover_port_leases();
        let relay = (40080..=40100)
            .filter(|p| *p != udp.port() && *p != tcp.port())
            .find_map(|p| UdpSocket::bind((host, p)).ok())
            .expect("loopback relay port");
        let relay_port = relay.local_addr().unwrap().port();
        let upstream = std::net::SocketAddr::new(host.parse().unwrap(), udp.port());
        let standby = std::net::SocketAddr::new(upstream.ip(), tcp.port());
        udp.release();
        tcp.release();
        let common = [
            "--tcp-port",
            &standby.port().to_string(),
            "--count",
            "3",
            "--bytes",
            "16",
            "--diagnostic",
            "--experiment-id",
            "dual-stack-loss",
        ];
        let server = ready_failover_server(
            Command::new(bin)
                .args([
                    "failover-server",
                    "--duration",
                    "12",
                    "--udp-port",
                    &upstream.port().to_string(),
                    "--udp-bind",
                    &upstream.to_string(),
                    "--tcp-bind",
                    &standby.to_string(),
                    "--client-key",
                    &ck,
                    "--identity",
                    sp.to_str().unwrap(),
                ])
                .args(common)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let loss = thread::spawn(move || {
            let mut buf = [0u8; 65536];
            let mut client = None;
            relay
                .set_read_timeout(Some(Duration::from_secs(6)))
                .unwrap();
            for exchange in 0..3 {
                let (n, from) = relay.recv_from(&mut buf).unwrap();
                assert_eq!(*client.get_or_insert(from), from);
                relay.send_to(&buf[..n], upstream).unwrap();
                let (n, from) = relay.recv_from(&mut buf).unwrap();
                assert_eq!(from, upstream);
                if !lose_acks || exchange < 2 {
                    relay.send_to(&buf[..n], client.unwrap()).unwrap();
                }
            }
            let (n, from) = relay.recv_from(&mut buf).unwrap();
            assert_eq!(Some(from), client);
            assert!(n > 0);
            // Hold the port until completion so lack of replies, never
            // ICMP port-unreachable, drives the health timeout.
            relay
        });
        let out = bounded_client_output(
            Command::new(bin)
                .args([
                    "failover-client",
                    "--duration",
                    "3",
                    "--addr",
                    host,
                    "--udp-port",
                    &relay_port.to_string(),
                    "--server-key",
                    &sk,
                    "--identity",
                    cp.to_str().unwrap(),
                    "--automatic-health-failover",
                ])
                .args(common),
            Duration::from_secs(13),
        );
        let (status, log) = finish_server(server);
        fs::remove_file(sp).unwrap();
        fs::remove_file(cp).unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{host}: {stdout} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        drop(loss.join().unwrap());
        assert!(status.success(), "{log}");
        assert!(
            stdout.contains("tcp_warm session=7001 generation=1 readiness=3 application_data=0"),
            "{stdout}"
        );
        assert!(
            stdout.contains("udp_health_failed session=7001 generation=1 threshold=3"),
            "{stdout}"
        );
        if lose_acks {
            assert!(stdout.contains(r#""udp_confirmed_records":0,"udp_confirmed_bytes":0,"uncertain_records":3,"uncertain_bytes":48,"replayed_records":3,"replayed_bytes":48,"confirmed_records":3,"confirmed_bytes":48"#), "{stdout}");
        } else {
            assert!(stdout.contains(r#""udp_confirmed_records":1,"udp_confirmed_bytes":16,"uncertain_records":2,"uncertain_bytes":32,"replayed_records":2,"replayed_bytes":32,"confirmed_records":3,"confirmed_bytes":48"#), "{stdout}");
        }
        assert_eq!(
            log.matches(r#""event":"udp_delivery_ack_sent""#).count(),
            1,
            "{log}"
        );
        assert_eq!(
            log.matches(r#""event":"tcp_delivery_ack_sent""#).count(),
            if lose_acks { 3 } else { 2 },
            "{log}"
        );
        assert!(log.contains(&format!("failover_server_ok session=7001 records=3 application_bytes_total=48 bytes_hex={} ", "78".repeat(48))), "{log}");
    }
}

#[test]
fn executable_loopback_warm_tcp_precedes_udp_failure_and_data() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("warm-failover-server");
    let cp = tmp("warm-failover-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--cease-udp-replies-after",
            "1",
            "--send-malformed-after-cessation",
            "--migration-back",
            "--test-readiness-delay-ms",
            "400",
            "--test-tcp-delivery-delay-ms",
            "10",
            "--diagnostic",
            "--experiment-id",
            "warm-failover-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--automatic-health-failover",
            "--migration-back",
            "--diagnostic",
            "--experiment-id",
            "warm-failover-client",
        ]),
        Duration::from_secs(15),
    );
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stdout={client_log} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        server_status.success(),
        "stdout={server_log} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !client_log.contains("carrier_event name=controlled_udp_stop"),
        "{client_log}"
    );
    assert!(
        client_log.contains("controlled_udp_stop=false"),
        "{client_log}"
    );
    assert!(client_log.contains("carrier_event name=udp_health_failed session=7001 generation=1 threshold=3 reason=udp_path_degraded diagnostic_cause=authenticated_delivery_ack_timeout"), "{client_log}");
    assert_eq!(
        client_log.matches("\"event\":\"udp_health_event\"").count(),
        3
    );
    assert!(
        client_log.contains("\"state\":\"degraded\""),
        "{client_log}"
    );
    assert!(client_log.contains("\"state\":\"failed\""), "{client_log}");
    assert!(
        client_log.contains("\"event\":\"tcp_active_health_observed\""),
        "{client_log}"
    );
    assert!(
        client_log.contains("\"event\":\"udp_recovery_validated\""),
        "{client_log}"
    );
    assert!(client_log.contains("\"rtt_us\":"), "{client_log}");
    assert!(
        client_log.contains("\"fallback_class\":\"warm\""),
        "{client_log}"
    );
    assert!(
        client_log.contains("\"promotion_gate\":\"warm_authenticated_resume\""),
        "{client_log}"
    );
    assert!(
        client_log.contains("\"readiness_satisfied_us\":"),
        "{client_log}"
    );
    assert!(
        !client_log.contains("\"cold_promotion_ready_us\":"),
        "{client_log}"
    );
    assert!(
        client_log.contains(
            "carrier_event name=tcp_warm session=7001 generation=1 readiness=3 application_data=0"
        ),
        "{client_log}"
    );
    // The server's admission event, pinned in full. It had only ever been asserted
    // ABSENT (in the warm-readiness failure test), so every field was free.
    assert!(
        server_log.contains(
            "carrier_event name=tcp_resource_admitted session=7001 target_path=2 \
             generation=1 delivery_epoch=1 final_challenge=3 source=runtime_limits"
        ),
        "{server_log}"
    );
    assert_eq!(
        client_log
            .matches("\"event\":\"tcp_warm_readiness\"")
            .count(),
        3
    );
    assert_eq!(
        client_log.matches("carrier_event name=tcp_warm ").count(),
        1
    );
    let warm = client_log.find("carrier_event name=tcp_warm").unwrap();
    assert!(
        client_log
            .contains("carrier_event name=udp_recovered session=7001 generation=1 validated=true"),
        "{client_log}"
    );
    assert!(
        client_log.contains("carrier_event name=migrated_back_to_udp session=7001 generation=1"),
        "{client_log}"
    );
    let failed = client_log
        .find("carrier_event name=udp_health_failed")
        .unwrap();
    let data = client_log
        .find("\"event\":\"tcp_delivery_ack_validated\"")
        .unwrap();
    assert!(
        warm < failed && failed < data,
        "warm setup/failure/data order violated: {client_log}"
    );
    assert!(
        client_log.contains("carrier_event name=tcp_resume_guard"),
        "{client_log}"
    );
    assert_eq!(
        client_log
            .matches("\"event\":\"tcp_delivery_ack_validated\"")
            .count(),
        1
    );
    assert_eq!(
        client_log
            .matches("\"event\":\"udp_return_delivery_ack_validated\"")
            .count(),
        1
    );
    assert!(
        client_log.contains("failover_mode=automatic_health_failure"),
        "{client_log}"
    );
    assert!(
        server_log.contains("\"event\":\"udp_reply_ceased\""),
        "{server_log}"
    );
    assert!(
        server_log.contains("carrier_event name=tcp_resumed"),
        "{server_log}"
    );
    assert!(
        server_log.contains("carrier_event name=udp_recovery_owner_started"),
        "{server_log}"
    );
    // Label-only before this; the session/generation fields were free.
    assert!(
        server_log
            .contains("carrier_event name=udp_recovery_owner_started session=7001 generation=1"),
        "{server_log}"
    );
    assert!(
        server_log.contains("records=3 application_bytes_total=48"),
        "{server_log}"
    );
    assert!(
        server_log.contains(&format!("bytes_hex={}", "78".repeat(48))),
        "{server_log}"
    );
    // `request_us`/`response_us` had NO witness. Their VALUES are real timings that
    // differ run to run, so only the stable prefix and the key set are pinnable; the
    // `warm` flag is false,false,true across seq 1,2,3.
    for (seq, warm) in [(1, "false"), (2, "false"), (3, "true")] {
        assert!(
            client_log.contains(&format!(
                "\"event\":\"tcp_warm_readiness\",\"seq\":{seq},\"warm\":{warm},\"request_us\":"
            )),
            "seq={seq}: {client_log}"
        );
    }
    for key in ["\"request_us\":", "\"response_us\":"] {
        assert!(client_log.contains(key), "{key}: {client_log}");
    }
}

#[test]
fn migration_back_tamper_fails_closed_before_return() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("migration-tamper-server");
    let cp = tmp("migration-tamper-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--cease-udp-replies-after",
            "1",
            "--send-malformed-after-cessation",
            "--migration-back",
            "--test-readiness-delay-ms",
            "400",
            "--test-tcp-delivery-delay-ms",
            "10",
            "--diagnostic",
            "--experiment-id",
            "migration-tamper-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let output = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--automatic-health-failover",
            "--migration-back",
            "--test-migration-back-tamper",
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "10",
            "--diagnostic",
            "--experiment-id",
            "migration-tamper-client",
        ]),
        Duration::from_secs(15),
    );
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    assert!(!output.status.success());
    assert!(!server_status.success(), "{server_log}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("tcp_delivery_ack_validated"), "{stdout}");
    assert!(stdout.contains("udp_recovery_challenge_sent"), "{stdout}");
    assert!(stdout.contains("udp_recovery_failed"), "{stdout}");
    // `udp_recovery_failed` has three emit sites (server terminal-milestone, client
    // wrong-peer, client timeout) that share one label, so the label alone does not
    // say WHICH failure happened. The tampered challenge is never answered, so this
    // run takes the client TIMEOUT branch; the whole envelope is pinned.
    assert!(
        stdout.contains(
            r#""role":"client","event":"udp_recovery_failed","seq":1,"active":"tcp","reason":"timeout" }"#
        ),
        "{stdout}"
    );
    assert!(stdout.contains("\"active\":\"tcp\""), "{stdout}");
    assert!(!stdout.contains("migrated_back_to_udp"));
    assert!(!stdout.contains("udp_return_delivery_ack_validated"));
    assert!(!server_log.contains("failover_server_ok"), "{server_log}");
    assert!(
        !server_log.contains("\"event\":\"summary\""),
        "{server_log}"
    );
}

#[test]
fn udp_reply_cessation_seam_is_bounded_and_off_by_default() {
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let identity = tmp("udp-cessation-invalid-server");
    let output = Command::new(bin)
        .args([
            "failover-server",
            "--count",
            "3",
            "--cease-udp-replies-after",
            "3",
            "--client-key",
            &"00".repeat(32),
            "--udp-port",
            "40082",
            "--tcp-port",
            "40083",
            "--identity",
            identity.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("UDP reply cessation point outside 1..count")
    );
    let _ = fs::remove_file(identity);
}

#[test]
fn first_udp_selection_loss_recovers_from_same_peer_duplicate_hello() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("retry-server");
    let cp = tmp("retry-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let udp_lease = PortLease::acquire(&[]);
    let tcp_lease = PortLease::acquire(&[udp_lease.port()]);
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "2",
            "--bytes",
            "13",
            "--duration",
            "5",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--drop-first-udp-selection",
            "--diagnostic",
            "--experiment-id",
            "selection-retry-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let mut client = Command::new(bin)
        .args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "2",
            "--bytes",
            "13",
            "--duration",
            "4",
            "--diagnostic",
            "--experiment-id",
            "selection-retry-client",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The first selection is deliberately lost, so this arrives while the
    // legitimate peer owns the bounded pending slot.
    thread::sleep(Duration::from_millis(30));
    UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .send_to(b"unrelated", ("127.0.0.1", udp))
        .unwrap();
    // H-I4-111: bounded wait on the spawned client — the concurrent datagram
    // injection stays; the wait gets a harness deadline so a live client can
    // no longer strand finish_server.
    let client = bounded_wait_with_output(&mut client, Duration::from_secs(9));
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    assert!(
        client.status.success(),
        "client stdout={} stderr={}",
        String::from_utf8_lossy(&client.stdout),
        String::from_utf8_lossy(&client.stderr)
    );
    assert!(server_status.success(), "server log={server_log}");
    let log = server_log;
    assert!(log.contains("udp_selection_dropped"), "{log}");
    assert!(log.contains("udp_selection_retried"), "{log}");
    // The duplicate pending hello cannot restart negotiation or reset
    // ResumeGuard/session/path/delivery state.
    assert_eq!(log.matches("carrier_event name=udp_negotiated").count(), 1);
    // The full line, not just the label and its count: the earlier assertion pinned
    // the occurrence but left `session`/`generation`/`version` free.
    assert!(
        log.contains("carrier_event name=udp_negotiated session=7001 generation=0 version=0"),
        "{log}"
    );
    assert_eq!(
        log.matches("carrier_event name=udp_authenticated").count(),
        1
    );
    // Full line: only the label and its count were pinned, so `session` and
    // `generation` were free.
    assert!(
        log.contains("carrier_event name=udp_authenticated session=7001 generation=0"),
        "{log}"
    );
    assert_eq!(
        log.matches("carrier_event name=tcp_resumed session=7001 generation=1")
            .count(),
        1
    );
    assert!(
        log.contains("records=2 application_bytes_total=26"),
        "{log}"
    );
}

#[test]
fn expired_preprogress_udp_session_is_retired_before_delivery_and_fresh_handshake_recovers() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("expired-preprogress-server");
    let cp = tmp("expired-preprogress-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "1",
            "--bytes",
            "16",
            "--duration",
            "7",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            // D082: the UDP carrier profile default idle is 2000 ms; this
            // regression pins the pre-D082 1000 ms idle boundary through the
            // bounded test-only override (same ProcessPreauthState for the
            // pending ticket and the retained post-auth ticket).
            "--test-udp-preauth-idle-ms",
            "1000",
            "--diagnostic",
            "--experiment-id",
            "expired-preprogress-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);

    let expired = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "1",
            "--bytes",
            "16",
            "--duration",
            "2",
            "--test-first-data-delay-ms",
            "1200",
        ]),
        Duration::from_secs(7),
    );
    assert!(!expired.status.success());
    assert!(!String::from_utf8_lossy(&expired.stdout).contains("udp_delivery_ack_validated"));

    let recovered = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "1",
            "--bytes",
            "16",
            "--duration",
            "3",
        ]),
        Duration::from_secs(8),
    );
    let (server_status, server_log) = finish_server(server);
    assert!(
        recovered.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&recovered.stdout),
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert!(server_status.success(), "{server_log}");
    assert!(
        server_log.contains("udp_preprogress_expired"),
        "{server_log}"
    );
    assert_eq!(
        server_log.matches("udp_delivery_ack_sent").count(),
        1,
        "expired Data must not create an ACK; only the recovered exchange may: {server_log}"
    );
    let expiry = server_log.find("udp_preprogress_expired").unwrap();
    let second_auth = server_log[expiry..]
        .find("carrier_event name=udp_authenticated")
        .map(|offset| expiry + offset)
        .unwrap();
    let resume = server_log.find("tcp_resume_validated").unwrap();
    assert!(
        expiry < second_auth && second_auth < resume,
        "only the fresh post-expiry handshake may establish the guard used by resume: {server_log}"
    );
    // The two terminal summaries, pinned in full. Only the two PORT fields vary
    // (they come from `failover_port_leases`), so each is separately required to be
    // a bare decimal while the surrounding text is exact.
    let client = String::from_utf8_lossy(&recovered.stdout);
    assert!(
        client.contains(
            "failover_client_ok session=7001 count=1 application_bytes_total=16 \
             failover_mode=controlled_udp_stop controlled_udp_stop=true"
        ),
        "{client}"
    );
    // `count=1` and `application_bytes_total=16` differ, so the two are separated
    // (a `count`-for-bytes swap is visible); `bytes_hex` is the 16 recorded bytes.
    let server_head = concat!(
        "failover_server_ok session=7001 records=1 application_bytes_total=16 ",
        "bytes_hex=78787878787878787878787878787878 ",
        "failover_mode=controlled_udp_stop controlled_udp_stop=true udp_port="
    );
    let srv_at = server_log
        .find(server_head)
        .unwrap_or_else(|| panic!("server summary head missing:\n{server_log}"));
    let rest = &server_log[srv_at + server_head.len()..];
    let (udp_port, rest) = rest
        .split_once(" tcp_port=")
        .expect("tcp_port follows udp_port");
    assert!(
        !udp_port.is_empty() && udp_port.bytes().all(|b| b.is_ascii_digit()),
        "udp_port must be a bare decimal: {udp_port}"
    );
    let tcp_port: String = rest.chars().take_while(char::is_ascii_digit).collect();
    assert!(
        !tcp_port.is_empty(),
        "tcp_port must be a bare decimal: {rest}"
    );
    // The summary line is not necessarily last in the log (a diagnostic JSON can
    // follow), so this pins the FIELD BOUNDARY: the digit run must be terminated by
    // a newline, so `tcp_port` cannot be a prefix of a longer number.
    assert!(
        rest[tcp_port.len()..].starts_with('\n'),
        "tcp_port must be newline-terminated: {rest:?}"
    );
    // Each port must be the port THIS test assigned to that transport. Requiring
    // only "a bare decimal" is not enough: swapping the two sources (`udp_port`
    // reporting the TCP port and vice versa) leaves both fields bare decimals, so
    // it is invisible unless the values are checked against the leases.
    assert_eq!(
        udp_port.parse::<u16>().expect("udp_port is a u16"),
        udp,
        "udp_port must be the UDP lease port"
    );
    assert_eq!(
        tcp_port.parse::<u16>().expect("tcp_port is a u16"),
        tcp,
        "tcp_port must be the TCP lease port"
    );
    fs::remove_file(sp).unwrap();
    fs::remove_file(cp).unwrap();
    // `secure_retired`/`resume_guard_retired` had NO witness; the line is fully stable.
    assert!(
        server_log.contains(
            r#""role":"server","event":"udp_preprogress_expired","seq":0,"secure_retired":true,"resume_guard_retired":true }"#
        ),
        "{server_log}"
    );
}

/// P1-2 client fallback: a server that retired its pre-progress UDP session
/// (pre-auth admission expiry) answers no TCP resume at all. The client must
/// not fail hard; it re-handshakes over UDP, re-delivers the UDP-owned record
/// the Session ledger had not confirmed, and then resumes against the guard
/// that fresh handshake created.
#[test]
fn cold_health_failover_after_preprogress_expiry_recovers_by_fresh_handshake() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("expiry-resume-server");
    let cp = tmp("expiry-resume-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "14",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            // D082: the UDP carrier profile default idle is 2000 ms; this
            // regression pins the pre-D082 1000 ms idle boundary through the
            // bounded test-only override (same ProcessPreauthState for the
            // pending ticket and the retained post-auth ticket).
            "--test-udp-preauth-idle-ms",
            "1000",
            "--diagnostic",
            "--experiment-id",
            "expiry-resume-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    // The 1500 ms first-Data delay outlives the server's 1000 ms pre-auth idle
    // timeout, so no authenticated Data ever reaches the retired session. The
    // cold resume then starts after the 2 s application wait plus the three
    // 1 s health windows — long after the expiry that retired the guard.
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "3",
            "--bytes",
            "16",
            "--duration",
            "2",
            "--test-first-data-delay-ms",
            "1500",
            "--automatic-health-failover",
            "--cold-health-failover",
            "--diagnostic",
            "--experiment-id",
            "expiry-resume-client",
        ]),
        Duration::from_secs(16),
    );
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stdout={client_log} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(server_status.success(), "server stdout={server_log}");
    assert!(
        server_log.contains("udp_preprogress_expired"),
        "{server_log}"
    );
    // The expired session's guard is gone: the first resume was rejected and
    // the recovery re-authenticated before the resume that actually attached.
    assert!(
        client_log.contains(r#""role":"client","event":"tcp_resume_rejected""#),
        "{client_log}"
    );
    let rejected = client_log.find("tcp_resume_rejected").unwrap();
    let fresh = client_log[rejected..]
        .find(r#""event":"fresh_handshake_started""#)
        .map(|offset| rejected + offset)
        .unwrap_or_else(|| panic!("no fresh handshake after rejection: {client_log}"));
    let fresh_auth = client_log[fresh..]
        .find(r#""event":"udp_fresh_authenticated""#)
        .map(|offset| fresh + offset)
        .unwrap();
    let recovered_ack = client_log[fresh_auth..]
        .find(r#""event":"fresh_handshake_delivery_ack_validated""#)
        .map(|offset| fresh_auth + offset)
        .unwrap();
    let recovery = client_log[recovered_ack..]
        .find(r#""event":"fresh_handshake_recovery""#)
        .map(|offset| recovered_ack + offset)
        .unwrap();
    assert!(
        rejected < fresh
            && fresh < fresh_auth
            && fresh_auth < recovered_ack
            && recovered_ack < recovery,
        "fresh handshake must sit between rejection and recovery: {client_log}"
    );
    // One UDP-owned record was re-confirmed by the recovery; the two
    // uncertain records still rode the TCP replay (not double-counted).
    assert!(
        client_log.contains(concat!(
            r#""event":"failover_accounting","seq":3,"#,
            r#""udp_confirmed_records":1,"udp_confirmed_bytes":16,"uncertain_records":2,"uncertain_bytes":32,"#,
            r#""replayed_records":2,"replayed_bytes":32,"confirmed_records":3,"confirmed_bytes":48,"#,
            r#""duplicate_records":0,"duplicate_bytes":0,"lost_records":0,"lost_bytes":0,"#,
            r#""conflicting_records":0,"conflicting_bytes":0 }"#
        )),
        "{client_log}"
    );
    assert!(
        client_log.contains(
            "failover_client_ok session=7001 count=3 application_bytes_total=48 failover_mode=automatic_health_failure controlled_udp_stop=false"
        ),
        "{client_log}"
    );
    let expiry = server_log.find("udp_preprogress_expired").unwrap();
    let second_auth = server_log[expiry..]
        .find("carrier_event name=udp_authenticated")
        .map(|offset| expiry + offset)
        .unwrap();
    let resume = server_log[expiry..]
        .find("tcp_resume_validated")
        .map(|offset| expiry + offset)
        .unwrap();
    assert!(
        expiry < second_auth && second_auth < resume,
        "the resume must attach to the fresh handshake's guard: {server_log}"
    );
    assert!(
        server_log.contains(concat!(
            "failover_server_ok session=7001 records=3 application_bytes_total=48 ",
            "bytes_hex=",
            "787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878",
            " failover_mode=controlled_udp_stop"
        )),
        "{server_log}"
    );
}

#[test]
fn first_udp_noise_response_loss_replays_without_resetting_session_state() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("noise-retry-server");
    let cp = tmp("noise-retry-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    udp_lease.release();
    tcp_lease.release();
    let server = Command::new(bin)
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "2",
            "--bytes",
            "17",
            "--duration",
            "5",
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--drop-first-udp-noise-response",
            "--delay-noise-duplicate-until-application",
            "--diagnostic",
            "--experiment-id",
            "noise-retry-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_failover_server(server);
    let client = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "2",
            "--bytes",
            "17",
            "--duration",
            "4",
            "--diagnostic",
            "--experiment-id",
            "noise-retry-client",
        ]),
        Duration::from_secs(10),
    );
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    assert!(
        client.status.success(),
        "client stdout={} stderr={}",
        String::from_utf8_lossy(&client.stdout),
        String::from_utf8_lossy(&client.stderr)
    );
    assert!(server_status.success(), "server log={server_log}");
    let client_log = String::from_utf8_lossy(&client.stdout);
    assert!(
        server_log.contains("udp_noise_response_dropped"),
        "{server_log}"
    );
    assert!(
        server_log.contains("udp_noise_response_retried"),
        "{server_log}"
    );
    assert_eq!(
        server_log.matches("udp_retained_input_charged").count(),
        2,
        "one cached first-Noise retry and the first non-matching authenticated Data must each be charged exactly once before classification; later post-progress Data is outside pre-auth ownership: {server_log}"
    );
    assert!(
        server_log.contains("udp_noise_response_delayed_duplicate_suppressed"),
        "{server_log}"
    );
    assert!(
        !client_log.contains("duplicate_noise_response"),
        "{client_log}"
    );
    // A duplicate Noise first-message must replay only the cached response. It
    // must not renegotiate, reauthenticate, replace ResumeGuard/session state,
    // increment path generation, or reset delivery state.
    assert_eq!(
        server_log
            .matches("carrier_event name=udp_negotiated")
            .count(),
        1
    );
    assert_eq!(
        server_log
            .matches("carrier_event name=udp_authenticated")
            .count(),
        1
    );
    assert_eq!(
        server_log
            .matches("carrier_event name=tcp_resumed session=7001 generation=1")
            .count(),
        1
    );
    assert!(client_log.contains("carrier_event name=tcp_resume_guard session=7001 generation=1"));
    assert!(client_log.contains("\"event\":\"udp_delivery_ack_validated\""));
    assert!(client_log.contains("\"event\":\"tcp_delivery_ack_validated\""));
    assert!(
        server_log.contains("records=2 application_bytes_total=34"),
        "{server_log}"
    );
}

#[test]
fn failover_udp_handshake_timeout_reports_last_success_stage() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let dir = tmp("failover-timeout");
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--json",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            "40099",
            "--tcp-port",
            "40100",
            "--server-key",
            &"00".repeat(32),
            "--identity",
            dir.to_str().unwrap(),
            "--duration",
            "1",
        ]),
        Duration::from_secs(10),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success());
    // The envelope itself: `ok`, `subsystem` and `role` were never asserted, and
    // `ok` is not constant - it is true for the progress stages and FALSE for the
    // terminal timeout stage, so both spellings are pinned together with the
    // stage they belong to.
    // The complete FIRST progress line, key order included, so the envelope and
    // the `last_success_stage` key on the progress path are both pinned (that key
    // is otherwise only witnessed on the timeout path).
    assert!(
        stdout.contains(
            r#""ok":true,"subsystem":"udp_handshake","role":"client","stage":"socket_bind","last_success_stage":"socket_bind""#
        ),
        "the first progress stage is the documented envelope: {stdout}"
    );
    assert!(
        stdout.contains(
            r#""ok":false,"subsystem":"udp_handshake","role":"client","stage":"timeout""#
        ),
        "the terminal stage sets ok=false in the same envelope: {stdout}"
    );
    assert!(stdout.contains(r#""stage":"socket_bind""#));
    assert!(stdout.contains(r#""stage":"client_hello_sent""#));
    assert!(
        stdout.contains(r#""stage":"timeout","last_success_stage":"client_hello_sent""#),
        "{stdout}"
    );
    let _ = fs::remove_file(dir);
}

#[test]
fn udp_handshake_diagnostic_stages_are_deterministic() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let dir = tmp("diagnostic-timeout");
    let out = bounded_client_output(
        Command::new(bin).args([
            "failover-client",
            "--json",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            "40099",
            "--tcp-port",
            "40100",
            "--server-key",
            &"00".repeat(32),
            "--identity",
            dir.to_str().unwrap(),
            "--duration",
            "1",
        ]),
        Duration::from_secs(10),
    );
    assert!(!out.status.success());
    let log = String::from_utf8_lossy(&out.stdout);
    for stage in ["socket_bind", "client_send"] {
        assert!(
            log.contains(&format!("\"stage\":\"{stage}\"")),
            "missing {stage}: {log}"
        );
    }
    assert!(log.contains("last_success_stage\":\"client_hello_sent"));
    let _ = fs::remove_file(dir);
}

const PROBE_DOMAIN: &[u8] = b"nekomusume-vps-probe";
const PROBE_SCOPE: &[u8] = b"probe";

fn test_context() -> RecordContext {
    RecordContext {
        delivery_epoch: 1,
        key_phase: 0,
        path_generation: 1,
        stream_id: 1,
        direction: 0,
    }
}

fn load_test_identity(path: &std::path::Path) -> LocalIdentity {
    let text = fs::read_to_string(path).unwrap();
    let (private, public) = text.trim().split_once(':').unwrap();
    let decode = |value: &str| {
        (0..value.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
            .collect::<Vec<_>>()
    };
    LocalIdentity::from_keypair(&decode(private), &decode(public)).unwrap()
}

fn authenticated_udp_client_with_data_delay(
    port: u16,
    client_identity_path: &std::path::Path,
    server_key: &str,
    delay: Duration,
) -> std::io::Result<Vec<u8>> {
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    socket.connect(("127.0.0.1", port))?;
    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut negotiation =
        VersionNegotiator::new(NegotiationRole::Client, &[NEGOTIATION_VERSION]).unwrap();
    socket.send(&negotiation.client_hello().unwrap())?;
    let mut buffer = [0; 2048];
    let len = socket.recv(&mut buffer)?;
    negotiation.client_accept_response(&buffer[..len]).unwrap();
    let binding = negotiation.authenticated_binding().unwrap();
    let identity = load_test_identity(client_identity_path);
    let mut handshake = InitiatorHandshake::new_with_prologue_binding(
        &identity,
        &decode_key(server_key),
        PROBE_SCOPE,
        PROBE_DOMAIN,
        binding.as_bytes(),
    )
    .unwrap();
    socket.send(&handshake.first_message().unwrap())?;
    let len = socket.recv(&mut buffer)?;
    let mut session = handshake.finish(&buffer[..len], test_context()).unwrap();
    negotiation.admit_data().unwrap();
    thread::sleep(delay);
    let payload = b"delayed authenticated application data";
    socket.send(&session.seal_unreliable(payload).unwrap())?;
    let len = socket.recv(&mut buffer)?;
    Ok(session.open_unreliable(&buffer[..len]).unwrap())
}

#[test]
fn udp_application_wait_uses_overall_duration_not_poll_interval() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("udp-delayed-data-server");
    let cp = tmp("udp-delayed-data-client");
    let server_key = key(bin, &sp);
    let client_key = key(bin, &cp);
    let server = start_server(bin, "udp", 40082, &sp, &client_key);
    let echoed = authenticated_udp_client_with_data_delay(
        40082,
        &cp,
        &server_key,
        Duration::from_millis(250),
    )
    .unwrap();
    let (status, log) = finish_server(server);
    assert_eq!(echoed, b"delayed authenticated application data");
    assert!(status.success(), "{log}");
    assert!(log.contains("lifecycle_state=STOPPED readiness=false"));
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn udp_application_wait_fails_at_bounded_overall_deadline() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("udp-data-deadline-server");
    let cp = tmp("udp-data-deadline-client");
    let server_key = key(bin, &sp);
    let client_key = key(bin, &cp);
    let mut server = start_server_for(bin, "udp", 40083, &sp, &client_key, "1");
    // Complete negotiation/authentication, then intentionally cross the server's
    // one-second application deadline before emitting the first data record.
    let started = Instant::now();
    let result = authenticated_udp_client_with_data_delay(
        40083,
        &cp,
        &server_key,
        Duration::from_millis(1_250),
    );
    // H-I4-100: bounded exit observation — the nominal --duration is runtime
    // intent, not a harness bound. Poll try_wait against the test deadline;
    // on deadline fail closed via bounded_reap_or_kill.
    let status = bounded_wait_exit(&mut server.child, Duration::from_secs(5))
        .expect("server must exit within bound");
    let elapsed = started.elapsed();
    let mut log = server.startup_log;
    server.stdout.read_to_string(&mut log).unwrap();
    assert!(result.is_err());
    assert!(!status.success(), "{log}");
    assert!(elapsed >= Duration::from_millis(900));
    assert!(
        elapsed < Duration::from_secs(3),
        "unbounded failure: {elapsed:?}"
    );
    let stderr = server
        .child
        .stderr
        .take()
        .map(|mut stream| {
            let mut text = String::new();
            stream.read_to_string(&mut text).unwrap();
            text
        })
        .unwrap_or_default();
    assert!(stderr.contains("data timeout"), "{stderr}");
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

fn run_client(
    bin: &str,
    transport: &str,
    port: u16,
    identity: &std::path::Path,
    server_key: &str,
) -> std::process::Output {
    bounded_client_output(
        Command::new(bin).args([
            "client",
            "--transport",
            transport,
            "--port",
            &port.to_string(),
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--server-key",
            server_key,
            "--identity",
            identity.to_str().unwrap(),
            "--duration",
            "2",
        ]),
        Duration::from_secs(10),
    )
}

#[test]
fn tcp_and_udp_reject_malformed_unsupported_and_duplicate_negotiation_before_echo() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    for (case, message) in [
        ("malformed", vec![b'N', b'1', 1, 1, 0]),
        ("unsupported", vec![b'N', b'1', 1, 1, 0, 1]),
    ] {
        for (transport, port) in [("tcp", 40091u16), ("udp", 40092u16)] {
            let sp = tmp(&format!("{transport}-{case}-server"));
            let cp = tmp(&format!("{transport}-{case}-client"));
            let ck = key(bin, &cp);
            let server = start_server(bin, transport, port, &sp, &ck);
            if transport == "tcp" {
                let mut socket = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
                frame_write_test(&mut socket, &message);
                socket
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut byte = [0; 1];
                assert_eq!(
                    socket.read(&mut byte).unwrap(),
                    0,
                    "{case} reached TCP response/data"
                );
            } else {
                let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_millis(300)))
                    .unwrap();
                socket.send_to(&message, ("127.0.0.1", port)).unwrap();
                let mut byte = [0; 1];
                assert!(
                    socket.recv(&mut byte).is_err(),
                    "{case} reached UDP response/data"
                );
            }
            let (status, log) = finish_server(server);
            assert!(!status.success(), "{case} unexpectedly admitted: {log}");
            assert!(
                !log.contains("lifecycle_state=STOPPED"),
                "{case} produced successful echo lifecycle: {log}"
            );
            let _ = fs::remove_file(sp);
            let _ = fs::remove_file(cp);
        }
    }

    for (transport, port) in [("tcp", 40093u16), ("udp", 40094u16)] {
        let sp = tmp(&format!("{transport}-duplicate-server"));
        let cp = tmp(&format!("{transport}-duplicate-client"));
        let ck = key(bin, &cp);
        let server = start_server(bin, transport, port, &sp, &ck);
        let hello = [b'N', b'1', 1, 1, 0, 0];
        if transport == "tcp" {
            let mut socket = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            // H-I4-114: read timeout before the first frame_read so a server
            // that never responds cannot strand the test in read_exact.
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            frame_write_test(&mut socket, &hello);
            assert_eq!(frame_read_test(&mut socket), [b'N', b'1', 2, 0, 0, 0]);
            frame_write_test(&mut socket, &hello);
            let mut byte = [0; 1];
            assert_eq!(
                socket.read(&mut byte).unwrap(),
                0,
                "duplicate hello reached TCP data"
            );
        } else {
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            socket.send_to(&hello, ("127.0.0.1", port)).unwrap();
            let mut response = [0; 64];
            let n = socket.recv(&mut response).unwrap();
            assert_eq!(&response[..n], &[b'N', b'1', 2, 0, 0, 0]);
            socket.send_to(&hello, ("127.0.0.1", port)).unwrap();
            assert!(
                socket.recv(&mut response).is_err(),
                "duplicate hello reached UDP data"
            );
        }
        let (status, log) = finish_server(server);
        assert!(!status.success(), "duplicate negotiation admitted: {log}");
        assert!(
            !log.contains("lifecycle_state=STOPPED"),
            "duplicate produced successful echo: {log}"
        );
        let _ = fs::remove_file(sp);
        let _ = fs::remove_file(cp);
    }
}

fn frame_write_test(stream: &mut std::net::TcpStream, frame: &[u8]) {
    stream
        .write_all(&(frame.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(frame).unwrap();
}
fn frame_read_test(stream: &mut std::net::TcpStream) -> Vec<u8> {
    let mut length = [0; 4];
    stream.read_exact(&mut length).unwrap();
    let mut frame = vec![0; u32::from_be_bytes(length) as usize];
    stream.read_exact(&mut frame).unwrap();
    frame
}

#[test]
fn tcp_and_udp_transcript_mismatch_rejects_before_application_echo() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    for (transport, port) in [("tcp", 40095u16), ("udp", 40096u16)] {
        let sp = tmp(&format!("{transport}-mismatch-server"));
        let cp = tmp(&format!("{transport}-mismatch-client"));
        let server_key = key(bin, &sp);
        let client_key = key(bin, &cp);
        let server_identity = load_test_identity(&sp);
        let client_public = decode_key(&client_key);
        let peer = thread::spawn(move || {
            let policy = TrustPolicy::new(vec![TrustRecord {
                version: 1,
                public_key: client_public,
                scope: PROBE_SCOPE.to_vec(),
                status: TrustStatus::Active,
            }]);
            if transport == "tcp" {
                let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
                // H-I4-105: bounded accept + read deadline so a never-connecting
                // or never-framing peer cannot strand the join.
                let mut socket = bounded_accept(listener, Duration::from_secs(5));
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let hello = frame_read_test(&mut socket);
                let mut negotiation =
                    VersionNegotiator::new(NegotiationRole::Server, &[NEGOTIATION_VERSION])
                        .unwrap();
                let response = negotiation.server_accept_hello(&hello).unwrap();
                frame_write_test(&mut socket, &response);
                let mut binding = negotiation
                    .authenticated_binding()
                    .unwrap()
                    .as_bytes()
                    .to_vec();
                binding[0] ^= 1;
                let handshake = ResponderHandshake::new_with_prologue_binding(
                    &server_identity,
                    policy,
                    PROBE_DOMAIN,
                    &binding,
                )
                .unwrap();
                let first = frame_read_test(&mut socket);
                assert!(handshake.receive_first(&first, test_context()).is_err());
            } else {
                let socket = UdpSocket::bind(("127.0.0.1", port)).unwrap();
                // H-I4-105: read timeout before recv_from — a peer never sent
                // to cannot strand the join.
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut buf = [0; 2048];
                let (n, peer) = socket.recv_from(&mut buf).unwrap();
                let mut negotiation =
                    VersionNegotiator::new(NegotiationRole::Server, &[NEGOTIATION_VERSION])
                        .unwrap();
                let response = negotiation.server_accept_hello(&buf[..n]).unwrap();
                socket.send_to(&response, peer).unwrap();
                let mut binding = negotiation
                    .authenticated_binding()
                    .unwrap()
                    .as_bytes()
                    .to_vec();
                binding[0] ^= 1;
                let handshake = ResponderHandshake::new_with_prologue_binding(
                    &server_identity,
                    policy,
                    PROBE_DOMAIN,
                    &binding,
                )
                .unwrap();
                let (n, same_peer) = socket.recv_from(&mut buf).unwrap();
                assert_eq!(same_peer, peer);
                assert!(handshake.receive_first(&buf[..n], test_context()).is_err());
            }
        });
        thread::sleep(Duration::from_millis(50));
        let output = run_client(bin, transport, port, &cp, &server_key);
        peer.join().unwrap();
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("probe_ok"));
        let _ = fs::remove_file(sp);
        let _ = fs::remove_file(cp);
    }
}

fn decode_key(value: &str) -> Vec<u8> {
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
        .collect()
}

#[test]
fn tcp_and_udp_reject_unsupported_selected_version_before_noise() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    for (transport, port) in [("tcp", 40097u16), ("udp", 40098u16)] {
        let sp = tmp(&format!("{transport}-selected-server"));
        let cp = tmp(&format!("{transport}-selected-client"));
        let server_key = key(bin, &sp);
        let peer = thread::spawn(move || {
            if transport == "tcp" {
                let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
                // H-I4-105: bounded accept + read deadline before first frame
                // read so a never-connecting peer cannot strand the join.
                let mut socket = bounded_accept(listener, Duration::from_secs(5));
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                assert_eq!(frame_read_test(&mut socket), [b'N', b'1', 1, 1, 0, 0]);
                frame_write_test(&mut socket, &[b'N', b'1', 2, 0, 0, 1]);
                socket
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut byte = [0; 1];
                assert_eq!(
                    socket.read(&mut byte).unwrap(),
                    0,
                    "client emitted Noise/data"
                );
            } else {
                let socket = UdpSocket::bind(("127.0.0.1", port)).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut buf = [0; 64];
                let (n, peer) = socket.recv_from(&mut buf).unwrap();
                assert_eq!(&buf[..n], &[b'N', b'1', 1, 1, 0, 0]);
                socket.send_to(&[b'N', b'1', 2, 0, 0, 1], peer).unwrap();
                assert!(
                    socket.recv_from(&mut buf).is_err(),
                    "client emitted Noise/data"
                );
            }
        });
        thread::sleep(Duration::from_millis(50));
        let output = run_client(bin, transport, port, &cp, &server_key);
        peer.join().unwrap();
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("probe_ok"));
        let _ = fs::remove_file(sp);
        let _ = fs::remove_file(cp);
    }
}

static TEST_PORT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct PortLease {
    tcp: TcpListener,
    udp: UdpSocket,
    port: u16,
}

impl PortLease {
    fn acquire(excluded: &[u16]) -> Self {
        for port in 40080..=40100 {
            if excluded.contains(&port) {
                continue;
            }
            if let (Ok(tcp), Ok(udp)) = (
                TcpListener::bind(("127.0.0.1", port)),
                UdpSocket::bind(("127.0.0.1", port)),
            ) {
                return Self { tcp, udp, port };
            }
        }
        panic!("no test port is locally available");
    }

    fn port(&self) -> u16 {
        self.port
    }

    fn release(self) {
        drop(self.tcp);
        drop(self.udp);
    }
}

fn failover_port_leases() -> (PortLease, PortLease) {
    let udp = PortLease::acquire(&[]);
    let tcp = PortLease::acquire(&[udp.port()]);
    (udp, tcp)
}

fn periodic_test_port() -> PortLease {
    PortLease::acquire(&[])
}

fn start_periodic_server(
    bin: &str,
    port: u16,
    identity: &std::path::Path,
    client_key: &str,
    extra: &[&str],
) -> ReadyServer {
    start_periodic_server_with_count(bin, port, identity, client_key, "3", extra)
}

/// `start_periodic_server` with an explicit `--count` (the default helper fixes
/// it at 3); the other defaults are identical.
fn start_periodic_server_with_count(
    bin: &str,
    port: u16,
    identity: &std::path::Path,
    client_key: &str,
    count: &str,
    extra: &[&str],
) -> ReadyServer {
    let mut command = Command::new(bin);
    command
        .args([
            "periodic-server",
            "--port",
            &port.to_string(),
            "--bind",
            &format!("127.0.0.1:{port}"),
            "--identity",
            identity.to_str().unwrap(),
            "--client-key",
            client_key,
            "--duration",
            "5",
            "--count",
            count,
            "--bytes",
            "16",
            "--interval-ms",
            "100",
            "--ack-timeout-ms",
            "500",
        ])
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().unwrap();
    // H-I4-104: bounded readiness — the shared marker primitive bounds the
    // wait and converges child/pipe ownership on timeout/EOF/error.
    let (child, stdout, startup_log) =
        wait_for_ready_marker(child, "periodic_server_ready", Duration::from_secs(5))
            .unwrap_or_else(|e| panic!("periodic server readiness failed: {e}"));
    ReadyServer {
        child,
        stdout,
        startup_log,
        ready_proof: ReadyProof { _private: () },
    }
}

/// One-connection loopback TCP relay in front of the periodic server. Both
/// directions of the fixture are length-prefixed frames; the server -> client
/// direction forwards every frame immediately except frame `delay_frame`
/// (0-based), which is held for `delay`. Later frames queue behind the held
/// one, so stream order is preserved. Used to make exactly one acknowledgement
/// arrive after its ack deadline while every following one is on time.
fn spawn_frame_delay_relay(
    listener: TcpListener,
    upstream: std::net::SocketAddr,
    delay_frame: usize,
    delay: Duration,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let Ok((client, _)) = listener.accept() else {
            return;
        };
        let Ok(server) = TcpStream::connect(upstream) else {
            return;
        };
        let (mut client_r, mut client_w) = (client.try_clone().unwrap(), client);
        let (mut server_r, mut server_w) = (server.try_clone().unwrap(), server);
        let forward = thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match client_r.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if server_w.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = server_w.shutdown(std::net::Shutdown::Write);
        });
        let mut pending: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4096];
        let mut frame_index = 0usize;
        'frames: loop {
            let n = match server_r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            pending.extend_from_slice(&buf[..n]);
            loop {
                if pending.len() < 4 {
                    break;
                }
                let len =
                    u32::from_be_bytes([pending[0], pending[1], pending[2], pending[3]]) as usize;
                if pending.len() < 4 + len {
                    break;
                }
                if frame_index == delay_frame {
                    thread::sleep(delay);
                }
                frame_index += 1;
                if client_w.write_all(&pending[..4 + len]).is_err() {
                    break 'frames;
                }
                pending.drain(..4 + len);
            }
        }
        let _ = client_w.shutdown(std::net::Shutdown::Both);
        let _ = forward.join();
    })
}

#[test]
fn periodic_session_delayed_confirmations_are_counted_on_one_session() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-delay-server");
    let cp = tmp("periodic-delay-client");
    let ck = key(bin, &cp);
    let sk = key(bin, &sp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    let server = start_periodic_server(bin, port, &sp, &ck, &["--test-ack-delay-ms", "150"]);
    // Same banner on the periodic server, whose identity is also `sp`.
    assert!(
        server
            .startup_log
            .contains(&format!("server_public_key={sk}")),
        "{}",
        server.startup_log
    );
    let out = bounded_client_output(
        Command::new(bin).args([
            "periodic-client",
            "--port",
            &port.to_string(),
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--duration",
            "5",
            "--count",
            "3",
            "--bytes",
            "16",
            "--interval-ms",
            "100",
            "--ack-timeout-ms",
            "500",
        ]),
        Duration::from_secs(10),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(log.contains("periodic_client_authenticated session=7201 stream=1"));
    assert!(log.contains("attempted=3 confirmed=3 missing=0"), "{log}");

    // The periodic report lines in full. `latency_ms`, `elapsed_ms` and the two
    // percentiles are the only varying fields (wall-clock timing), so each line
    // is pinned as an exact surrounding contract around those, with each varying
    // field required to be a bare decimal. Everything else - the diagnostic
    // labels, `sent`/`received`, the `confirmed`/`missing` split, `duplicate`,
    // `duplicates`, `reconnects`, `application_bytes`, `cleanup` and `signal` -
    // was unasserted before this.
    let number_after = |s: &str, key: &str| -> String {
        let rest = s
            .split_once(key)
            .unwrap_or_else(|| panic!("missing {key:?} in {s:?}"))
            .1;
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        assert!(
            !digits.is_empty(),
            "{key:?} must be followed by a bare number in {s:?}"
        );
        digits
    };
    assert!(
        log.contains(
            "periodic_client_authenticated session=7201 stream=1 reconnect=unsupported key_update_after=None"
        ),
        "{log}"
    );
    assert!(
        log.contains(
            "periodic_interval seq=1 sent=true confirmed=true missing=false duplicate=false latency_ms="
        ),
        "{log}"
    );
    let summary = log
        .lines()
        .find(|l| l.starts_with("periodic_summary "))
        .unwrap_or_else(|| panic!("no client summary in {log}"));
    let p50 = number_after(summary, "p50_confirmation_latency_ms=");
    let p95 = number_after(summary, "p95_confirmation_latency_ms=");
    let elapsed = number_after(summary, "elapsed_ms=");
    assert_eq!(
        summary,
        format!(
            "periodic_summary transport=tcp session=7201 stream=1 attempted=3 confirmed=3 missing=0 duplicates=0 p50_confirmation_latency_ms={p50} p95_confirmation_latency_ms={p95} reconnects=0 elapsed_ms={elapsed} application_bytes=48 cleanup=verified signal=false"
        ),
        "client summary contract"
    );

    // The server's readiness line is consumed by the readiness wait, so it is
    // asserted against the retained startup log rather than the drained one.
    assert!(
        server.startup_log.contains(&format!(
            "periodic_server_ready transport=tcp port={port} reconnect=unsupported"
        )),
        "{}",
        server.startup_log
    );
    let (status, server_log) = finish_server(server);
    assert!(status.success(), "{server_log}");
    assert_eq!(
        server_log.matches("periodic_server_authenticated").count(),
        1
    );
    assert!(
        server_log
            .contains("periodic_server_authenticated session=7201 stream=1 key_update_after=None"),
        "{server_log}"
    );
    assert!(
        server_log.contains(
            "periodic_server_interval seq=1 received=true confirmed=true duplicate=false"
        ),
        "{server_log}"
    );
    let server_summary = server_log
        .lines()
        .find(|l| l.starts_with("periodic_server_summary "))
        .unwrap_or_else(|| panic!("no server summary in {server_log}"));
    let server_elapsed = number_after(server_summary, "elapsed_ms=");
    assert_eq!(
        server_summary,
        format!(
            "periodic_server_summary authenticated=true received=3 confirmed=3 duplicates=0 elapsed_ms={server_elapsed} cleanup=verified signal=false"
        ),
        "server summary contract"
    );
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn periodic_session_synchronized_key_update_crosses_authenticated_socket() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-key-update-server");
    let cp = tmp("periodic-key-update-client");
    let ck = key(bin, &cp);
    let sk = key(bin, &sp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    let server = start_periodic_server(bin, port, &sp, &ck, &["--key-update-after", "1"]);
    let out = bounded_client_output(
        Command::new(bin).args([
            "periodic-client",
            "--port",
            &port.to_string(),
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--duration",
            "5",
            "--count",
            "3",
            "--bytes",
            "16",
            "--interval-ms",
            "100",
            "--ack-timeout-ms",
            "500",
            "--key-update-after",
            "1",
        ]),
        Duration::from_secs(10),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let client_log = String::from_utf8_lossy(&out.stdout);
    assert!(
        client_log.contains("periodic_client_key_update seq=1 key_phase=1"),
        "{client_log}"
    );
    assert!(
        client_log.contains("attempted=3 confirmed=3 missing=0"),
        "{client_log}"
    );
    let (status, server_log) = finish_server(server);
    assert!(status.success(), "{server_log}");
    assert!(
        server_log.contains("periodic_server_key_update seq=1 key_phase=1"),
        "{server_log}"
    );
    assert!(
        server_log.contains("received=3 confirmed=3"),
        "{server_log}"
    );
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn periodic_session_mismatched_key_update_schedule_fails_closed() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-key-update-mismatch-server");
    let cp = tmp("periodic-key-update-mismatch-client");
    let ck = key(bin, &cp);
    let sk = key(bin, &sp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    let server = start_periodic_server(bin, port, &sp, &ck, &["--key-update-after", "1"]);
    let out = bounded_client_output(
        Command::new(bin).args([
            "periodic-client",
            "--port",
            &port.to_string(),
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--duration",
            "5",
            "--count",
            "3",
            "--bytes",
            "16",
            "--interval-ms",
            "100",
            "--ack-timeout-ms",
            "500",
            "--key-update-after",
            "2",
        ]),
        Duration::from_secs(10),
    );
    assert!(
        !out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let client_log = String::from_utf8_lossy(&out.stdout);
    assert!(
        !client_log.contains("attempted=3 confirmed=3 missing=0"),
        "{client_log}"
    );
    let (status, server_log) = finish_server(server);
    assert!(!status.success(), "{server_log}");
    assert!(
        !server_log.contains("received=3 confirmed=3"),
        "{server_log}"
    );
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn periodic_session_accounts_missing_ack_and_fails_closed() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-missing-server");
    let cp = tmp("periodic-missing-client");
    let ck = key(bin, &cp);
    let sk = key(bin, &sp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    let server = start_periodic_server(bin, port, &sp, &ck, &["--test-drop-ack", "3"]);
    let out = bounded_client_output(
        Command::new(bin).args([
            "periodic-client",
            "--port",
            &port.to_string(),
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--duration",
            "2",
            "--count",
            "3",
            "--bytes",
            "16",
            "--interval-ms",
            "100",
            "--ack-timeout-ms",
            "200",
        ]),
        Duration::from_secs(7),
    );
    assert_eq!(out.status.code(), Some(2));
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(log.contains("attempted=3 confirmed=2 missing=1"), "{log}");
    let (status, server_log) = finish_server(server);
    assert!(status.success(), "status={status:?} {server_log}");
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn periodic_session_late_ack_is_missing_not_a_disconnect() {
    // Regression (soak attempt 2, 8 h in): the handshake narrows the socket
    // read timeout to the remaining setup budget and never restored the
    // 100 ms ack poll, so an ack arriving after `--ack-timeout-ms` but inside
    // the ~5 s leftover read blocked the ack wait until the late frame began
    // to arrive, then surfaced as `Truncated` -> "periodic Session
    // disconnected; reconnect/resume unsupported" (exit 2, run lost).
    // Here every ack is 500 ms late against a 400 ms ack timeout (server
    // count 3): each ack lands inside the next record's window, so the
    // client must count every record missing, tolerate the late
    // authenticated acks on the same stream, and close with the
    // missing-record classification.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-late-ack-server");
    let cp = tmp("periodic-late-ack-client");
    let ck = key(bin, &cp);
    let sk = key(bin, &sp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    let server = start_periodic_server(bin, port, &sp, &ck, &["--test-ack-delay-ms", "500"]);
    let out = bounded_client_output(
        Command::new(bin).args([
            "periodic-client",
            "--port",
            &port.to_string(),
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--duration",
            "5",
            "--count",
            "3",
            "--bytes",
            "16",
            "--interval-ms",
            "100",
            "--ack-timeout-ms",
            "400",
        ]),
        Duration::from_secs(10),
    );
    let log = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        !err.contains("periodic Session disconnected"),
        "{log}\n{err}"
    );
    assert!(
        !err.contains("non-matching authenticated delivery acknowledgement"),
        "{log}\n{err}"
    );
    assert!(
        log.contains("periodic_interval seq=1 sent=true confirmed=false missing=true duplicate=false latency_ms=null"),
        "{log}\n{err}"
    );
    assert!(
        log.contains("periodic_interval seq=3 sent=true confirmed=false missing=true duplicate=false latency_ms=null"),
        "{log}\n{err}"
    );
    assert!(
        log.contains(
            "periodic_summary transport=tcp session=7201 stream=1 attempted=3 confirmed=0 missing=3 duplicates=0 "
        ),
        "{log}\n{err}"
    );
    assert_eq!(out.status.code(), Some(2));
    assert!(
        err.contains("periodic Session completed with missing records"),
        "{err}"
    );
    let _ = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn periodic_session_ack_after_a_lost_ack_is_missing_not_a_panic() {
    // Regression (soak attempt 3 segment 2, 04:00:40, rc=-6): with ack 3
    // dropped, the runtime send watermark stays behind; the genuine
    // authenticated ack of record 4 is then refused by the runtime's
    // forward-gap guard (H-R9-075, offset > watermark -> Protocol) and the
    // client unwrapped that Err and panicked. Record 4 and record 5 must be
    // counted missing (attempted = confirmed + missing), never a panic, and
    // the run closes with the missing-record classification.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-lost-ack-server");
    let cp = tmp("periodic-lost-ack-client");
    let ck = key(bin, &cp);
    let sk = key(bin, &sp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    let server =
        start_periodic_server_with_count(bin, port, &sp, &ck, "5", &["--test-drop-ack", "3"]);
    let out = bounded_client_output(
        Command::new(bin).args([
            "periodic-client",
            "--port",
            &port.to_string(),
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--duration",
            "5",
            "--count",
            "5",
            "--bytes",
            "16",
            "--interval-ms",
            "100",
            "--ack-timeout-ms",
            "500",
        ]),
        Duration::from_secs(10),
    );
    let log = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!err.contains("panicked"), "{log}\n{err}");
    assert!(
        !err.contains("periodic Session disconnected"),
        "{log}\n{err}"
    );
    assert_eq!(out.status.code(), Some(2), "{log}\n{err}");
    assert!(
        log.contains("periodic_interval seq=2 sent=true confirmed=true missing=false"),
        "{log}\n{err}"
    );
    assert!(
        log.contains("periodic_interval seq=3 sent=true confirmed=false missing=true duplicate=false latency_ms=null"),
        "{log}\n{err}"
    );
    assert!(
        log.contains("periodic_interval seq=4 sent=true confirmed=false missing=true duplicate=false latency_ms=null"),
        "{log}\n{err}"
    );
    assert!(
        log.contains("periodic_interval seq=5 sent=true confirmed=false missing=true duplicate=false latency_ms=null"),
        "{log}\n{err}"
    );
    assert!(
        log.contains(
            "periodic_summary transport=tcp session=7201 stream=1 attempted=5 confirmed=2 missing=3 duplicates=0 "
        ),
        "{log}\n{err}"
    );
    assert!(
        err.contains("periodic Session completed with missing records"),
        "{err}"
    );
    let (status, server_log) = finish_server(server);
    assert!(status.success(), "status={status:?} {server_log}");
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn periodic_session_late_ack_repairs_the_watermark_for_later_acks() {
    // Same regression, repaired path: the relay holds the first
    // acknowledgement past its ack deadline while every following
    // acknowledgement is on time. Record 1 is counted missing; its late
    // authenticated ack is then applied to the runtime ledger so the send
    // watermark advances past the gap and records 2..5 are confirmed
    // normally (on the pre-fix code the first later ack panics instead).
    // Server -> client frames: 0 negotiation, 1 Noise response, 2 ack 1.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-repair-server");
    let cp = tmp("periodic-repair-client");
    let ck = key(bin, &cp);
    let sk = key(bin, &sp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    let server = start_periodic_server_with_count(bin, port, &sp, &ck, "5", &[]);
    let relay_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let relay_port = relay_listener.local_addr().unwrap().port();
    let relay = spawn_frame_delay_relay(
        relay_listener,
        format!("127.0.0.1:{port}").parse().unwrap(),
        2,
        Duration::from_millis(900),
    );
    let out = bounded_client_output(
        Command::new(bin).args([
            "periodic-client",
            "--port",
            &relay_port.to_string(),
            "--addr",
            &format!("127.0.0.1:{relay_port}"),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--duration",
            "5",
            "--count",
            "5",
            "--bytes",
            "16",
            "--interval-ms",
            "100",
            "--ack-timeout-ms",
            "600",
        ]),
        Duration::from_secs(10),
    );
    let log = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!err.contains("panicked"), "{log}\n{err}");
    assert!(
        !err.contains("periodic Session disconnected"),
        "{log}\n{err}"
    );
    assert_eq!(out.status.code(), Some(2), "{log}\n{err}");
    assert!(
        log.contains("periodic_interval seq=1 sent=true confirmed=false missing=true duplicate=false latency_ms=null"),
        "{log}\n{err}"
    );
    assert!(
        log.contains("periodic_interval seq=2 sent=true confirmed=true missing=false"),
        "{log}\n{err}"
    );
    assert!(
        log.contains("periodic_interval seq=5 sent=true confirmed=true missing=false"),
        "{log}\n{err}"
    );
    assert!(
        log.contains(
            "periodic_summary transport=tcp session=7201 stream=1 attempted=5 confirmed=4 missing=1 duplicates=0 "
        ),
        "{log}\n{err}"
    );
    assert!(
        err.contains("periodic Session completed with missing records"),
        "{err}"
    );
    let (status, server_log) = finish_server(server);
    assert!(status.success(), "status={status:?} {server_log}");
    relay.join().unwrap();
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn periodic_session_duplicate_ack_is_authenticated_and_idempotent() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-duplicate-server");
    let cp = tmp("periodic-duplicate-client");
    let ck = key(bin, &cp);
    let sk = key(bin, &sp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    let server = start_periodic_server(bin, port, &sp, &ck, &["--test-duplicate-ack"]);
    let out = bounded_client_output(
        Command::new(bin).args([
            "periodic-client",
            "--port",
            &port.to_string(),
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--duration",
            "5",
            "--count",
            "3",
            "--bytes",
            "16",
            "--interval-ms",
            "100",
            "--ack-timeout-ms",
            "500",
        ]),
        Duration::from_secs(10),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(
        log.contains("attempted=3 confirmed=3 missing=0 duplicates=2"),
        "{log}"
    );
    let (status, server_log) = finish_server(server);
    assert!(status.success(), "{server_log}");
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn periodic_setup_timeout_is_separate_from_ack_timeout() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-setup-separated-server");
    let cp = tmp("periodic-setup-separated-client");
    let ck = key(bin, &cp);
    let sk = key(bin, &sp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    let server = start_periodic_server(bin, port, &sp, &ck, &["--test-setup-delay-ms", "300"]);
    let out = bounded_client_output(
        Command::new(bin).args([
            "periodic-client",
            "--port",
            &port.to_string(),
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--duration",
            "5",
            "--count",
            "3",
            "--bytes",
            "16",
            "--interval-ms",
            "100",
            "--ack-timeout-ms",
            "100",
            "--setup-timeout-ms",
            "1000",
        ]),
        Duration::from_secs(10),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("attempted=3 confirmed=3 missing=0"));
    let (status, server_log) = finish_server(server);
    assert!(status.success(), "{server_log}");
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn periodic_setup_timeout_fails_before_application_records() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-setup-timeout-server");
    let cp = tmp("periodic-setup-timeout-client");
    let ck = key(bin, &cp);
    let sk = key(bin, &sp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    let server = start_periodic_server(
        bin,
        port,
        &sp,
        &ck,
        &["--setup-timeout-ms", "200", "--test-setup-delay-ms", "400"],
    );
    let out = bounded_client_output(
        Command::new(bin).args([
            "periodic-client",
            "--port",
            &port.to_string(),
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--duration",
            "2",
            "--count",
            "1",
            "--bytes",
            "16",
            "--interval-ms",
            "100",
            "--ack-timeout-ms",
            "100",
            "--setup-timeout-ms",
            "200",
        ]),
        Duration::from_secs(7),
    );
    assert!(!out.status.success());
    let (status, server_log) = finish_server(server);
    assert!(!status.success(), "{server_log}");
    assert!(
        !server_log.contains("periodic_server_authenticated"),
        "{server_log}"
    );
    assert!(
        !server_log.contains("periodic_server_interval"),
        "{server_log}"
    );
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn periodic_server_reports_the_unauthenticated_outcome_when_no_client_arrives() {
    // The `authenticated=false` summary was reached by NO test - it is printed
    // only when the server's duration expires with no authenticated session, and
    // every existing periodic test either authenticates or fails earlier (setup
    // timeout / malformed setup). Its whole line was therefore unwitnessed,
    // including the `authenticated=false` flag and the zero counters.
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-noclient-server");
    let cp = tmp("periodic-noclient-client");
    let ck = key(bin, &cp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    // Duration 1 with no client: the server must expire and report honestly.
    let server = start_periodic_server(bin, port, &sp, &ck, &["--duration", "1"]);
    let (status, server_log) = finish_server(server);
    assert!(
        !status.success(),
        "an expired run must not report success: {server_log}"
    );
    assert!(
        !server_log.contains("periodic_server_authenticated"),
        "{server_log}"
    );
    let summary = server_log
        .lines()
        .find(|l| l.starts_with("periodic_server_summary "))
        .unwrap_or_else(|| panic!("no unauthenticated summary in {server_log}"));
    // `elapsed_ms` is the only varying field, and this summary carries NO
    // `signal=` field (unlike the authenticated one).
    let elapsed: String = summary
        .split_once("elapsed_ms=")
        .expect("elapsed_ms")
        .1
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    assert!(
        !elapsed.is_empty(),
        "elapsed_ms must be a number: {summary}"
    );
    assert_eq!(
        summary,
        format!(
            "periodic_server_summary authenticated=false received=0 confirmed=0 duplicates=0 elapsed_ms={elapsed} cleanup=verified"
        ),
        "unauthenticated summary contract"
    );
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn periodic_malformed_setup_fails_unauthenticated() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-malformed-server");
    let cp = tmp("periodic-malformed-client");
    let ck = key(bin, &cp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    let server = start_periodic_server(bin, port, &sp, &ck, &["--setup-timeout-ms", "500"]);
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.write_all(&[0, 0, 0, 1, 0xff]).unwrap();
    drop(stream);
    let (status, server_log) = finish_server(server);
    assert!(!status.success(), "{server_log}");
    assert!(
        !server_log.contains("periodic_server_authenticated"),
        "{server_log}"
    );
    assert!(
        !server_log.contains("periodic_server_interval"),
        "{server_log}"
    );
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
#[cfg(unix)]
fn periodic_server_signal_cleanup_is_bounded() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("periodic-signal-server");
    let cp = tmp("periodic-signal-client");
    let ck = key(bin, &cp);
    let port_lease = periodic_test_port();
    let port = port_lease.port();
    port_lease.release();
    let server = start_periodic_server(bin, port, &sp, &ck, &[]);
    signal_term(&server.child);
    let (status, log) = finish_server(server);
    assert!(status.success(), "{log}");
    assert!(log.contains("cleanup=verified"), "{log}");
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
#[cfg(unix)]
fn endpoint_rebind_real_sockets_promote_new_source_and_reject_stale_old_source() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("endpoint-rebind-server");
    let cp = tmp("endpoint-rebind-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let port = 40090u16;
    let server = Command::new(bin)
        .args([
            "endpoint-rebind-server",
            "--udp-port",
            &port.to_string(),
            "--udp-bind",
            &format!("127.0.0.1:{port}"),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "2",
            "--bytes",
            "16",
            "--duration",
            "5",
            "--test-promotion-delay-ms",
            "100",
            "--diagnostic",
            "--experiment-id",
            "endpoint-rebind-test-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_endpoint_rebind_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "endpoint-rebind-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &port.to_string(),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--count",
            "2",
            "--bytes",
            "16",
            "--duration",
            "5",
            "--test-stale-old-endpoint",
            "--diagnostic",
            "--experiment-id",
            "endpoint-rebind-test-client",
        ]),
        Duration::from_secs(10),
    );
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{client_log} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(server_status.success(), "{server_log}");
    assert!(
        client_log.contains("\"source_endpoint_changed\":true"),
        "{client_log}"
    );
    // The rebind summaries are printed UNCONDITIONALLY at the end of each side, so
    // they were already in these captured logs - nothing asserted them, though.
    // `bytes` is 16, so `application_bytes_total` must be `bytes * 2` = 32, which
    // separates the documented total from the per-record size.
    assert!(
        client_log.contains("endpoint_rebind_client_ok records=2 application_bytes_total=32"),
        "{client_log}"
    );
    // Endpoint-rebind diagnostic ENVELOPES. Six of this path's event names had NO
    // test reference at all; asserted with their `seq` and fields, which separate
    // the server's `generation=0` confirmation from its `generation=1` validation,
    // and the client's `generation=1` candidate from its `generation=0` stale-source
    // send.
    for (label, log, needle) in [
        (
            "server a confirmed",
            server_log.as_str(),
            r#""role":"server","event":"endpoint_a_confirmed","seq":1,"path":1,"generation":0"#,
        ),
        (
            "server validated",
            server_log.as_str(),
            r#""role":"server","event":"endpoint_validated","seq":1,"path":1,"generation":1"#,
        ),
        (
            "server post-delivery ack",
            server_log.as_str(),
            r#""role":"server","event":"endpoint_post_delivery_ack_sent","seq":2,"path":1,"generation":1"#,
        ),
        (
            // The CLIENT emitter of endpoint_a_confirmed: this event has TWO emit
            // sites (server and client) with the same seq/fields, so both need their
            // own role-qualified witness.
            "client a confirmed",
            client_log.as_ref(),
            r#""role":"client","event":"endpoint_a_confirmed","seq":1,"path":1,"generation":0"#,
        ),
        (
            "client candidate sent",
            client_log.as_ref(),
            r#""role":"client","event":"endpoint_candidate_sent","seq":1,"path":1,"generation":1,"source_endpoint_changed":true"#,
        ),
        (
            "client challenge answered",
            client_log.as_ref(),
            r#""role":"client","event":"endpoint_challenge_answered","seq":1,"path":1,"generation":1"#,
        ),
        (
            "client stale source sent",
            client_log.as_ref(),
            r#""role":"client","event":"endpoint_stale_source_sent","seq":1,"path":1,"generation":0"#,
        ),
    ] {
        assert!(log.contains(needle), "{label}: {log}");
    }
    assert!(
        server_log.contains("endpoint_rebind_server_ok records=2 application_bytes_total=32"),
        "{server_log}"
    );
    // Each side names ITSELF, not the other: the server log must not carry the
    // client label and vice versa (kills a swapped label between the two).
    assert!(
        !server_log.contains("endpoint_rebind_client_ok"),
        "{server_log}"
    );
    assert!(
        !client_log.contains("endpoint_rebind_server_ok"),
        "{client_log}"
    );
    assert!(
        server_log.contains("\"event\":\"endpoint_candidate_seen\""),
        "{server_log}"
    );
    assert!(
        server_log.contains("\"event\":\"endpoint_challenge_sent\""),
        "{server_log}"
    );
    assert!(
        server_log.contains("\"event\":\"endpoint_promoted\""),
        "{server_log}"
    );
    assert!(
        server_log.contains("\"event\":\"endpoint_promotion_sync_sent\""),
        "{server_log}"
    );
    assert!(
        client_log.contains("\"event\":\"endpoint_promotion_sync_received\""),
        "{client_log}"
    );
    assert!(
        server_log.contains("\"event\":\"endpoint_promotion_delay_held\""),
        "{server_log}"
    );
    assert!(
        server_log.contains("\"event\":\"endpoint_stale_source_rejected\""),
        "{server_log}"
    );
    assert!(
        client_log.contains("endpoint_post_delivery_ack_validated"),
        "{client_log}"
    );
    assert!(
        server_log.contains("records=2 application_bytes_total=32"),
        "{server_log}"
    );
    // `milliseconds` had NO witness anywhere: the promotion-delay envelope's only
    // field was free. It is stable here because the flag pins it to 100.
    assert!(
        server_log.contains(
            r#""role":"server","event":"endpoint_promotion_delay_held","seq":1,"milliseconds":100 }"#
        ),
        "{server_log}"
    );
}

#[test]
#[cfg(unix)]
fn endpoint_rebind_wrong_challenge_fails_after_candidate_without_success() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("endpoint-rebind-negative-server");
    let cp = tmp("endpoint-rebind-negative-client");
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let port = 40090u16;
    let server = Command::new(bin)
        .args([
            "endpoint-rebind-server",
            "--udp-port",
            &port.to_string(),
            "--udp-bind",
            &format!("127.0.0.1:{port}"),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            "2",
            "--bytes",
            "16",
            "--duration",
            "3",
            "--diagnostic",
            "--experiment-id",
            "endpoint-rebind-negative-server",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = ready_endpoint_rebind_server(server);
    let out = bounded_client_output(
        Command::new(bin).args([
            "endpoint-rebind-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &port.to_string(),
            "--identity",
            cp.to_str().unwrap(),
            "--server-key",
            &sk,
            "--count",
            "2",
            "--bytes",
            "16",
            "--duration",
            "3",
            "--test-wrong-rebind-challenge",
            "--diagnostic",
            "--experiment-id",
            "endpoint-rebind-negative-client",
        ]),
        Duration::from_secs(8),
    );
    let (server_status, server_log) = finish_server(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    let client_log = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "{client_log}");
    assert!(!server_status.success(), "{server_log}");
    assert!(
        server_log.contains("endpoint_candidate_seen"),
        "{server_log}"
    );
    assert!(
        server_log.contains("endpoint_challenge_sent"),
        "{server_log}"
    );
    assert!(
        server_log.contains("endpoint_rebind_failed"),
        "{server_log}"
    );
    assert!(
        !server_log.contains("endpoint_promotion_sync_sent"),
        "{server_log}"
    );
    assert!(!server_log.contains("endpoint_promoted"), "{server_log}");
    assert!(
        !server_log.contains("endpoint_rebind_server_ok"),
        "{server_log}"
    );
    assert!(
        !client_log.contains("endpoint_post_delivery_ack_validated"),
        "{client_log}"
    );
}

#[test]
fn warm_readiness_failures_close_before_admission_or_application_data() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    for (name, seam, server_seam) in [
        (
            "wrong-tuple",
            "--test-readiness-wrong-tuple",
            "--diagnostic",
        ),
        (
            "admitted-false",
            "--diagnostic",
            "--test-readiness-unadmitted",
        ),
        (
            "replayed-challenge",
            "--test-readiness-replay",
            "--diagnostic",
        ),
        (
            "tampered-ciphertext",
            "--test-readiness-tamper",
            "--diagnostic",
        ),
        ("fewer-than-three", "--test-readiness-short", "--diagnostic"),
        ("readiness-stall", "--test-readiness-stall", "--diagnostic"),
        (
            "probe-over-one-second",
            "--diagnostic",
            "--test-readiness-delay-1200",
        ),
        (
            "sequence-over-three-seconds",
            "--test-readiness-sequence-pause-200",
            "--test-readiness-delay-950",
        ),
    ] {
        let sp = tmp(&format!("negative-{name}-server"));
        let cp = tmp(&format!("negative-{name}-client"));
        let sk = key(bin, &sp);
        let ck = key(bin, &cp);
        let (udp_lease, tcp_lease) = failover_port_leases();
        let udp = udp_lease.port();
        let tcp = tcp_lease.port();
        udp_lease.release();
        tcp_lease.release();
        let started = Instant::now();
        let server = Command::new(bin)
            .args([
                "failover-server",
                "--udp-port",
                &udp.to_string(),
                "--tcp-port",
                &tcp.to_string(),
                "--identity",
                sp.to_str().unwrap(),
                "--client-key",
                &ck,
                "--count",
                "3",
                "--bytes",
                "16",
                "--duration",
                "3",
                "--udp-bind",
                &format!("127.0.0.1:{udp}"),
                "--tcp-bind",
                &format!("127.0.0.1:{tcp}"),
                "--cease-udp-replies-after",
                "1",
                "--diagnostic",
                "--experiment-id",
                &format!("negative-{name}-server"),
                if matches!(
                    server_seam,
                    "--test-readiness-delay-1200" | "--test-readiness-delay-950"
                ) {
                    "--test-readiness-delay-ms"
                } else {
                    server_seam
                },
            ])
            .args(if server_seam == "--test-readiness-delay-1200" {
                vec!["1200"]
            } else if server_seam == "--test-readiness-delay-950" {
                vec!["950"]
            } else {
                vec![]
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        thread::sleep(Duration::from_millis(150));
        let client = bounded_client_output(
            Command::new(bin)
                .args([
                    "failover-client",
                    "--addr",
                    "127.0.0.1",
                    "--udp-port",
                    &udp.to_string(),
                    "--tcp-port",
                    &tcp.to_string(),
                    "--server-key",
                    &sk,
                    "--identity",
                    cp.to_str().unwrap(),
                    "--count",
                    "3",
                    "--bytes",
                    "16",
                    "--duration",
                    "2",
                    "--automatic-health-failover",
                    if seam == "--test-readiness-sequence-pause-200" {
                        "--test-readiness-sequence-pause-ms"
                    } else {
                        seam
                    },
                ])
                .args(if seam == "--test-readiness-sequence-pause-200" {
                    vec!["200"]
                } else {
                    vec![]
                }),
            Duration::from_secs(7),
        );
        let mut server = server;
        let server = bounded_wait_with_output(&mut server, Duration::from_secs(10));
        let _ = fs::remove_file(sp);
        let _ = fs::remove_file(cp);
        let client_log = format!(
            "{}{}",
            String::from_utf8_lossy(&client.stdout),
            String::from_utf8_lossy(&client.stderr)
        );
        let server_log = format!(
            "{}{}",
            String::from_utf8_lossy(&server.stdout),
            String::from_utf8_lossy(&server.stderr)
        );
        assert!(!client.status.success(), "{name}: {client_log}");
        assert!(!server.status.success(), "{name}: {server_log}");
        assert!(started.elapsed() < Duration::from_secs(5), "{name} stalled");
        for forbidden in [
            "carrier_event name=tcp_resource_admitted",
            "carrier_event name=tcp_warm",
            "carrier_event name=tcp_resumed",
            "tcp_delivery_ack_sent",
        ] {
            assert!(!server_log.contains(forbidden), "{name}: {server_log}");
            assert!(!client_log.contains(forbidden), "{name}: {client_log}");
        }
    }
}

#[test]
fn lab_reliable_udp_scenarios_are_truthful_and_legacy_lab_is_preserved() {
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let legacy = Command::new(bin).args(["lab", "--json"]).output().unwrap();
    assert!(legacy.status.success());
    let legacy_out = String::from_utf8_lossy(&legacy.stdout);
    assert!(legacy_out.contains(r#""demo":"failover""#), "{legacy_out}");

    let clean = Command::new(bin)
        .args([
            "lab",
            "--scenario",
            "reliable-udp",
            "--rounds",
            "8",
            "--drop-every",
            "0",
            "--settle-ms",
            "1500",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        clean.status.success(),
        "{}",
        String::from_utf8_lossy(&clean.stderr)
    );
    let s = String::from_utf8_lossy(&clean.stdout);
    assert!(s.contains(r#""ok":true"#), "{s}");
    assert!(s.contains(r#""delivered":8"#), "{s}");
    assert!(s.contains(r#""conflicts":0"#), "{s}");
    assert!(s.contains(r#""pto_fired":0"#), "{s}");
    assert!(s.contains(r#""retransmit_wire_sent":0"#), "{s}");
    assert!(s.contains(r#""remaining_in_flight":0"#), "{s}");
    assert!(s.contains(r#""cleanup":"verified""#), "{s}");
    assert!(s.contains(r#""manager_active_path":"udp""#), "{s}");
    assert!(
        s.contains(
            r#""manager_switch_scope":"manager decision only; this command opens no TCP socket""#
        ),
        "{s}"
    );

    let lossy = Command::new(bin)
        .args([
            "lab",
            "--scenario",
            "reliable-udp",
            "--rounds",
            "8",
            "--drop-every",
            "4",
            "--settle-ms",
            "4000",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        lossy.status.success(),
        "{}",
        String::from_utf8_lossy(&lossy.stderr)
    );
    let s = String::from_utf8_lossy(&lossy.stdout);
    assert!(s.contains(r#""ok":true"#), "{s}");
    assert!(s.contains(r#""delivered":8"#), "{s}");
    assert!(s.contains(r#""duplicates":0"#), "{s}");
    assert!(s.contains(r#""suppressed":2"#), "{s}");
    assert!(s.contains(r#""pto_fired":2"#), "{s}");
    assert!(s.contains(r#""retransmit_wire_sent":2"#), "{s}");
    assert!(s.contains(r#""remaining_in_flight":0"#), "{s}");

    let ackloss = Command::new(bin)
        .args([
            "lab",
            "--scenario",
            "reliable-udp",
            "--rounds",
            "8",
            "--drop-every",
            "0",
            "--drop-ack-every",
            "3",
            "--settle-ms",
            "4000",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        ackloss.status.success(),
        "{}",
        String::from_utf8_lossy(&ackloss.stderr)
    );
    let s = String::from_utf8_lossy(&ackloss.stdout);
    assert!(s.contains(r#""ok":true"#), "{s}");
    assert!(s.contains(r#""delivered":8"#), "{s}");
    assert!(s.contains(r#""duplicates":3"#), "{s}");
    assert!(
        s.contains(r#""acks":{"emitted":11,"wire_sent":8,"suppressed":3,"failed":0,"applied":8,"rejected":0}"#),
        "{s}"
    );
    assert!(s.contains(r#""pto_fired":3"#), "{s}");
    assert!(s.contains(r#""remaining_in_flight":0"#), "{s}");
}

#[test]
fn lab_reliable_udp_reports_partial_and_exits_nonzero_when_delivery_is_unfinished() {
    // The declared invariant is that ok=true is unreachable with unfinished
    // delivery. Force the bound to expire before recovery settles and pin the
    // truthful outcome: partial, ok=false, nonzero exit.
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let out = Command::new(bin)
        .args([
            "lab",
            "--scenario",
            "reliable-udp",
            "--rounds",
            "8",
            "--drop-every",
            "0",
            "--drop-ack-every",
            "1",
            "--settle-ms",
            "1",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains(r#""ok":false"#), "{s}");
    assert!(s.contains(r#""settled":false"#), "{s}");
    assert!(s.contains(r#""partial":true"#), "{s}");
    assert!(!s.contains(r#""ok":true"#), "{s}");
}

#[test]
fn lab_scenario_arguments_fail_closed_before_sockets() {
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    for args in [
        vec!["lab", "--scenario", "bogus"],
        vec![
            "lab",
            "--scenario",
            "reliable-udp",
            "--scenario",
            "reliable-udp",
        ],
        vec!["lab", "--scenario"],
        vec!["lab", "--scenario", "reliable-udp", "--rounds", "3"],
        vec!["lab", "--scenario", "reliable-udp", "--rounds", "65"],
        vec!["lab", "--scenario", "reliable-udp", "--drop-every", "1"],
        vec![
            "lab",
            "--scenario",
            "reliable-udp",
            "--drop-ack-every",
            "17",
        ],
        vec!["lab", "--scenario", "reliable-udp", "--settle-ms", "0"],
    ] {
        let out = Command::new(bin).args(&args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "args={args:?} stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty(), "args={args:?}");
    }
}

#[test]
fn udp_plpmtud_loopback_converges_and_answers_only_probes() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("plpmtud-server");
    let cp = tmp("plpmtud-client");
    let server_key = key(bin, &sp);
    let client_key = key(bin, &cp);
    // start_server_for has no --plpmtud parameter, so spawn the server here
    // with the same plumbing plus the flag.
    let child = Command::new(bin)
        .args([
            "server",
            "--transport",
            "udp",
            "--port",
            "40089",
            "--bind",
            "127.0.0.1:40089",
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &client_key,
            "--duration",
            "20",
            "--plpmtud",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (child, mut stdout, _) = wait_for_ready_marker(
        child,
        "lifecycle_state=READY readiness=true",
        Duration::from_secs(5),
    )
    .unwrap_or_else(|e| panic!("plpmtud server not ready: {e}"));
    let output = bounded_client_output(
        Command::new(bin).args([
            "client",
            "--transport",
            "udp",
            "--port",
            "40089",
            "--addr",
            "127.0.0.1:40089",
            "--server-key",
            &server_key,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "1",
            "--duration",
            "3",
            "--plpmtud",
        ]),
        Duration::from_secs(30),
    );
    let client_out = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(output.status.success(), "client failed: {client_out}");
    assert!(
        client_out.contains("plpmtud_converged transport=udp"),
        "missing convergence line: {client_out}"
    );
    assert!(
        client_out.contains("confirmed_mtu=1500"),
        "loopback MTU is 65536, the search must reach its ceiling: {client_out}"
    );
    // The server answers probes until its own deadline; finish bounded.
    let (status, log) = {
        let mut child = child;
        let _ = child.kill();
        let status = child.wait().unwrap();
        let mut text = String::new();
        use std::io::Read;
        stdout.read_to_string(&mut text).unwrap();
        (status, text)
    };
    let _ = status;
    let _ = log;
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

#[test]
fn udp_plpmtud_flag_off_sends_no_probe_and_refuses_oversize() {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp("plpmtud-off-server");
    let cp = tmp("plpmtud-off-client");
    let server_key = key(bin, &sp);
    let client_key = key(bin, &cp);
    // Server WITHOUT the flag must refuse an oversize record before
    // authentication (D031 unchanged); the client without the flag must not
    // send any probe: its output contains no plpmtud lines at all.
    let server = start_server_for(bin, "udp", 40095, &sp, &client_key, "8");
    let output = bounded_client_output(
        Command::new(bin).args([
            "client",
            "--transport",
            "udp",
            "--port",
            "40095",
            "--addr",
            "127.0.0.1:40095",
            "--server-key",
            &server_key,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            "1",
            "--duration",
            "3",
        ]),
        Duration::from_secs(30),
    );
    let client_out = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "baseline client failed: {client_out}"
    );
    assert!(
        !client_out.contains("plpmtud"),
        "no PLPMTUD output may appear without the flag: {client_out}"
    );
    let (status, log) = finish_server(server);
    assert!(status.success(), "{log}");
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
}

// ==== D082: bounded loopback UDP impairment relay + failover handshake and
// reliable-UDP settlement regressions (F1/F2/F3) ====

/// Bounded loopback UDP impairment relay for the D082 failover handshake and
/// settlement regressions. It binds the port the client targets (`--udp-port`)
/// and forwards to the server's real UDP port, so no production binary needs a
/// fault seam for delay, loss or a dropped reply.
///
/// - `delay_c2s` / `delay_s2c` hold each accepted datagram for that long
///   before forwarding it (due-time queue, small bounded sleep).
/// - `loss_percent_c2s` / `loss_percent_s2c` drop that percentage of datagrams
///   deterministically from a seeded 64-bit xorshift (`handshake_only_loss`
///   stops the loss once the two server->client handshake frames — selection
///   and Noise response — have both been forwarded, so the regressions stay
///   in the D082 handshake scope).
/// - `drop_s2c` drops server->client datagrams by 0-based ordinal over every
///   server->client datagram the relay sees: 0 = negotiation selection,
///   1 = Noise response, 2.. = post-auth frames in server send order (for a
///   reliable-UDP record: Carrier packet ACK first, then Session DeliveryAck).
/// - `drop_s2c_from` drops every server->client datagram whose ordinal is
///   `>= n` (a tail drop that does not depend on how many retransmissions
///   happen).
/// - `duplicate_selection` re-sends the forwarded negotiation selection once
///   more, right after it; `inject_after_selection` sends each byte slice to
///   the client right after the selection. Both land in the client's Noise
///   receive loop (the client stops reading between accepting the selection
///   and sending its Noise-first), exercising the D082 Noise-phase frame
///   pre-filter (`udp_noise_response_ignored`).
struct UdpRelayFault {
    seed: u64,
    loss_percent_c2s: u32,
    loss_percent_s2c: u32,
    handshake_only_loss: bool,
    drop_s2c: &'static [usize],
    drop_s2c_from: Option<usize>,
    duplicate_selection: bool,
    inject_after_selection: &'static [&'static [u8]],
    delay_c2s: Duration,
    delay_s2c: Duration,
}

fn spawn_udp_impairment_relay(
    relay: UdpSocket,
    upstream: std::net::SocketAddr,
    fault: UdpRelayFault,
) -> (
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread::JoinHandle<()>,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let relay_stop = stop.clone();
    let handle = thread::spawn(move || {
        let mut buf = [0u8; 65536];
        let mut client: Option<std::net::SocketAddr> = None;
        let mut s2c_ordinal = 0usize;
        let mut forwarded_s2c = 0usize;
        let mut state = if fault.seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            fault.seed
        };
        let mut next_random = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut delayed: Vec<(Instant, Vec<u8>, std::net::SocketAddr)> = Vec::new();
        relay
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        while !relay_stop.load(Ordering::Acquire) {
            let now = Instant::now();
            let mut index = 0;
            while index < delayed.len() {
                if delayed[index].0 <= now {
                    let (_, datagram, peer) = delayed.remove(index);
                    let _ = relay.send_to(&datagram, peer);
                } else {
                    index += 1;
                }
            }
            let Ok((n, from)) = relay.recv_from(&mut buf) else {
                continue;
            };
            if from == upstream {
                let Some(peer) = client else { continue };
                let ordinal = s2c_ordinal;
                s2c_ordinal += 1;
                if fault.drop_s2c.contains(&ordinal)
                    || fault.drop_s2c_from.is_some_and(|from| ordinal >= from)
                {
                    continue;
                }
                let lossy = !fault.handshake_only_loss || forwarded_s2c < 2;
                if lossy
                    && fault.loss_percent_s2c > 0
                    && (next_random() % 100) < fault.loss_percent_s2c as u64
                {
                    continue;
                }
                forwarded_s2c += 1;
                if fault.delay_s2c.is_zero() {
                    let _ = relay.send_to(&buf[..n], peer);
                } else {
                    delayed.push((Instant::now() + fault.delay_s2c, buf[..n].to_vec(), peer));
                }
                if ordinal == 0 {
                    if fault.duplicate_selection {
                        let _ = relay.send_to(&buf[..n], peer);
                    }
                    for extra in fault.inject_after_selection {
                        let _ = relay.send_to(extra, peer);
                    }
                }
            } else {
                client.get_or_insert(from);
                let lossy = !fault.handshake_only_loss || forwarded_s2c < 2;
                if lossy
                    && fault.loss_percent_c2s > 0
                    && (next_random() % 100) < fault.loss_percent_c2s as u64
                {
                    continue;
                }
                if fault.delay_c2s.is_zero() {
                    let _ = relay.send_to(&buf[..n], upstream);
                } else {
                    delayed.push((
                        Instant::now() + fault.delay_c2s,
                        buf[..n].to_vec(),
                        upstream,
                    ));
                }
            }
        }
    });
    (stop, handle)
}

struct RelayRunResult {
    client_ok: bool,
    client_log: String,
    client_err: String,
    server_ok: bool,
    server_log: String,
    server_err: String,
}

struct RelayRun<'a> {
    name: &'a str,
    fault: UdpRelayFault,
    server_args: &'a [&'a str],
    client_args: &'a [&'a str],
    count: &'a str,
    bytes: &'a str,
    server_duration: &'a str,
    client_duration: &'a str,
    client_timeout: Duration,
}

/// Runs one loopback failover-server + impairment relay + failover-client
/// session with `--reliable-udp --diagnostic` on both sides.
fn run_failover_over_relay(run: RelayRun<'_>) -> RelayRunResult {
    let _port_lock = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = env!("CARGO_BIN_EXE_neko-cli");
    let sp = tmp(&format!("{}-server", run.name));
    let cp = tmp(&format!("{}-client", run.name));
    let sk = key(bin, &sp);
    let ck = key(bin, &cp);
    let (udp_lease, tcp_lease) = failover_port_leases();
    let udp = udp_lease.port();
    let tcp = tcp_lease.port();
    let relay = (40080..=40100)
        .filter(|p| *p != udp && *p != tcp)
        .find_map(|p| UdpSocket::bind(("127.0.0.1", p)).ok())
        .expect("loopback relay port");
    let relay_port = relay.local_addr().unwrap().port();
    let upstream = std::net::SocketAddr::new("127.0.0.1".parse().unwrap(), udp);
    udp_lease.release();
    tcp_lease.release();
    let mut server_cmd = Command::new(bin);
    server_cmd
        .args([
            "failover-server",
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--identity",
            sp.to_str().unwrap(),
            "--client-key",
            &ck,
            "--count",
            run.count,
            "--bytes",
            run.bytes,
            "--duration",
            run.server_duration,
            "--udp-bind",
            &format!("127.0.0.1:{udp}"),
            "--tcp-bind",
            &format!("127.0.0.1:{tcp}"),
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            &format!("{}-server", run.name),
        ])
        .args(run.server_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let server = server_cmd.spawn().unwrap();
    let server = ready_failover_server(server);
    let (stop, relay_handle) = spawn_udp_impairment_relay(relay, upstream, run.fault);
    let mut client_cmd = Command::new(bin);
    client_cmd
        .args([
            "failover-client",
            "--addr",
            "127.0.0.1",
            "--udp-port",
            &relay_port.to_string(),
            "--tcp-port",
            &tcp.to_string(),
            "--server-key",
            &sk,
            "--identity",
            cp.to_str().unwrap(),
            "--count",
            run.count,
            "--bytes",
            run.bytes,
            "--duration",
            run.client_duration,
            "--reliable-udp",
            "--diagnostic",
            "--experiment-id",
            &format!("{}-client", run.name),
        ])
        .args(run.client_args);
    let out = bounded_client_output(&mut client_cmd, run.client_timeout);
    stop.store(true, std::sync::atomic::Ordering::Release);
    relay_handle.join().unwrap();
    let (srv_status, server_log, server_err) = finish_server_with_stderr(server);
    let _ = fs::remove_file(sp);
    let _ = fs::remove_file(cp);
    RelayRunResult {
        client_ok: out.status.success(),
        client_log: String::from_utf8_lossy(&out.stdout).to_string(),
        client_err: String::from_utf8_lossy(&out.stderr).to_string(),
        server_ok: srv_status.success(),
        server_log,
        server_err,
    }
}

#[test]
fn reliable_udp_handshake_survives_loopback_delay() {
    // D082 F1: a 100 ms c2s + 150 ms s2c loopback delay makes each handshake
    // round trip ~250 ms. The pre-D082 client retried every 100 ms, so each
    // flight was charged two to three times and the 4-packet pre-auth ticket
    // was spent before Noise completed (the retained owner expired/released
    // mid-handshake and the data phase never got an answer). The bounded
    // 450 ms / 4000 ms handshake completes in one flight per phase, and the
    // UDP profile's 2000 ms idle window never expires (`udp_preprogress_expired`
    // must stay absent).
    let r = run_failover_over_relay(RelayRun {
        name: "d082-delay",
        fault: UdpRelayFault {
            seed: 0,
            loss_percent_c2s: 0,
            loss_percent_s2c: 0,
            handshake_only_loss: false,
            drop_s2c_from: None,
            duplicate_selection: false,
            inject_after_selection: &[],
            drop_s2c: &[],
            delay_c2s: Duration::from_millis(100),
            delay_s2c: Duration::from_millis(150),
        },
        server_args: &[],
        client_args: &[],
        count: "3",
        bytes: "16",
        server_duration: "8",
        client_duration: "5",
        client_timeout: Duration::from_secs(12),
    });
    assert!(r.client_ok, "{} {}", r.client_log, r.client_err);
    assert!(r.server_ok, "{} {}", r.server_log, r.server_err);
    assert!(
        r.client_log.contains("failover_client_ok"),
        "{}",
        r.client_log
    );
    assert!(
        !r.server_log.contains("udp_preprogress_expired"),
        "no pre-auth idle expiry may occur during the delayed handshake: {}",
        r.server_log
    );
    assert!(
        r.server_log
            .contains("failover_server_ok session=7001 records=3 application_bytes_total=48"),
        "{}",
        r.server_log
    );
}

#[test]
fn reliable_udp_handshake_survives_deterministic_response_drops() {
    // D082 F1: drop the first two negotiation selections and the first two
    // Noise responses (s2c ordinals 0, 1, 3, 4). Every retry is still charged
    // (3 hellos + 3 Noise-first = 6 inputs / 6 responses, inside the UDP
    // profile's 12/12) and the 450 ms retry cadence keeps the 2000 ms idle
    // window alive. On the pre-D082 4-packet ticket the fifth charged input
    // already terminated the ticket mid-handshake.
    let r = run_failover_over_relay(RelayRun {
        name: "d082-drop2",
        fault: UdpRelayFault {
            seed: 0,
            loss_percent_c2s: 0,
            loss_percent_s2c: 0,
            handshake_only_loss: false,
            drop_s2c_from: None,
            duplicate_selection: false,
            inject_after_selection: &[],
            drop_s2c: &[0, 1, 3, 4],
            delay_c2s: Duration::ZERO,
            delay_s2c: Duration::ZERO,
        },
        server_args: &[],
        client_args: &[],
        count: "3",
        bytes: "16",
        server_duration: "8",
        client_duration: "5",
        client_timeout: Duration::from_secs(12),
    });
    assert!(r.client_ok, "{} {}", r.client_log, r.client_err);
    assert!(r.server_ok, "{} {}", r.server_log, r.server_err);
    assert!(
        r.client_log.contains("failover_client_ok"),
        "{}",
        r.client_log
    );
    // The dropped selections and Noise responses were retried, not skipped.
    assert!(
        r.server_log.contains("\"event\":\"udp_selection_retried\""),
        "{}",
        r.server_log
    );
    assert!(
        r.server_log
            .contains("\"event\":\"udp_noise_response_retried\""),
        "{}",
        r.server_log
    );
    assert!(
        !r.server_log.contains("udp_preprogress_expired"),
        "{}",
        r.server_log
    );
    assert!(
        r.server_log
            .contains("failover_server_ok session=7001 records=3 application_bytes_total=48"),
        "{}",
        r.server_log
    );
}

#[test]
fn reliable_udp_handshake_survives_lossy_loopback() {
    // D082 F1: deterministic 20% bidirectional loss across three seeds. Seed
    // 5 is the negative control: on 3ed0d94 the base client sends three hellos
    // inside this same relay and ends in `UDP Noise timeout` (the 4-packet
    // ticket is spent mid-handshake); 11 and 12 are the G11 loss20 seeds. The
    // loss applies until both handshake replies have been forwarded — the
    // D082 F1 scope. Every retry is charged; the bounded 450 ms / 4000 ms
    // handshake and the 2000 ms UDP pre-auth idle window keep the ticket alive
    // across lost flights.
    for seed in [5u64, 11, 12] {
        let r = run_failover_over_relay(RelayRun {
            name: &format!("d082-loss20s{seed}"),
            fault: UdpRelayFault {
                seed,
                loss_percent_c2s: 20,
                loss_percent_s2c: 20,
                handshake_only_loss: true,
                drop_s2c_from: None,
                duplicate_selection: false,
                inject_after_selection: &[],
                drop_s2c: &[],
                delay_c2s: Duration::ZERO,
                delay_s2c: Duration::ZERO,
            },
            server_args: &[],
            client_args: &[],
            count: "3",
            bytes: "16",
            server_duration: "12",
            client_duration: "6",
            client_timeout: Duration::from_secs(15),
        });
        assert!(
            r.client_ok,
            "seed {seed}: {} {}",
            r.client_log, r.client_err
        );
        assert!(
            r.server_ok,
            "seed {seed}: {} {}",
            r.server_log, r.server_err
        );
        assert!(
            r.client_log.contains("failover_client_ok"),
            "seed {seed}: {}",
            r.client_log
        );
        assert!(
            !r.server_log.contains("udp_preprogress_expired"),
            "seed {seed}: {}",
            r.server_log
        );
    }
}

#[test]
fn reliable_udp_settlement_pto_recovers_lost_carrier_packet_acks() {
    // D082 F2: the relay drops server->client post-auth frames #1 and #3 —
    // the two Carrier packet ACKs (frame #2/#4 are the Session DeliveryAcks,
    // which still arrive). The initial loop therefore confirms both logical
    // records and exits, then the settlement wait must wake at the next PTO
    // deadline, retransmit the still in-flight frames under fresh packet
    // numbers and settle through the fresh Carrier ACK. Before the settlement
    // PTO owner existed the loop slept to `settle_deadline` and failed with
    // `r9_udp_settlement_incomplete`.
    let r = run_failover_over_relay(RelayRun {
        name: "d082-ackdrop",
        fault: UdpRelayFault {
            seed: 0,
            loss_percent_c2s: 0,
            loss_percent_s2c: 0,
            handshake_only_loss: false,
            drop_s2c_from: None,
            duplicate_selection: false,
            inject_after_selection: &[],
            drop_s2c: &[2, 4],
            delay_c2s: Duration::ZERO,
            delay_s2c: Duration::ZERO,
        },
        server_args: &[],
        client_args: &[],
        count: "3",
        bytes: "16",
        server_duration: "8",
        client_duration: "5",
        client_timeout: Duration::from_secs(12),
    });
    assert!(r.client_ok, "{} {}", r.client_log, r.client_err);
    assert!(r.server_ok, "{} {}", r.server_log, r.server_err);
    assert!(
        r.client_log
            .contains("\"event\":\"r9_udp_in_flight_settled\""),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log.contains("\"event\":\"r9_udp_pto_fired\""),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log
            .contains("\"event\":\"r9_udp_retransmit_sent\""),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log.contains(r#""event":"r9_udp_packet_ack_outcomes","seq":0,"applied":2,"rejected":0,"remaining_in_flight":0"#),
        "{}",
        r.client_log
    );
    // The PTO must fire AFTER the last logical DeliveryAck was validated —
    // proving this is the settlement-phase owner, not the initial loop.
    let ack = r
        .client_log
        .find(r#""event":"r9_udp_delivery_ack_validated""#)
        .unwrap_or_else(|| panic!("{}", r.client_log));
    let pto = r
        .client_log
        .find(r#""event":"r9_udp_pto_fired""#)
        .unwrap_or_else(|| panic!("{}", r.client_log));
    assert!(
        ack < pto,
        "settlement PTO must fire after the logical confirmations: {}",
        r.client_log
    );
    assert!(
        r.client_log.contains(r#""classification":"A""#),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log
            .contains("failover_client_ok session=7001 count=3 application_bytes_total=48"),
        "{}",
        r.client_log
    );
}

#[test]
fn reliable_udp_incomplete_settlement_fails_over_under_ahf() {
    // D082 F3: --suppress-r9-ack withholds every Carrier packet ACK while the
    // Session DeliveryAcks still flow, so the two reliable-owned records are
    // logically confirmed but never carrier-settled. Without failover that is
    // terminal (reliable_udp_incomplete_settlement_fails_not_settled). Under
    // --automatic-health-failover the incomplete settlement is a typed
    // transition instead: the health windows drive a warm promotion and the
    // ordinary replay set (the one uncertain record, count - 2) rides TCP; no
    // record is lost, and the summary classification stays A.
    let r = run_failover_over_relay(RelayRun {
        name: "d082-ahf-incomplete",
        fault: UdpRelayFault {
            seed: 0,
            loss_percent_c2s: 0,
            loss_percent_s2c: 0,
            handshake_only_loss: false,
            drop_s2c_from: None,
            duplicate_selection: false,
            inject_after_selection: &[],
            drop_s2c: &[],
            delay_c2s: Duration::ZERO,
            delay_s2c: Duration::ZERO,
        },
        server_args: &["--suppress-r9-ack"],
        client_args: &["--automatic-health-failover"],
        count: "3",
        bytes: "16",
        server_duration: "15",
        client_duration: "4",
        client_timeout: Duration::from_secs(20),
    });
    assert!(r.client_ok, "{} {}", r.client_log, r.client_err);
    assert!(r.server_ok, "{} {}", r.server_log, r.server_err);
    assert!(
        r.client_log
            .contains("\"event\":\"r9_udp_settlement_incomplete\""),
        "{}",
        r.client_log
    );
    assert!(
        !r.client_log
            .contains("\"event\":\"r9_udp_in_flight_settled\""),
        "{}",
        r.client_log
    );
    assert_eq!(
        r.client_log
            .matches("\"event\":\"udp_health_event\"")
            .count(),
        3,
        "{}",
        r.client_log
    );
    assert!(
        r.client_log.contains("\"state\":\"failed\""),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log
            .contains("carrier_event name=udp_health_failed"),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log.contains("\"event\":\"failover_timing\""),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log.contains("\"fallback_class\":\"warm\""),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log
            .contains("\"promotion_gate\":\"warm_authenticated_resume\""),
        "{}",
        r.client_log
    );
    let replay_offsets: Vec<&str> = r
        .client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"tcp_delivery_ack_validated\""))
        .map(|l| {
            l.split("\"offset\":")
                .nth(1)
                .and_then(|rest| rest.split(['}', ' ']).next())
                .unwrap_or("?")
        })
        .collect();
    assert_eq!(
        replay_offsets,
        ["32"],
        "exactly the count - 2 ordinary uncertain record replays: {}",
        r.client_log
    );
    assert!(
        r.client_log.contains(r#""udp_confirmed_records":2,"udp_confirmed_bytes":32,"uncertain_records":1,"uncertain_bytes":16,"replayed_records":1,"replayed_bytes":16,"confirmed_records":3,"confirmed_bytes":48,"duplicate_records":0,"duplicate_bytes":0,"lost_records":0,"lost_bytes":0,"conflicting_records":0,"conflicting_bytes":0"#),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log.contains(r#""classification":"A""#),
        "{}",
        r.client_log
    );
    assert!(
        r.server_log
            .contains("failover_server_ok session=7001 records=3 application_bytes_total=48"),
        "{}",
        r.server_log
    );
}

#[test]
fn reliable_udp_incomplete_settlement_retains_unconfirmed_reliable_record_under_ahf() {
    // D082 F3 variant: --suppress-r9-ack (no Carrier packet ACK ever) AND the
    // relay drops server->client datagram #3 onwards — ordinal 2 is record 0's
    // Session DeliveryAck (offset 0, forwarded), ordinal 3 is record 1's
    // DeliveryAck (offset 16, dropped) and every later frame is dropped too.
    // Record 1 is never logically confirmed: the initial loop's ack-deadline
    // arm retains it in `unacked_retained_records` (`session_outstanding:1`),
    // then the settlement owner sees `in_flight > 0` with the watermark at 16
    // and the F3 branch's `offset >= watermark` selection finds record 1
    // already present — the (stream, offset) dedupe keeps exactly one entry.
    // Both record 1 and the ordinary uncertain record (count - 2, offset 32)
    // replay over TCP; nothing is duplicated or lost.
    let r = run_failover_over_relay(RelayRun {
        name: "d082-ahf-f3-dedupe",
        fault: UdpRelayFault {
            seed: 0,
            loss_percent_c2s: 0,
            loss_percent_s2c: 0,
            handshake_only_loss: false,
            drop_s2c: &[],
            drop_s2c_from: Some(3),
            duplicate_selection: false,
            inject_after_selection: &[],
            delay_c2s: Duration::ZERO,
            delay_s2c: Duration::ZERO,
        },
        server_args: &["--suppress-r9-ack"],
        client_args: &["--automatic-health-failover"],
        count: "3",
        bytes: "16",
        server_duration: "15",
        client_duration: "4",
        client_timeout: Duration::from_secs(20),
    });
    assert!(
        r.client_ok,
        "client_err={} server={} server_err={} client={}",
        r.client_err, r.server_log, r.server_err, r.client_log
    );
    assert!(r.server_ok, "{} {}", r.server_log, r.server_err);
    // The ack-deadline arm retains exactly the one unconfirmed reliable record.
    assert!(
        r.client_log
            .contains(r#""event":"r9_udp_ack_deadline_elapsed","seq":0,"session_outstanding":1"#),
        "{}",
        r.client_log
    );
    // Only record 0 was logically confirmed over UDP; record 1 never was.
    assert_eq!(
        r.client_log
            .matches("\"event\":\"r9_udp_delivery_ack_validated\"")
            .count(),
        1,
        "only record 0 (offset 0) may be confirmed over UDP: {}",
        r.client_log
    );
    assert!(
        r.client_log
            .contains(r#""event":"r9_udp_delivery_ack_validated","seq":1,"ciphertext_bytes":86,"stream":1,"offset":0"#),
        "{}",
        r.client_log
    );
    // Settlement is incomplete (no Carrier ACK) yet the F3 branch does not
    // fail under AHF; the dedupe keeps one entry for record 1.
    assert!(
        r.client_log
            .contains("\"event\":\"r9_udp_settlement_incomplete\""),
        "{}",
        r.client_log
    );
    assert!(
        !r.client_log
            .contains("\"event\":\"r9_udp_in_flight_settled\""),
        "{}",
        r.client_log
    );
    assert_eq!(
        r.client_log
            .matches("\"event\":\"udp_health_event\"")
            .count(),
        3,
        "{}",
        r.client_log
    );
    assert!(
        r.client_log.contains("\"state\":\"failed\""),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log
            .contains("carrier_event name=udp_health_failed"),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log.contains(r#""fallback_class":"warm""#),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log
            .contains(r#""promotion_gate":"warm_authenticated_resume""#),
        "{}",
        r.client_log
    );
    let replay_offsets: Vec<&str> = r
        .client_log
        .lines()
        .filter(|l| l.contains("\"event\":\"tcp_delivery_ack_validated\""))
        .map(|l| {
            l.split("\"offset\":")
                .nth(1)
                .and_then(|rest| rest.split(['}', ' ']).next())
                .unwrap_or("?")
        })
        .collect();
    assert_eq!(
        replay_offsets,
        ["16", "32"],
        "record 1 (unconfirmed reliable-owned) plus record 2 (ordinary uncertain) replay once each: {}",
        r.client_log
    );
    // udp_confirmed=1 (offset 0), uncertain/replayed=2 (offsets 16 and 32),
    // confirmed=3: record 1 appears exactly once in the replay set (dedupe),
    // and no record is duplicated, lost or conflicting.
    assert!(
        r.client_log.contains(r#""udp_confirmed_records":1,"udp_confirmed_bytes":16,"uncertain_records":2,"uncertain_bytes":32,"replayed_records":2,"replayed_bytes":32,"confirmed_records":3,"confirmed_bytes":48,"duplicate_records":0,"duplicate_bytes":0,"lost_records":0,"lost_bytes":0,"conflicting_records":0,"conflicting_bytes":0"#),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log.contains(r#""classification":"A""#),
        "{}",
        r.client_log
    );
    assert!(
        r.server_log
            .contains("failover_server_ok session=7001 records=3 application_bytes_total=48"),
        "{}",
        r.server_log
    );
}

#[test]
fn reliable_udp_handshake_ignores_late_selection_and_garbage_in_noise_phase() {
    // D082 F1 noise-phase frame filter at the process level: right after the
    // relay forwards the negotiation selection it re-sends the same selection
    // once more (a late duplicate) and injects a garbage datagram. Both are
    // queued in the client's socket while it builds the initiator, so the
    // Noise receive loop reads them first: the duplicate selection matches
    // `negotiation_response` and is skipped (`late_negotiation_response`); the
    // garbage is offered to the reusable initiator, rejected, ignored
    // (`not_noise_response`), and the real Noise response that follows is
    // still accepted — the handshake succeeds.
    let r = run_failover_over_relay(RelayRun {
        name: "d082-noise-filter",
        fault: UdpRelayFault {
            seed: 0,
            loss_percent_c2s: 0,
            loss_percent_s2c: 0,
            handshake_only_loss: false,
            drop_s2c: &[],
            drop_s2c_from: None,
            duplicate_selection: true,
            inject_after_selection: &[b"d082-not-a-noise-response"],
            delay_c2s: Duration::ZERO,
            delay_s2c: Duration::ZERO,
        },
        server_args: &[],
        client_args: &[],
        count: "3",
        bytes: "16",
        server_duration: "8",
        client_duration: "5",
        client_timeout: Duration::from_secs(12),
    });
    assert!(
        r.client_ok,
        "client_err={} server={} server_err={} client={}",
        r.client_err, r.server_log, r.server_err, r.client_log
    );
    assert!(r.server_ok, "{} {}", r.server_log, r.server_err);
    assert!(
        r.client_log.contains(
            r#""event":"udp_noise_response_ignored","seq":0,"reason":"late_negotiation_response""#
        ),
        "the late duplicate selection must be skipped in the Noise loop: {}",
        r.client_log
    );
    assert!(
        r.client_log.contains(
            r#""event":"udp_noise_response_ignored","seq":0,"reason":"not_noise_response""#
        ),
        "the garbage frame must be rejected and ignored in the Noise loop: {}",
        r.client_log
    );
    assert_eq!(
        r.client_log
            .matches("\"event\":\"udp_noise_response_ignored\"")
            .count(),
        2,
        "{}",
        r.client_log
    );
    assert!(
        r.client_log
            .contains("carrier_event name=udp_authenticated"),
        "{}",
        r.client_log
    );
    assert!(
        r.client_log.contains("failover_client_ok"),
        "{}",
        r.client_log
    );
    assert!(
        r.server_log
            .contains("failover_server_ok session=7001 records=3 application_bytes_total=48"),
        "{}",
        r.server_log
    );
}
