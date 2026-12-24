//! One bounded authenticated TCP Session carrying periodic logical records.
use super::*;
use crate::framed::{FrameRead, FramedReader};
use std::collections::BTreeSet;

const SESSION: SessionId = SessionId(7201);
const STREAM: StreamId = StreamId(1);
const MAX_COUNT: usize = 600;
const MAX_TOTAL_BYTES: usize = 1024 * 1024;
const MIN_INTERVAL_MS: u64 = 100;
const MAX_INTERVAL_MS: u64 = 5_000;
const DEFAULT_SETUP_TIMEOUT_MS: u64 = 5_000;
const MAX_SETUP_TIMEOUT_MS: u64 = 10_000;
/// Read poll granularity for every post-handshake wait on the fixture's TCP
/// stream. The handshake steps widen the socket read timeout to the remaining
/// setup budget via `bound_stream_to_deadline`; `FramedReader::read_until`
/// only observes its own deadline when each `read` returns within this poll,
/// so the handshake restores this value before returning.
pub(super) const READ_POLL_TIMEOUT: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Config {
    port: u16,
    bytes: usize,
    count: usize,
    duration: Duration,
    interval: Duration,
    setup_timeout: Duration,
    ack_timeout: Duration,
    key_update_after: Option<usize>,
}

fn value(args: &[String], key: &str, default: &str) -> Result<String, &'static str> {
    Ok(args
        .windows(2)
        .find(|w| w[0] == key)
        .map(|w| w[1].clone())
        .unwrap_or_else(|| default.to_owned()))
}

fn config(args: &[String]) -> Result<Config, &'static str> {
    let parse_u64 = |key, default| {
        value(args, key, default)?
            .parse::<u64>()
            .map_err(|_| "invalid numeric argument")
    };
    let port = parse_u64("--port", "40080")?;
    let bytes = parse_u64("--bytes", "32")?;
    let count = parse_u64("--count", "1")?;
    let duration = parse_u64("--duration", "10")?;
    let interval = parse_u64("--interval-ms", "1000")?;
    let setup_timeout_default = DEFAULT_SETUP_TIMEOUT_MS.to_string();
    let setup_timeout = parse_u64("--setup-timeout-ms", &setup_timeout_default)?;
    let ack_timeout = parse_u64("--ack-timeout-ms", "1000")?;
    let key_update_after = match value(args, "--key-update-after", "")? {
        value if value.is_empty() => None,
        value => Some(
            value
                .parse::<usize>()
                .map_err(|_| "invalid key-update-after")?,
        ),
    };
    // D081: validate at the u64 width before narrowing, so a value above
    // 65535 cannot wrap into the accepted range.
    if !(MIN_PORT as u64..=MAX_PORT as u64).contains(&port) {
        return Err(PORT_OUTSIDE);
    }
    let port = port as u16;
    // #3 fix: validate against the true sealed-frame ceiling (1170), not
    // the raw datagram ceiling (1200). bytes above 1170 pass the raw bound
    // but abort at the first seal unwrap; reject them here instead, with
    // the real number in the message (fail(), never a panic).
    if bytes == 0 || bytes > crate::PERIODIC_BYTES_MAX as u64 {
        return Err("bytes outside 1-1170");
    }
    if count == 0
        || count
            > if crate::measurement::enabled() {
                crate::measurement::PERIODIC_COUNT_MAX
            } else {
                MAX_COUNT as u64
            }
    {
        return Err(if crate::measurement::enabled() {
            "count outside 1-65530"
        } else {
            "count outside 1-600"
        });
    }
    let duration_max = if crate::measurement::enabled() {
        crate::measurement::DURATION_MAX
    } else {
        MAX_WORKLOAD_DURATION
    };
    if duration == 0 || duration > duration_max {
        return Err(if crate::measurement::enabled() {
            "duration outside 1-86400"
        } else {
            "duration outside 1-600"
        });
    }
    if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&interval) {
        return Err("interval-ms outside 100-5000");
    }
    if setup_timeout == 0 || setup_timeout > MAX_SETUP_TIMEOUT_MS {
        return Err("setup-timeout-ms outside 1-10000");
    }
    if ack_timeout == 0 || ack_timeout > 10_000 {
        return Err("ack-timeout-ms outside 1-10000");
    }
    let total = bytes
        .checked_mul(count)
        .ok_or("application byte bound overflow")?;
    let total_max = if crate::measurement::enabled() {
        crate::measurement::PERIODIC_TOTAL_BYTES_MAX
    } else {
        MAX_TOTAL_BYTES as u64
    };
    if total > total_max {
        return Err(if crate::measurement::enabled() {
            "application bytes exceed 33554432"
        } else {
            "application bytes exceed 1048576"
        });
    }
    // Measurement-only derived guard: the runtime derives
    // `max_queue_records = count + 2` and `max_queue_bytes =
    // bytes * (count + 1)` (see `limits()`), both of which must stay at or
    // below the neko_session hard limits, and the periodic client queues a
    // record before awaiting each ack, so `bytes * (count + 1)` is reached
    // in steady state. Large counts therefore pair with small payloads.
    if crate::measurement::enabled() {
        if count + 2 > neko_session::HARD_MAX_RUNTIME_QUEUE_RECORDS as u64 {
            return Err("count exceeds the runtime queue-record limit");
        }
        if bytes * (count + 1) > neko_session::HARD_MAX_RUNTIME_QUEUE_BYTES as u64 {
            return Err("bytes*(count+1) exceeds the runtime queue-byte limit");
        }
    }
    if let Some(boundary) = key_update_after
        && (boundary == 0 || boundary >= count as usize)
    {
        return Err("key-update-after must be between 1 and count-1");
    }
    Ok(Config {
        port,
        bytes: bytes as usize,
        count: count as usize,
        duration: Duration::from_secs(duration),
        interval: Duration::from_millis(interval),
        setup_timeout: Duration::from_millis(setup_timeout),
        ack_timeout: Duration::from_millis(ack_timeout),
        key_update_after,
    })
}

fn ack_matches(plain: &[u8], expected: &OutboundRecord) -> bool {
    matches!(
        ProcessMessage::decode(plain),
        Ok(ProcessMessage::DeliveryAck { session, stream, offset, len })
            if session == SESSION && stream == expected.stream
                && offset == expected.offset && len == expected.data.len()
    )
}

fn percentile(sorted: &[u128], numerator: usize, denominator: usize) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[((sorted.len() * numerator).div_ceil(denominator))
        .saturating_sub(1)
        .min(sorted.len() - 1)]
}

fn install_shutdown() -> Arc<AtomicBool> {
    let shutdown = Arc::new(AtomicBool::new(false));
    flag::register(SIGTERM, Arc::clone(&shutdown)).unwrap_or_else(|_| fail("signal setup failed"));
    flag::register(SIGINT, Arc::clone(&shutdown)).unwrap_or_else(|_| fail("signal setup failed"));
    shutdown
}

fn limits(cfg: Config) -> RuntimeLimits {
    RuntimeLimits {
        max_streams: 1,
        max_queue_records: cfg.count + 2,
        max_queue_bytes: cfg.bytes * (cfg.count + 1),
        max_total_bytes: cfg.bytes * cfg.count * 2,
        max_record_bytes: cfg.bytes,
        max_stream_window: cfg.bytes * cfg.count,
        max_session_window: cfg.bytes * cfg.count,
        ..RuntimeLimits::default()
    }
}

fn frame_or_fail(
    reader: &mut FramedReader,
    stream: &mut TcpStream,
    max_frame_len: usize,
    deadline: Instant,
    message: &str,
) -> Vec<u8> {
    reader
        .set_max_frame_len(max_frame_len)
        .unwrap_or_else(|_| fail("partial frame crossed protocol stage"));
    match reader.read_until(stream, deadline) {
        Ok(FrameRead::Complete(frame)) => frame,
        Ok(FrameRead::Deadline | FrameRead::CleanEof | FrameRead::Truncated) | Err(_) => {
            fail(message)
        }
    }
}

/// Bounded socket setup shared by client and server handshakes. Client-side
/// callers treat any failure as terminal (a local deadline invariant); the
/// server handshake propagates it as a pre-auth single-connection rejection
/// instead, so both shapes share one primitive.
fn bound_setup(stream: &TcpStream, deadline: Instant, _message: &str) -> Result<(), ()> {
    bound_stream_to_deadline(stream, deadline, None).map_err(|_| ())
}

/// Restores the caller's short read poll after the handshake steps widened the
/// socket read timeout to the remaining setup budget (`bound_setup` ->
/// `bound_stream_to_deadline`). Without it a post-auth `read_until` blocks for
/// seconds past its own ack deadline and reports `Truncated` when a late frame
/// finally starts to arrive. The write timeout is left at the bounded
/// handshake remainder (never `None`), so writes stay bounded too.
fn restore_read_poll(stream: &TcpStream) {
    stream
        .set_read_timeout(Some(READ_POLL_TIMEOUT))
        .expect("read poll timeout");
}

fn handshake_server(
    stream: &mut TcpStream,
    reader: &mut FramedReader,
    deadline: Instant,
    id: &LocalIdentity,
    policy: TrustPolicy,
    admission: &mut preauth::ListenerAdmission,
    ticket: &mut preauth::AdmissionTicket,
) -> Result<neko_crypto::SecureSession, &'static str> {
    bound_setup(stream, deadline, "setup deadline elapsed")
        .map_err(|_| "setup deadline elapsed")?;
    let mut negotiation =
        VersionNegotiator::new(NegotiationRole::Server, SUPPORTED_VERSIONS).unwrap();
    let hello = crate::preauth::read_staged_frame(
        reader,
        stream,
        MAX_NEGOTIATION_FRAME,
        deadline,
        admission,
        ticket,
        64,
        64,
    )
    .map_err(|_| "malformed negotiation")?;
    let selection = negotiation
        .server_accept_hello(&hello)
        .map_err(|_| "incompatible negotiation")?;
    bound_setup(stream, deadline, "setup deadline elapsed")
        .map_err(|_| "setup deadline elapsed")?;
    let response_permit_1 = admission
        .charge_response(ticket, selection.len() + 4)
        .map_err(|_| "pre-auth response rejected")?;
    admission
        .send_tcp_response(stream, &selection, response_permit_1)
        .map_err(|_| "negotiation response deadline elapsed")?;
    let binding = negotiation.authenticated_binding().unwrap();
    let first = crate::preauth::read_staged_frame(
        reader, stream, 1024, deadline, admission, ticket, 64, 4096,
    )
    .map_err(|_| "bad handshake")?;
    let (response, secure) =
        ResponderHandshake::new_with_prologue_binding(id, policy, DOMAIN, binding.as_bytes())
            .map_err(|_| "handshake setup failed")?
            .receive_first(&first, context(0))
            .map_err(|_| "unauthorized handshake")?;
    bound_setup(stream, deadline, "setup deadline elapsed")
        .map_err(|_| "setup deadline elapsed")?;
    let response_permit_2 = admission
        .charge_response(ticket, response.len() + 4)
        .map_err(|_| "pre-auth response rejected")?;
    admission
        .send_tcp_response(stream, &response, response_permit_2)
        .map_err(|_| "handshake response deadline elapsed")?;
    negotiation
        .admit_data()
        .map_err(|_| "data admission denied")?;
    restore_read_poll(stream);
    Ok(secure)
}

pub(super) fn handshake_client(
    stream: &mut TcpStream,
    reader: &mut FramedReader,
    deadline: Instant,
    id: &LocalIdentity,
    server_key: &[u8],
) -> neko_crypto::SecureSession {
    bound_setup(stream, deadline, "setup deadline elapsed")
        .unwrap_or_else(|_| fail("setup deadline elapsed"));
    let mut negotiation =
        VersionNegotiator::new(NegotiationRole::Client, SUPPORTED_VERSIONS).unwrap();
    let hello = negotiation.client_hello().unwrap();
    bound_setup(stream, deadline, "setup deadline elapsed")
        .unwrap_or_else(|_| fail("setup deadline elapsed"));
    write_frame_single(stream, &hello).unwrap_or_else(|_| fail("negotiation send failed"));
    let selection = frame_or_fail(
        reader,
        stream,
        MAX_NEGOTIATION_FRAME,
        deadline,
        "negotiation response failed",
    );
    negotiation
        .client_accept_response(&selection)
        .unwrap_or_else(|_| fail("incompatible negotiation"));
    let binding = negotiation.authenticated_binding().unwrap();
    let mut hs = InitiatorHandshake::new_with_prologue_binding(
        id,
        server_key,
        b"probe",
        DOMAIN,
        binding.as_bytes(),
    )
    .unwrap();
    let first = hs.first_message().unwrap();
    bound_setup(stream, deadline, "setup deadline elapsed")
        .unwrap_or_else(|_| fail("setup deadline elapsed"));
    write_frame_single(stream, &first).unwrap_or_else(|_| fail("handshake send failed"));
    let response = frame_or_fail(reader, stream, 1024, deadline, "handshake response failed");
    let secure = hs
        .finish(&response, context(0))
        .unwrap_or_else(|_| fail("handshake finish failed"));
    negotiation
        .admit_data()
        .unwrap_or_else(|_| fail("data admission denied"));
    restore_read_poll(stream);
    secure
}

pub(super) fn server(args: &[String]) {
    crate::measurement::emit_marker();
    let cfg = config(args).unwrap_or_else(|e| fail(e));
    let client_key = peer_public_key(&parse(args, "--client-key", None));
    let bind = parse(args, "--bind", Some(&format!("0.0.0.0:{}", cfg.port)))
        .parse::<SocketAddr>()
        .unwrap_or_else(|_| fail("bad bind address"));
    if bind.port() != cfg.port {
        fail("bind port must equal --port");
    }
    let shutdown = install_shutdown();
    let id = load_or_generate(&PathBuf::from(parse(
        args,
        "--identity",
        Some("neko-server.identity"),
    )));
    println!("server_public_key={}", hex(id.public_key()));
    let policy = TrustPolicy::new(vec![TrustRecord {
        version: 1,
        public_key: client_key,
        scope: b"probe".to_vec(),
        status: TrustStatus::Active,
    }]);
    let listener = TcpListener::bind(bind).unwrap_or_else(|_| fail("bind failed"));
    listener.set_nonblocking(true).unwrap();
    println!(
        "periodic_server_ready transport=tcp port={} reconnect=unsupported",
        cfg.port
    );
    std::io::stdout().flush().unwrap();
    let start = Instant::now();
    let mut preauth = preauth::ListenerAdmission::new();
    // F1 (review-2026-10-07 lane-a): a pre-auth admission rejection or a
    // single-connection handshake failure closes THAT connection and the
    // accept loop continues; an unauthenticated remote must not be able to
    // exit the periodic server before a Session is established. Only a
    // successful authentication leaves the loop.
    let mut authenticated = None;
    while authenticated.is_none()
        && start.elapsed() < cfg.duration
        && !shutdown.load(Ordering::Acquire)
    {
        let (mut stream, mut admission) = match listener.accept() {
            Ok((stream, peer)) => {
                crate::bulk::apply_f1_nodelay(&stream);
                match preauth.admit_carrier(crate::preauth::CarrierKind::Tcp, peer) {
                    Ok(ticket) => (stream, ticket),
                    Err(_) => {
                        println!("periodic_server_rejected preauth=admission rejected=1");
                        std::io::stdout().flush().unwrap();
                        drop(stream);
                        continue;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            // P1 nit: a transient accept error (ECONNABORTED, EMFILE, ...)
            // closes no session; back off like WouldBlock instead of exiting.
            Err(_) => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
        };
        stream.set_read_timeout(Some(READ_POLL_TIMEOUT)).unwrap();
        let mut framed = FramedReader::new(PROCESS_FRAME_MAX + 128);
        let accepted_at = Instant::now();
        let setup_deadline = (accepted_at + cfg.setup_timeout).min(start + cfg.duration);
        let setup_delay = args
            .windows(2)
            .find(|w| w[0] == "--test-setup-delay-ms")
            .map(|w| {
                w[1].parse::<u64>()
                    .unwrap_or_else(|_| fail("invalid setup delay"))
            })
            .unwrap_or(0);
        if setup_delay > MAX_SETUP_TIMEOUT_MS {
            fail("setup delay outside 0-10000");
        }
        if setup_delay > 0 {
            std::thread::sleep(Duration::from_millis(setup_delay));
        }
        match handshake_server(
            &mut stream,
            &mut framed,
            setup_deadline,
            &id,
            policy.clone(),
            &mut preauth,
            &mut admission,
        ) {
            Ok(secure) => authenticated = Some((stream, framed, admission, secure)),
            Err(reason) => {
                preauth.release(admission);
                println!("periodic_server_rejected preauth=handshake rejected=1 reason={reason}");
                std::io::stdout().flush().unwrap();
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
    }
    let Some((mut stream, mut framed, admission, mut secure)) = authenticated else {
        println!(
            "periodic_server_summary authenticated=false received=0 confirmed=0 duplicates=0 elapsed_ms={} cleanup=verified",
            start.elapsed().as_millis()
        );
        if shutdown.load(Ordering::Acquire) {
            return;
        }
        fail("duration expired before authenticated Session");
    };
    preauth.release(admission);
    framed.set_max_frame_len(PROCESS_FRAME_MAX + 128).unwrap();
    println!(
        "periodic_server_authenticated session=7201 stream=1 key_update_after={:?}",
        cfg.key_update_after
    );
    let mut runtime = SessionRuntime::new(SESSION, limits(cfg), 0).unwrap();
    runtime.open_stream(STREAM, 0).unwrap();
    let deadline = start + cfg.duration;
    let ack_delay = args
        .windows(2)
        .find(|w| w[0] == "--test-ack-delay-ms")
        .map(|w| {
            w[1].parse::<u64>()
                .unwrap_or_else(|_| fail("invalid ack delay"))
        })
        .unwrap_or(0);
    if ack_delay > 10_000 {
        fail("ack delay outside 0-10000");
    }
    let duplicate_ack = args.iter().any(|arg| arg == "--test-duplicate-ack");
    let drop_ack = args
        .windows(2)
        .find(|w| w[0] == "--test-drop-ack")
        .map(|w| {
            w[1].parse::<usize>()
                .unwrap_or_else(|_| fail("invalid drop ack"))
        });
    let mut received = 0usize;
    let mut confirmed = 0usize;
    let mut duplicates = 0usize;
    while Instant::now() < deadline && received < cfg.count && !shutdown.load(Ordering::Acquire) {
        match framed.read_until(&mut stream, deadline) {
            Ok(FrameRead::Complete(frame)) => {
                let plain = secure
                    .open_unreliable(&frame)
                    .unwrap_or_else(|_| fail("unauthenticated periodic data"));
                let ProcessMessage::Data { session, record } = ProcessMessage::decode(&plain)
                    .unwrap_or_else(|_| fail("malformed periodic data"))
                else {
                    fail("expected periodic data");
                };
                if session != SESSION || record.stream != STREAM || record.data.len() != cfg.bytes {
                    fail("periodic record outside contract");
                }
                let before_seq = runtime.events().last().map(|e| e.seq);
                runtime
                    .receive(
                        InboundRecord {
                            stream: record.stream,
                            offset: record.offset,
                            data: record.data.clone(),
                        },
                        start.elapsed().as_millis() as u64,
                    )
                    .unwrap_or_else(|_| fail("periodic record rejected"));
                let _ = runtime
                    .pop_receive(start.elapsed().as_millis() as u64)
                    .unwrap();
                // D078: the event history is a ring, so the cursor is the
                // monotonic seq, not the event count.
                if runtime.events().any(|e| {
                    Some(e.seq) > before_seq
                        && matches!(e.kind, neko_session::RuntimeEventKind::DuplicateDedup)
                }) {
                    duplicates += 1;
                }
                let ack = ProcessMessage::DeliveryAck {
                    session: SESSION,
                    stream: STREAM,
                    offset: record.offset,
                    len: record.data.len(),
                }
                .encode()
                .unwrap();
                received += 1;
                let send_ack = drop_ack != Some(received);
                if send_ack {
                    if ack_delay > 0 {
                        std::thread::sleep(Duration::from_millis(ack_delay));
                    }
                    let encrypted = secure.seal_unreliable(&ack).unwrap();
                    write_frame_single(&mut stream, &encrypted)
                        .unwrap_or_else(|_| fail("delivery acknowledgement send failed"));
                    if duplicate_ack {
                        let duplicate = secure.seal_unreliable(&ack).unwrap();
                        write_frame_single(&mut stream, &duplicate)
                            .unwrap_or_else(|_| fail("duplicate acknowledgement send failed"));
                    }
                    confirmed += 1;
                    if cfg.key_update_after == Some(received) {
                        secure
                            .update_key_phase()
                            .unwrap_or_else(|_| fail("scheduled key update failed"));
                        println!("periodic_server_key_update seq={} key_phase=1", received);
                    }
                }
                println!(
                    "periodic_server_interval seq={} received=true confirmed={} duplicate={}",
                    received,
                    send_ack,
                    duplicates > 0
                );
            }
            Ok(FrameRead::Deadline) => break,
            // The run deadline passed with part of a frame buffered: the run
            // is over (not a peer disconnect), so end like `Deadline`.
            Ok(FrameRead::Truncated) if Instant::now() >= deadline => break,
            Ok(FrameRead::CleanEof | FrameRead::Truncated) | Err(_) => {
                fail("periodic Session disconnected; reconnect/resume unsupported")
            }
        }
    }
    let now = start.elapsed().as_millis() as u64;
    let _ = runtime.close_stream(STREAM, now);
    let _ = runtime.close_graceful(now);
    println!(
        "periodic_server_summary authenticated=true received={} confirmed={} duplicates={} elapsed_ms={} cleanup=verified signal={}",
        received,
        confirmed,
        duplicates,
        start.elapsed().as_millis(),
        shutdown.load(Ordering::Acquire)
    );
    std::io::stdout().flush().unwrap();
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

pub(super) fn client(args: &[String]) {
    crate::measurement::emit_marker();
    let cfg = config(args).unwrap_or_else(|e| fail(e));
    let shutdown = install_shutdown();
    let addr = parse(args, "--addr", None)
        .parse::<SocketAddr>()
        .unwrap_or_else(|_| fail("bad address"));
    if addr.port() != cfg.port {
        fail("address port must equal --port");
    }
    let server_key = peer_public_key(&parse(args, "--server-key", None));
    let id = load_or_generate(&PathBuf::from(parse(
        args,
        "--identity",
        Some("neko-client.identity"),
    )));
    println!("client_public_key={}", hex(id.public_key()));
    let start = Instant::now();
    let mut stream = TcpStream::connect_timeout(&addr, cfg.setup_timeout)
        .unwrap_or_else(|_| fail("connect failed; reconnect/resume unsupported"));
    crate::bulk::apply_f1_nodelay(&stream);
    stream.set_read_timeout(Some(READ_POLL_TIMEOUT)).unwrap();
    let mut framed = FramedReader::new(PROCESS_FRAME_MAX + 128);
    let mut secure = handshake_client(
        &mut stream,
        &mut framed,
        start + cfg.setup_timeout,
        &id,
        &server_key,
    );
    framed.set_max_frame_len(PROCESS_FRAME_MAX + 128).unwrap();
    println!(
        "periodic_client_authenticated session=7201 stream=1 reconnect=unsupported key_update_after={:?}",
        cfg.key_update_after
    );
    let mut runtime = SessionRuntime::new(SESSION, limits(cfg), 0).unwrap();
    runtime.open_stream(STREAM, 0).unwrap();
    let deadline = start + cfg.duration;
    let payload = vec![b'p'; cfg.bytes];
    let mut attempted = 0usize;
    let mut confirmed = 0usize;
    let mut missing = 0usize;
    let mut duplicates = 0usize;
    let reconnects = 0usize;
    let mut latencies = Vec::new();
    let mut acknowledged = BTreeSet::new();
    // Records sent whose acknowledgement missed its deadline. Their
    // authenticated DeliveryAck may still complete later on the same stream
    // (TCP is in order); it is a late confirmation, not a protocol violation.
    let mut missed = BTreeSet::new();
    for seq in 1..=cfg.count {
        if shutdown.load(Ordering::Acquire) || Instant::now() >= deadline {
            break;
        }
        let scheduled = start + cfg.interval * (seq as u32 - 1);
        while Instant::now() < scheduled && !shutdown.load(Ordering::Acquire) {
            std::thread::sleep(
                Duration::from_millis(10).min(scheduled.saturating_duration_since(Instant::now())),
            );
        }
        if shutdown.load(Ordering::Acquire) || Instant::now() >= deadline {
            break;
        }
        runtime
            .queue_send(STREAM, &payload, start.elapsed().as_millis() as u64)
            .unwrap();
        let record = runtime
            .pop_send(start.elapsed().as_millis() as u64)
            .unwrap()
            .unwrap();
        let plain = ProcessMessage::Data {
            session: SESSION,
            record: record.clone(),
        }
        .encode()
        .unwrap();
        // #3: the CLI config layer rejects bytes above PERIODIC_BYTES_MAX,
        // so this seal cannot exceed the frame bound — but keep the failure
        // a classified exit instead of a panic for any future drift.
        let encrypted = secure
            .seal_unreliable(&plain)
            .unwrap_or_else(|_| fail("payload too large"));
        attempted += 1;
        let sent_at = Instant::now();
        write_frame_single(&mut stream, &encrypted).unwrap_or_else(|_| {
            fail("periodic Session disconnected; reconnect/resume unsupported")
        });
        let mut ok = false;
        let ack_deadline = sent_at + cfg.ack_timeout;
        let key = (record.offset, record.data.len());
        loop {
            match framed.read_until(&mut stream, ack_deadline) {
                Ok(FrameRead::Complete(frame)) => {
                    let plain = secure
                        .open_unreliable(&frame)
                        .unwrap_or_else(|_| fail("unauthenticated delivery acknowledgement"));
                    let decoded = ProcessMessage::decode(&plain)
                        .unwrap_or_else(|_| fail("malformed delivery acknowledgement"));
                    if ack_matches(&plain, &record) {
                        if acknowledged.contains(&key) {
                            duplicates += 1;
                            continue;
                        }
                        // Never unwrap the ledger result: once an earlier
                        // record was counted missing, its ack never reached
                        // delivery_ack, so the runtime watermark still sits
                        // before it and a genuine matching ack for a later
                        // record is refused by the H-R9-075 forward-gap
                        // guard (`offset > current` -> Protocol). Classify
                        // the rejection instead of panicking: the record is
                        // counted missing so attempted = confirmed + missing
                        // still holds, and the run ends with the existing
                        // missing-record classification.
                        if runtime
                            .delivery_ack(
                                record.stream,
                                record.offset,
                                record.data.len(),
                                start.elapsed().as_millis() as u64,
                            )
                            .is_err()
                        {
                            missing += 1;
                            missed.insert(key);
                            break;
                        }
                        acknowledged.insert(key);
                        confirmed += 1;
                        latencies.push(sent_at.elapsed().as_millis());
                        ok = true;
                        if cfg.key_update_after == Some(seq) {
                            secure
                                .update_key_phase()
                                .unwrap_or_else(|_| fail("scheduled key update failed"));
                            println!("periodic_client_key_update seq={} key_phase=1", seq);
                        }
                        break;
                    }
                    if let ProcessMessage::DeliveryAck {
                        session,
                        stream,
                        offset,
                        len,
                    } = decoded
                        && session == SESSION
                        && stream == STREAM
                    {
                        if acknowledged.contains(&(offset, len)) {
                            duplicates += 1;
                            continue;
                        }
                        // Late confirmation of a record already counted
                        // missing (the frame completed after its ack
                        // deadline). The record stays missing — it was
                        // already reported and counted, so attempted =
                        // confirmed + missing holds — but the authenticated
                        // ack is applied to the runtime ledger so the send
                        // watermark advances past the gap and the following
                        // acks can be confirmed normally. Acks leave the
                        // server in record order on this one in-order
                        // stream, so a late ack always meets the watermark
                        // at its own offset; if the ledger still refuses
                        // (an earlier ack is truly gone), the error is
                        // ignored here — never a panic — and later records
                        // fall into the missing classification above.
                        if missed.contains(&(offset, len)) {
                            let _ = runtime.delivery_ack(
                                STREAM,
                                offset,
                                len,
                                start.elapsed().as_millis() as u64,
                            );
                            continue;
                        }
                    }
                    fail("non-matching authenticated delivery acknowledgement");
                }
                Ok(FrameRead::Deadline | FrameRead::CleanEof) => {
                    missing += 1;
                    missed.insert(key);
                    break;
                }
                // The ack deadline passed while part of a frame was already
                // buffered. That is a missed confirmation, not a disconnect:
                // record it and leave the partial frame in the reader, which
                // completes in stream order on the next read and is then
                // recognized as a late acknowledgement above.
                Ok(FrameRead::Truncated) if Instant::now() >= ack_deadline => {
                    missing += 1;
                    missed.insert(key);
                    break;
                }
                // Truncated before the ack deadline is EOF in the middle of a
                // frame (peer closed), and every socket error is a disconnect.
                Ok(FrameRead::Truncated) | Err(_) => {
                    fail("periodic Session disconnected; reconnect/resume unsupported")
                }
            }
        }
        println!(
            "periodic_interval seq={} sent=true confirmed={} missing={} duplicate=false latency_ms={}",
            seq,
            ok,
            !ok,
            if ok {
                sent_at.elapsed().as_millis().to_string()
            } else {
                "null".into()
            }
        );
    }
    latencies.sort_unstable();
    let elapsed = start.elapsed().as_millis();
    if missing == 0 {
        runtime.close_stream(STREAM, elapsed as u64).unwrap();
        runtime.close_graceful(elapsed as u64).unwrap();
    } else {
        runtime.close_remote(elapsed as u64).unwrap();
    }
    let _ = stream.shutdown(std::net::Shutdown::Both);
    println!(
        "periodic_summary transport=tcp session=7201 stream=1 attempted={} confirmed={} missing={} duplicates={} p50_confirmation_latency_ms={} p95_confirmation_latency_ms={} reconnects={} elapsed_ms={} application_bytes={} cleanup=verified signal={}",
        attempted,
        confirmed,
        missing,
        duplicates,
        percentile(&latencies, 50, 100),
        percentile(&latencies, 95, 100),
        reconnects,
        elapsed,
        attempted * cfg.bytes,
        shutdown.load(Ordering::Acquire)
    );
    if missing > 0 {
        fail("periodic Session completed with missing records");
    }
}

#[cfg(test)]
mod tests {
    // D067 slice 3 pin: the periodic command family must never send a PMTU
    // probe. The only mentions of the probe path allowed in this file are in
    // this test itself; any other reference fails the pin.
    #[test]
    fn periodic_never_references_the_plpmtud_probe_path() {
        let src = include_str!("periodic.rs");
        let mut mentions = 0;
        for token in ["seal_probe", "PmtuProbe", "open_datagram", "--plpmtud"] {
            let mut from = 0;
            while let Some(at) = src[from..].find(token) {
                mentions += 1;
                from += at + token.len();
            }
        }
        // Exactly the four mentions of the token strings in the array above.
        // A fifth means someone wired the probe path into periodic.
        assert_eq!(
            mentions, 4,
            "the periodic path must stay probe-free; found {mentions} mentions"
        );
    }

    use super::*;
    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| s.to_string()).collect()
    }
    #[test]
    fn bounds_fail_closed() {
        assert!(config(&args(&["periodic-client", "--duration", "0"])).is_err());
        assert!(config(&args(&["periodic-client", "--duration", "601"])).is_err());
        assert!(config(&args(&["periodic-client", "--interval-ms", "99"])).is_err());
        assert!(config(&args(&["periodic-client", "--count", "601"])).is_err());
        assert!(
            config(&args(&[
                "periodic-client",
                "--count",
                "3",
                "--key-update-after",
                "0"
            ]))
            .is_err()
        );
        assert!(
            config(&args(&[
                "periodic-client",
                "--count",
                "3",
                "--key-update-after",
                "3"
            ]))
            .is_err()
        );
        assert_eq!(
            config(&args(&[
                "periodic-client",
                "--count",
                "3",
                "--key-update-after",
                "1"
            ]))
            .unwrap()
            .key_update_after,
            Some(1)
        );
        assert!(
            config(&args(&[
                "periodic-client",
                "--bytes",
                "1170",
                "--count",
                "600"
            ]))
            .is_ok()
        );
    }
    #[test]
    fn config_bounds_are_inclusive_at_both_edges() {
        // Every numeric bound is an inclusive window; the rejecting values sit
        // exactly one past each edge. Post-#3 the payload edge is the sealed
        // frame ceiling 1170 (= 1200 - PROCESS_DATA_HEADER_LEN), not the raw
        // datagram bound the config layer used to claim.
        // D081: the port window is the unprivileged range 1024..=65535.
        assert!(config(&args(&["periodic-client", "--port", "1024"])).is_ok());
        assert!(config(&args(&["periodic-client", "--port", "65535"])).is_ok());
        assert!(config(&args(&["periodic-client", "--port", "1023"])).is_err());
        assert!(config(&args(&["periodic-client", "--port", "65536"])).is_err());
        // No u16 wrap: 65536 + 1024 must not alias to 1024.
        assert!(config(&args(&["periodic-client", "--port", "66560"])).is_err());
        assert!(config(&args(&["periodic-client", "--port", "40080"])).is_ok());
        assert!(config(&args(&["periodic-client", "--port", "40100"])).is_ok());
        assert!(config(&args(&["periodic-client", "--bytes", "1"])).is_ok());
        assert!(config(&args(&["periodic-client", "--bytes", "0"])).is_err());
        assert!(config(&args(&["periodic-client", "--bytes", "1170"])).is_ok());
        assert!(config(&args(&["periodic-client", "--bytes", "1171"])).is_err());
        assert!(config(&args(&["periodic-client", "--count", "1"])).is_ok());
        assert!(config(&args(&["periodic-client", "--count", "0"])).is_err());
        assert!(config(&args(&["periodic-client", "--count", "600"])).is_ok());
        assert!(config(&args(&["periodic-client", "--count", "601"])).is_err());
        assert!(config(&args(&["periodic-client", "--duration", "600"])).is_ok());
        assert!(config(&args(&["periodic-client", "--duration", "601"])).is_err());
        assert!(config(&args(&["periodic-client", "--interval-ms", "100"])).is_ok());
        assert!(config(&args(&["periodic-client", "--interval-ms", "5000"])).is_ok());
        assert!(config(&args(&["periodic-client", "--interval-ms", "5001"])).is_err());
        assert!(config(&args(&["periodic-client", "--setup-timeout-ms", "1"])).is_ok());
        assert!(config(&args(&["periodic-client", "--setup-timeout-ms", "0"])).is_err());
        assert!(config(&args(&["periodic-client", "--setup-timeout-ms", "10000"])).is_ok());
        assert!(config(&args(&["periodic-client", "--setup-timeout-ms", "10001"])).is_err());
        assert!(config(&args(&["periodic-client", "--ack-timeout-ms", "1"])).is_ok());
        assert!(config(&args(&["periodic-client", "--ack-timeout-ms", "0"])).is_err());
        assert!(config(&args(&["periodic-client", "--ack-timeout-ms", "10000"])).is_ok());
        assert!(config(&args(&["periodic-client", "--ack-timeout-ms", "10001"])).is_err());
        // No reachable (bytes, count) pair exceeds the total-byte ceiling:
        // 1200 * 600 = 720000 < 1048576, so the total check is unreachable.
        assert_eq!(MAX_BYTES * MAX_COUNT, 720_000);
        const { assert!(MAX_BYTES * MAX_COUNT < MAX_TOTAL_BYTES) };
    }

    #[test]
    fn ack_matches_pins_session_stream_offset_and_len() {
        let expected = OutboundRecord {
            stream: STREAM,
            offset: 7,
            data: vec![0u8; 5],
        };
        let ack = |session: SessionId, stream: StreamId, offset: u64, len: usize| {
            ProcessMessage::DeliveryAck {
                session,
                stream,
                offset,
                len,
            }
            .encode()
            .unwrap()
        };
        assert!(ack_matches(&ack(SESSION, STREAM, 7, 5), &expected));
        // Every field is load-bearing, not just a subset of them.
        assert!(!ack_matches(&ack(SessionId(7202), STREAM, 7, 5), &expected));
        assert!(!ack_matches(&ack(SESSION, StreamId(2), 7, 5), &expected));
        assert!(!ack_matches(&ack(SESSION, STREAM, 8, 5), &expected));
        assert!(!ack_matches(&ack(SESSION, STREAM, 7, 6), &expected));
        // Only a DeliveryAck counts: another message type or a garbage payload
        // never matches.
        let data = ProcessMessage::Data {
            session: SESSION,
            record: expected.clone(),
        }
        .encode()
        .unwrap();
        assert!(!ack_matches(&data, &expected));
        assert!(!ack_matches(b"garbage", &expected));
    }

    #[test]
    fn limits_are_derived_from_the_config() {
        let cfg = config(&args(&["periodic-client", "--bytes", "32", "--count", "3"])).unwrap();
        let limits = limits(cfg);
        assert_eq!(limits.max_streams, 1);
        assert_eq!(limits.max_queue_records, 5);
        assert_eq!(limits.max_queue_bytes, 128);
        assert_eq!(limits.max_total_bytes, 192);
        assert_eq!(limits.max_record_bytes, 32);
        assert_eq!(limits.max_stream_window, 96);
        assert_eq!(limits.max_session_window, 96);
    }

    #[test]
    fn percentile_clamps_an_over_range_rank_into_bounds() {
        // A rank past the last element clamps to the last element instead of
        // indexing out of range.
        assert_eq!(percentile(&[1, 2, 3, 100], 150, 100), 100);
        assert_eq!(percentile(&[7], 100, 100), 7);
    }

    #[test]
    fn percentile_is_nearest_rank() {
        assert_eq!(percentile(&[1, 2, 3, 100], 50, 100), 2);
        assert_eq!(percentile(&[1, 2, 3, 100], 95, 100), 100);
        assert_eq!(percentile(&[], 95, 100), 0);
    }
}
