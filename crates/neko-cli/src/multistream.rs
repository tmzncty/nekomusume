//! Bounded TCP multi-stream executable fixture for deterministic VPS validation.
use neko_crypto::{
    InitiatorHandshake, LocalIdentity, RecordContext, ResponderHandshake, SecureSession,
    TrustPolicy, TrustRecord, TrustStatus,
};
use neko_session::{
    InboundRecord, ProcessMessage, RuntimeEventKind, RuntimeLimits, SessionId, SessionRuntime,
    StreamId,
};
use neko_wire::{NEGOTIATION_VERSION, NegotiationRole, VersionNegotiator};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

const MAX_STREAMS: usize = 16;
const MAX_RECORDS: usize = 64;
const MAX_BYTES: usize = 1024;
const MAX_FRAME: usize = neko_session::PROCESS_FRAME_MAX + 8 + neko_crypto::RECORD_CONTEXT_LEN + 16;
const DOMAIN: &[u8] = b"nekomusume/neko-cli/multistream/v1";
const SCOPE: &[u8] = b"neko-cli/multistream";
const SUPPORTED_VERSIONS: &[u16] = &[NEGOTIATION_VERSION];
const SESSION: SessionId = SessionId(0x4e454b4f);

fn option(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|x| x[0] == name).map(|x| x[1].clone())
}
fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if s.len() != 64 || !s.is_ascii() {
        return Err("key must be 32-byte hex".into());
    }
    (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| "invalid key hex".to_string()))
        .collect()
}
fn identity(args: &[String]) -> LocalIdentity {
    let path = option(args, "--identity").unwrap_or_else(|| fail("--identity is required".into()));
    crate::read_identity(&path.into()).unwrap_or_else(|| fail("identity is required".into()))
}
fn context() -> RecordContext {
    RecordContext {
        delivery_epoch: 1,
        key_phase: 0,
        path_generation: 1,
        stream_id: 0,
        direction: 0,
    }
}
fn secure_write(s: &mut TcpStream, session: &mut SecureSession, msg: &ProcessMessage) {
    let wire = session
        .seal(
            &msg.encode()
                .unwrap_or_else(|_| fail("message encode failed".into())),
        )
        .unwrap_or_else(|_| fail("encryption failed".into()));
    frame_write(s, &wire).unwrap_or_else(|e| fail(e));
}
fn secure_read(s: &mut TcpStream, session: &mut SecureSession) -> ProcessMessage {
    let wire = frame_read(s).unwrap_or_else(|e| fail(e));
    let plain = session
        .open(&wire)
        .unwrap_or_else(|_| fail("unauthenticated transport frame".into()));
    ProcessMessage::decode(&plain).unwrap_or_else(|_| fail("malformed process message".into()))
}
fn server_handshake(
    socket: &mut TcpStream,
    id: &LocalIdentity,
    client_key: &[u8],
    admission: &mut crate::preauth::ListenerAdmission,
    ticket: &mut crate::preauth::AdmissionTicket,
) -> Result<SecureSession, &'static str> {
    let mut negotiation = VersionNegotiator::new(NegotiationRole::Server, SUPPORTED_VERSIONS)
        .map_err(|_| "handshake setup failed")?;
    let mut reader = crate::framed::FramedReader::new(MAX_FRAME);
    let deadline = Instant::now() + Duration::from_secs(5);
    let hello = crate::preauth::read_staged_frame(
        &mut reader,
        socket,
        MAX_FRAME,
        deadline,
        admission,
        ticket,
        64,
        64,
    )
    .map_err(|_| "handshake rejected")?;
    let response = negotiation
        .server_accept_hello(&hello)
        .map_err(|_| "handshake rejected")?;
    let response_permit_1 = admission
        .charge_response(ticket, response.len() + 4)
        .map_err(|_| "pre-auth response rejected")?;
    admission
        .send_tcp_response(socket, &response, response_permit_1)
        .map_err(|_| "pre-auth response deadline elapsed")?;
    let binding = negotiation
        .authenticated_binding()
        .map_err(|_| "handshake rejected")?;
    let policy = TrustPolicy::new(vec![TrustRecord {
        version: 1,
        public_key: client_key.to_vec(),
        scope: SCOPE.to_vec(),
        status: TrustStatus::Active,
    }]);
    let hs = ResponderHandshake::new_with_prologue_binding(id, policy, DOMAIN, binding.as_bytes())
        .map_err(|_| "handshake setup failed")?;
    let first = crate::preauth::read_staged_frame(
        &mut reader,
        socket,
        1024,
        deadline,
        admission,
        ticket,
        4096,
        4096,
    )
    .map_err(|_| "handshake rejected")?;
    let (response, session) = hs
        .receive_first(&first, context())
        .map_err(|_| "handshake rejected")?;
    let response_permit_2 = admission
        .charge_response(ticket, response.len() + 4)
        .map_err(|_| "pre-auth response rejected")?;
    admission
        .send_tcp_response(socket, &response, response_permit_2)
        .map_err(|_| "pre-auth response deadline elapsed")?;
    negotiation.admit_data().map_err(|_| "handshake rejected")?;
    Ok(session)
}
fn client_handshake(
    socket: &mut TcpStream,
    id: LocalIdentity,
    server_key: Vec<u8>,
) -> SecureSession {
    let mut negotiation = VersionNegotiator::new(NegotiationRole::Client, SUPPORTED_VERSIONS)
        .unwrap_or_else(|_| fail("handshake setup failed".into()));
    let hello = negotiation
        .client_hello()
        .unwrap_or_else(|_| fail("handshake rejected".into()));
    frame_write(socket, &hello).unwrap_or_else(|_| fail("handshake rejected".into()));
    let response = frame_read(socket).unwrap_or_else(|_| fail("handshake rejected".into()));
    negotiation
        .client_accept_response(&response)
        .unwrap_or_else(|_| fail("handshake rejected".into()));
    let binding = negotiation
        .authenticated_binding()
        .unwrap_or_else(|_| fail("handshake rejected".into()));
    let mut hs = InitiatorHandshake::new_with_prologue_binding(
        &id,
        &server_key,
        SCOPE,
        DOMAIN,
        binding.as_bytes(),
    )
    .unwrap_or_else(|_| fail("handshake setup failed".into()));
    frame_write(
        socket,
        &hs.first_message()
            .unwrap_or_else(|_| fail("handshake rejected".into())),
    )
    .unwrap_or_else(|_| fail("handshake rejected".into()));
    let response = frame_read(socket).unwrap_or_else(|_| fail("handshake rejected".into()));
    let session = hs
        .finish(&response, context())
        .unwrap_or_else(|_| fail("handshake rejected".into()));
    negotiation
        .admit_data()
        .unwrap_or_else(|_| fail("handshake rejected".into()));
    session
}

fn arg(args: &[String], name: &str, default: usize) -> usize {
    args.windows(2)
        .find(|x| x[0] == name)
        .map(|x| {
            x[1].parse()
                .unwrap_or_else(|_| fail(format!("invalid {name}")))
        })
        .unwrap_or(default)
}
fn bounds(streams: usize, records: usize, bytes: usize) -> Result<(), &'static str> {
    let measurement = crate::measurement::enabled();
    let streams_max = if measurement {
        crate::measurement::MULTISTREAM_STREAMS_MAX
    } else {
        MAX_STREAMS
    };
    let records_max = if measurement {
        crate::measurement::multistream_records_max(streams)
    } else {
        MAX_RECORDS
    };
    let bytes_max = if measurement {
        crate::measurement::MULTISTREAM_RECORD_BYTES_MAX
    } else {
        MAX_BYTES
    };
    let total_max = if measurement {
        crate::measurement::MULTISTREAM_TOTAL_MAX
    } else {
        1 << 20
    };
    if !(1..=streams_max).contains(&streams) {
        return Err(if measurement {
            "streams outside 1-256"
        } else {
            "streams outside 1-16"
        });
    }
    if !(1..=records_max).contains(&records) {
        return Err(if measurement {
            "records exceeds the measurement ceiling for this stream count"
        } else {
            "records outside 1-64"
        });
    }
    if !(1..=bytes_max).contains(&bytes) {
        return Err(if measurement {
            "bytes outside 1-4000"
        } else {
            "bytes outside 1-1024"
        });
    }
    streams
        .checked_mul(records)
        .and_then(|n| n.checked_mul(bytes))
        .filter(|n| *n <= total_max)
        .ok_or(if measurement {
            "total payload exceeds the runtime total-byte limit"
        } else {
            "total payload outside 1 MiB"
        })?;
    Ok(())
}
fn frame_read(s: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut h = [0; 4];
    s.read_exact(&mut h).map_err(|e| e.to_string())?;
    let n = u32::from_be_bytes(h) as usize;
    if n > MAX_FRAME {
        return Err("frame exceeds bound".into());
    }
    let mut b = vec![0; n];
    s.read_exact(&mut b).map_err(|e| e.to_string())?;
    Ok(b)
}
fn frame_write(s: &mut TcpStream, b: &[u8]) -> Result<(), String> {
    if b.len() > MAX_FRAME {
        return Err("frame exceeds bound".into());
    }
    // Single-write framing, mirroring main.rs write_frame (P1-pre, follow-up
    // to b81785e): one staged buffer per frame keeps NODELAY from splitting
    // header and payload into two segments.
    let mut staged = Vec::with_capacity(4 + b.len());
    staged.extend_from_slice(&(b.len() as u32).to_be_bytes());
    staged.extend_from_slice(b);
    s.write_all(&staged).map_err(|e| e.to_string())?;
    s.flush().map_err(|e| e.to_string())
}
fn limits(
    streams: usize,
    records: usize,
    bytes: usize,
    session_window: usize,
    stream_window: usize,
) -> RuntimeLimits {
    RuntimeLimits {
        max_streams: streams,
        max_queue_records: streams * records + 1,
        max_queue_bytes: 1 << 20,
        max_total_bytes: streams * records * bytes,
        max_record_bytes: bytes,
        max_session_window: session_window,
        max_stream_window: stream_window,
        ..RuntimeLimits::default()
    }
}
fn fail(e: String) -> ! {
    eprintln!("neko: {e}");
    std::process::exit(2)
}
fn config(args: &[String]) -> (usize, usize, usize, usize, usize) {
    let v = (
        arg(args, "--streams", 2),
        arg(args, "--records", 3),
        arg(args, "--bytes", 32),
        arg(args, "--session-window", 1 << 20),
        arg(args, "--stream-window", 3 * arg(args, "--bytes", 32)),
    );
    bounds(v.0, v.1, v.2).unwrap_or_else(|e| fail(e.into()));
    v
}
/// D078: the runtime event history is a bounded ring, so the client tallies
/// advance by the monotonic `seq` cursor instead of re-scanning the log —
/// counting the whole retained log would silently truncate on long runs.
#[derive(Default)]
struct EventTally {
    cursor: Option<u64>,
    window_exhausted: usize,
    ack_released: usize,
    resumed: usize,
}
impl EventTally {
    fn advance(&mut self, runtime: &SessionRuntime) {
        for event in runtime.events() {
            if Some(event.seq) <= self.cursor {
                continue;
            }
            self.cursor = Some(event.seq);
            match event.kind {
                RuntimeEventKind::WindowExhausted => self.window_exhausted += 1,
                RuntimeEventKind::AckReleased => self.ack_released += 1,
                RuntimeEventKind::Resumed => self.resumed += 1,
                _ => {}
            }
        }
    }
}
pub fn run(args: &[String]) {
    crate::measurement::emit_marker();
    let mode = args
        .windows(2)
        .find(|x| x[0] == "--mode")
        .map(|x| x[1].as_str())
        .unwrap_or("client");
    let (streams, records, bytes, session_window, stream_window) = config(args);
    let port = arg(args, "--port", 40082);
    // D081: validate at the usize width before narrowing, so a value
    // above 65535 cannot wrap into the accepted range.
    if !(crate::MIN_PORT as usize..=crate::MAX_PORT as usize).contains(&port) {
        fail(crate::PORT_OUTSIDE.into());
    }
    let port = port as u16;
    let addr = args
        .windows(2)
        .find(|x| x[0] == "--addr")
        .map(|x| x[1].clone())
        .unwrap_or_else(|| format!("127.0.0.1:{port}"));
    let addr = addr
        .parse::<std::net::SocketAddr>()
        .unwrap_or_else(|_| fail("invalid --addr".into()));
    let peer_key = match mode {
        "server" => hex_decode(
            &option(args, "--client-key")
                .unwrap_or_else(|| fail("--client-key is required".into())),
        )
        .unwrap_or_else(|e| fail(e)),
        "client" => hex_decode(
            &option(args, "--server-key")
                .unwrap_or_else(|| fail("--server-key is required".into())),
        )
        .unwrap_or_else(|e| fail(e)),
        _ => fail("mode must be server or client".into()),
    };
    let identity = identity(args);
    let total = streams * records * bytes;
    if mode == "server" {
        let listener = TcpListener::bind(addr).unwrap_or_else(|e| fail(format!("bind: {e}")));
        // F1 (review-2026-10-07 lane-a): a pre-auth admission rejection or a
        // single-connection handshake failure closes THAT connection and the
        // accept loop continues; an unauthenticated remote must not be able
        // to exit the multistream server. Only a successful authentication
        // proceeds to the bounded single-Session data phase.
        let mut authenticated = None;
        while authenticated.is_none() {
            let (mut socket, peer) = match listener.accept() {
                Ok(accepted) => accepted,
                // P1 nit: a transient accept error (ECONNABORTED, EMFILE, ...)
                // closes no session; back off instead of exiting the listener.
                Err(_) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                }
            };
            crate::bulk::apply_f1_nodelay(&socket);
            let mut preauth = crate::preauth::ListenerAdmission::new();
            let mut admission = match preauth.admit_carrier(crate::preauth::CarrierKind::Tcp, peer)
            {
                Ok(ticket) => ticket,
                Err(_) => {
                    eprintln!("neko: pre-auth admission rejected (connection closed)");
                    drop(socket);
                    continue;
                }
            };
            // P1 (reviewer): the accepted stream has no read timeout by default,
            // so the handshake deadline in `server_handshake` was never observed
            // and one silent stranger could pin the single-threaded accept loop
            // forever. Poll like periodic/bulk (100 ms) so that deadline fires.
            if socket
                .set_read_timeout(Some(Duration::from_millis(100)))
                .is_err()
            {
                preauth.release(admission);
                eprintln!("neko: socket timeout setup failed (connection closed)");
                let _ = socket.shutdown(std::net::Shutdown::Both);
                continue;
            }
            match server_handshake(
                &mut socket,
                &identity,
                &peer_key,
                &mut preauth,
                &mut admission,
            ) {
                Ok(session) => {
                    // Post-authentication reads keep the original blocking
                    // behaviour; the short poll timeout only bounds the
                    // pre-auth handshake deadline.
                    let _ = socket.set_read_timeout(None);
                    authenticated = Some((socket, preauth, admission, session, peer));
                }
                Err(reason) => {
                    preauth.release(admission);
                    eprintln!("neko: {reason} (connection closed)");
                    let _ = socket.shutdown(std::net::Shutdown::Both);
                }
            }
        }
        let (mut socket, mut preauth, admission, mut secure, peer) = authenticated.unwrap();
        preauth.release(admission);
        let mut runtime = SessionRuntime::new(
            SESSION,
            limits(streams, records, bytes, session_window, stream_window),
            0,
        )
        .unwrap();
        for stream in 0..streams {
            runtime.open_stream(StreamId(stream as u64 + 1), 0).unwrap();
        }
        let mut received = 0usize;
        for _ in 0..streams * records {
            let msg = secure_read(&mut socket, &mut secure);
            let ProcessMessage::Data { session, record } = msg else {
                fail("expected data message".into())
            };
            if session != SESSION || record.data.len() != bytes {
                fail("session or record bound mismatch".into());
            }
            runtime
                .receive(
                    InboundRecord {
                        stream: record.stream,
                        offset: record.offset,
                        data: record.data.clone(),
                    },
                    received as u64,
                )
                .unwrap_or_else(|_| fail("out-of-order or over-limit record".into()));
            let ack = ProcessMessage::DeliveryAck {
                session: SESSION,
                stream: record.stream,
                offset: record.offset,
                len: record.data.len(),
            };
            secure_write(&mut socket, &mut secure, &ack);
            runtime
                .pop_receive(received as u64 + 1)
                .unwrap_or_else(|_| fail("receive release failed".into()));
            received += 1;
        }
        let json = format!(
            "{{\"ok\":true,\"role\":\"server\",\"peer\":\"{}\",\"streams\":{},\"records_per_stream\":{},\"bytes_per_record\":{},\"records\":{},\"payload_bytes\":{}}}",
            peer, streams, records, bytes, received, total
        );
        println!("{json}");
    } else {
        let mut socket = TcpStream::connect(addr).unwrap_or_else(|e| fail(format!("connect: {e}")));
        crate::bulk::apply_f1_nodelay(&socket);
        let mut secure = client_handshake(&mut socket, identity, peer_key);
        let mut runtime = SessionRuntime::new(
            SESSION,
            limits(streams, records, bytes, session_window, stream_window),
            0,
        )
        .unwrap();
        for stream in 0..streams {
            runtime.open_stream(StreamId(stream as u64 + 1), 0).unwrap();
        }
        let mut sent = 0usize;
        let mut tally = EventTally::default();
        tally.advance(&runtime);
        let flush = |runtime: &mut SessionRuntime,
                     socket: &mut TcpStream,
                     secure: &mut SecureSession,
                     sent: &mut usize,
                     tally: &mut EventTally| {
            while let Some(record) = runtime.pop_send(*sent as u64).unwrap() {
                let stream = record.stream;
                let offset = record.offset;
                let len = record.data.len();
                secure_write(
                    socket,
                    secure,
                    &ProcessMessage::Data {
                        session: SESSION,
                        record,
                    },
                );
                let ack = secure_read(socket, secure);
                let ProcessMessage::DeliveryAck {
                    session,
                    stream: ack_stream,
                    offset: ack_offset,
                    len: ack_len,
                } = ack
                else {
                    fail("expected acknowledgement".into())
                };
                if session != SESSION
                    || ack_stream != stream
                    || ack_offset != offset
                    || ack_len != len
                {
                    fail("acknowledgement mismatch".into());
                }
                runtime
                    .delivery_ack(stream, offset, len, *sent as u64)
                    .unwrap();
                tally.advance(runtime);
                *sent += 1;
            }
        };
        for round in 0..records {
            for stream in 0..streams {
                let id = StreamId(stream as u64 + 1);
                let data = vec![(stream + round) as u8; bytes];
                loop {
                    match runtime.queue_send(id, &data, sent as u64) {
                        Ok(_) => {
                            tally.advance(&runtime);
                            break;
                        }
                        Err(neko_session::RuntimeError::QueueFull) => {
                            tally.advance(&runtime);
                            flush(
                                &mut runtime,
                                &mut socket,
                                &mut secure,
                                &mut sent,
                                &mut tally,
                            );
                        }
                        Err(error) => fail(format!("queue failed: {error:?}")),
                    }
                }
            }
        }
        flush(
            &mut runtime,
            &mut socket,
            &mut secure,
            &mut sent,
            &mut tally,
        );
        let events: Vec<_> = runtime.observable_events().map(|e| e.kind.name()).collect();
        println!(
            "{{\"ok\":true,\"role\":\"client\",\"streams\":{},\"records_per_stream\":{},\"bytes_per_record\":{},\"records\":{},\"payload_bytes\":{},\"window_exhausted\":{},\"ack_released\":{},\"resumed\":{},\"events\":\"{}\",\"events_dropped\":{}}}",
            streams,
            records,
            bytes,
            sent,
            total,
            tally.window_exhausted,
            tally.ack_released,
            tally.resumed,
            events.join(","),
            runtime.events_dropped()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| s.to_string()).collect()
    }

    /// A connected loopback TCP pair, returned as (reader side, writer side).
    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let client = TcpStream::connect(address).unwrap();
        let (server, _) = listener.accept().unwrap();
        (server, client)
    }

    #[test]
    fn bounds_are_inclusive_and_the_total_is_one_mib() {
        assert!(bounds(1, 1, 1).is_ok());
        assert!(bounds(0, 1, 1).is_err());
        assert!(bounds(MAX_STREAMS, 1, 1).is_ok());
        assert!(bounds(MAX_STREAMS + 1, 1, 1).is_err());
        assert!(bounds(1, MAX_RECORDS, 1).is_ok());
        assert!(bounds(1, MAX_RECORDS + 1, 1).is_err());
        assert!(bounds(1, 0, 1).is_err());
        assert!(bounds(1, 1, MAX_BYTES).is_ok());
        assert!(bounds(1, 1, MAX_BYTES + 1).is_err());
        assert!(bounds(1, 1, 0).is_err());
        // The largest individually-legal product is exactly the 1 MiB ceiling.
        assert_eq!(MAX_STREAMS * MAX_RECORDS * MAX_BYTES, 1 << 20);
        assert!(bounds(MAX_STREAMS, MAX_RECORDS, MAX_BYTES).is_ok());
    }

    #[test]
    fn hex_decode_requires_exactly_64_ascii_hex_digits() {
        assert_eq!(hex_decode(&"ab".repeat(32)).unwrap(), vec![0xab; 32]);
        assert_eq!(hex_decode(&"AB".repeat(32)).unwrap(), vec![0xab; 32]);
        assert_eq!(hex_decode(&"09".repeat(32)).unwrap(), vec![0x09; 32]);
        // Wrong lengths are refused, in both directions.
        assert!(hex_decode(&"ab".repeat(31)).is_err());
        assert!(hex_decode(&"a".repeat(63)).is_err());
        assert!(hex_decode(&"a".repeat(65)).is_err());
        assert!(hex_decode(&"ab".repeat(33)).is_err());
        // Right length, not hex.
        assert!(hex_decode(&"zz".repeat(32)).is_err());
        // Right length, not ASCII: the length check alone must not admit it,
        // and byte slicing must not split a multi-byte character.
        let mixed = format!("a{}{}", "\u{e9}".repeat(31), "b");
        assert_eq!(mixed.len(), 64);
        assert!(!mixed.is_ascii());
        assert!(hex_decode(&mixed).is_err());
    }

    #[test]
    fn option_and_arg_read_the_following_value_only() {
        let a = args(&["multistream", "--streams", "5", "--port", "40090"]);
        assert_eq!(option(&a, "--streams"), Some("5".to_string()));
        assert_eq!(option(&a, "--port"), Some("40090".to_string()));
        assert_eq!(option(&a, "--absent"), None);
        assert_eq!(option(&args(&["--streams"]), "--streams"), None);
        assert_eq!(arg(&a, "--streams", 7), 5);
        assert_eq!(arg(&a, "--records", 7), 7);
        assert_eq!(arg(&args(&["--streams", "1"]), "--streams", 7), 1);
    }

    #[test]
    fn config_defaults_match_the_documented_bounds() {
        assert_eq!(config(&args(&[])), (2, 3, 32, 1 << 20, 96));
        // The stream window default is three times the byte size.
        assert_eq!(config(&args(&["--bytes", "64"])), (2, 3, 64, 1 << 20, 192));
    }

    #[test]
    fn limits_are_scaled_from_the_frame_configuration() {
        let l = limits(2, 3, 32, 1 << 20, 96);
        assert_eq!(l.max_streams, 2);
        assert_eq!(l.max_queue_records, 7);
        assert_eq!(l.max_queue_bytes, 1 << 20);
        assert_eq!(l.max_total_bytes, 192);
        assert_eq!(l.max_record_bytes, 32);
        assert_eq!(l.max_stream_window, 96);
        assert_eq!(l.max_session_window, 1 << 20);
    }

    #[test]
    fn frames_carry_a_big_endian_length_and_are_bounded() {
        assert_eq!(MAX_FRAME, 4096 + 8 + neko_crypto::RECORD_CONTEXT_LEN + 16);
        let (mut server, mut client) = pair();
        frame_write(&mut client, b"hello").unwrap();
        assert_eq!(frame_read(&mut server).unwrap(), b"hello");
        // A frame of exactly MAX_FRAME bytes is legal: the writer side must
        // accept it, and the reader side must accept the declared length.
        let payload = vec![0xab_u8; MAX_FRAME];
        let writer = std::thread::spawn(move || {
            frame_write(&mut client, &payload).unwrap();
            client
        });
        assert_eq!(frame_read(&mut server).unwrap().len(), MAX_FRAME);
        let mut client = writer.join().unwrap();
        // One byte past the bound is refused on the write side without writing.
        assert!(frame_write(&mut client, &vec![0_u8; MAX_FRAME + 1]).is_err());
        // And on the read side, where a declared-overlong frame is refused
        // rather than consumed.
        let (mut server2, mut client2) = pair();
        client2
            .write_all(&((MAX_FRAME + 1) as u32).to_be_bytes())
            .unwrap();
        client2.write_all(&vec![0_u8; MAX_FRAME + 1]).unwrap();
        assert!(frame_read(&mut server2).is_err());
    }
}
