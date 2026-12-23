use crate::framed::{FrameRead, FrameStage, FramedReader};
use neko_crypto::{
    PreauthBudget, PreauthCarrierProfile, PreauthInputRecord, PreauthInputRecordPermit,
    PreauthLimits, PreauthQueuePermit, PreauthResponsePermit, PreauthStateId,
    ProcessPreauthAdmission, ProcessPreauthLimits,
};
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

const RESERVED_STATE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CarrierKind {
    Tcp,
    Udp,
}

pub(crate) struct ListenerAdmission {
    started: Instant,
    process: ProcessPreauthAdmission,
    /// Test-only override for the UDP carrier idle window
    /// (`--test-udp-preauth-idle-ms`); `None` keeps the D082 UDP profile.
    udp_idle_timeout_ms: Option<u64>,
}

pub(crate) struct AdmissionTicket {
    id: PreauthStateId,
    budget: PreauthBudget,
}

pub(crate) struct TcpInputReservation {
    inner: PreauthInputRecord,
    outer: PreauthInputRecordPermit,
}

impl TcpInputReservation {
    fn abandon(&mut self, admission: &mut ListenerAdmission, ticket: &mut AdmissionTicket) {
        let _ = ticket.budget.abandon_input_record(&mut self.inner);
        let _ = admission
            .process
            .abandon_input_record(&mut self.outer, admission.now_ms());
        admission.process.reject_state(ticket.id);
    }
}

pub(crate) struct QueueReservation {
    permit: Option<PreauthQueuePermit>,
}

impl AdmissionTicket {
    pub(crate) fn was_expired(&self, expired: &[PreauthStateId]) -> bool {
        expired.contains(&self.id)
    }
}

impl QueueReservation {
    pub(crate) fn invalidate_after_process_expiry(&mut self) {
        self.permit = None;
    }
}

trait BoundedWrite {
    fn write_with_budget(&mut self, bytes: &[u8], budget: Duration) -> io::Result<usize>;
    fn flush_with_budget(&mut self, budget: Duration) -> io::Result<()>;
    fn restore_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()>;
}

impl BoundedWrite for TcpStream {
    fn write_with_budget(&mut self, bytes: &[u8], budget: Duration) -> io::Result<usize> {
        self.set_write_timeout(Some(budget))?;
        self.write(bytes)
    }

    fn flush_with_budget(&mut self, budget: Duration) -> io::Result<()> {
        self.set_write_timeout(Some(budget))?;
        self.flush()
    }

    fn restore_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.set_write_timeout(timeout)
    }
}

fn remaining_budget(now_ms: u64, deadline_ms: u64) -> io::Result<Duration> {
    let remaining_ms = deadline_ms
        .checked_sub(now_ms)
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "response deadline elapsed"))?;
    if remaining_ms == 0 {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "response deadline elapsed",
        ));
    }
    Ok(Duration::from_millis(remaining_ms))
}

fn write_all_until<W: BoundedWrite, N: FnMut() -> u64>(
    writer: &mut W,
    mut bytes: &[u8],
    now: &mut N,
    deadline_ms: u64,
) -> io::Result<()> {
    while !bytes.is_empty() {
        let budget = remaining_budget(now(), deadline_ms)?;
        match writer.write_with_budget(bytes, budget) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "response write stalled",
                ));
            }
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn write_frame_until<W: BoundedWrite, N: FnMut() -> u64>(
    writer: &mut W,
    payload: &[u8],
    frame_len: u32,
    mut now: N,
    deadline_ms: u64,
) -> io::Result<()> {
    write_all_until(writer, &frame_len.to_be_bytes(), &mut now, deadline_ms)?;
    write_all_until(writer, payload, &mut now, deadline_ms)?;
    let budget = remaining_budget(now(), deadline_ms)?;
    writer.flush_with_budget(budget)
}

fn write_frame_restoring_timeout<W: BoundedWrite, N: FnMut() -> u64>(
    writer: &mut W,
    payload: &[u8],
    frame_len: u32,
    now: N,
    deadline_ms: u64,
    previous_timeout: Option<Duration>,
) -> io::Result<()> {
    let write_result = write_frame_until(writer, payload, frame_len, now, deadline_ms);
    let restore_result = writer.restore_write_timeout(previous_timeout);
    write_result.and(restore_result)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn read_staged_frame(
    reader: &mut FramedReader,
    stream: &mut TcpStream,
    max_frame_len: usize,
    deadline: Instant,
    admission: &mut ListenerAdmission,
    ticket: &mut AdmissionTicket,
    header_work: usize,
    body_work: usize,
) -> io::Result<Vec<u8>> {
    reader.set_max_frame_len(max_frame_len)?;
    let mut reservation: Option<TcpInputReservation> = None;
    let result = reader.read_until_staged(stream, deadline, |stage| {
        let rejected = || {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "pre-auth admission rejected",
            )
        };
        match stage {
            FrameStage::Header { bytes, work } => {
                let work = header_work
                    .checked_add(work.saturating_sub(64))
                    .ok_or_else(rejected)?;
                reservation = Some(
                    admission
                        .begin_tcp_input_record(ticket, bytes, work)
                        .map_err(|_| rejected())?,
                );
            }
            FrameStage::Body { bytes, work } => {
                let r = reservation.as_mut().ok_or_else(rejected)?;
                admission
                    .extend_tcp_input_record(
                        ticket,
                        r,
                        bytes,
                        body_work.saturating_sub(header_work).min(work),
                    )
                    .map_err(|_| rejected())?;
            }
            FrameStage::Complete => {
                let r = reservation.as_mut().ok_or_else(rejected)?;
                admission
                    .complete_tcp_input_record(ticket, r)
                    .map_err(|_| rejected())?;
            }
        }
        Ok(())
    });
    let complete = matches!(result, Ok(FrameRead::Complete(_)));
    if !complete && let Some(r) = reservation.as_mut() {
        r.abandon(admission, ticket);
    }
    match result {
        Ok(FrameRead::Complete(frame)) => Ok(frame),
        Ok(FrameRead::Deadline) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "frame deadline elapsed",
        )),
        Ok(FrameRead::CleanEof | FrameRead::Truncated) => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated frame",
        )),
        Err(error) => Err(error),
    }
}

impl ListenerAdmission {
    pub(crate) fn new() -> Self {
        Self {
            started: Instant::now(),
            process: ProcessPreauthAdmission::new(ProcessPreauthLimits::default(), 0)
                .expect("default pre-auth limits are valid"),
            udp_idle_timeout_ms: None,
        }
    }

    /// Test-only seam (`--test-udp-preauth-idle-ms`, bounded 1..=5000): sets
    /// the idle window of every UDP ticket admitted afterwards. Pending and
    /// post-auth (retained secure) tickets are the same `ProcessPreauthState`,
    /// so the override covers both. Default: `None` (D082 UDP profile 2000 ms).
    pub(crate) fn set_udp_idle_timeout_ms(&mut self, idle_timeout_ms: u64) -> Result<(), ()> {
        if idle_timeout_ms == 0 || idle_timeout_ms > PreauthCarrierProfile::UDP.max_lifetime_ms {
            return Err(());
        }
        self.udp_idle_timeout_ms = Some(idle_timeout_ms);
        Ok(())
    }

    fn udp_profile(&self) -> PreauthCarrierProfile {
        match self.udp_idle_timeout_ms {
            Some(idle_timeout_ms) => PreauthCarrierProfile {
                idle_timeout_ms,
                ..PreauthCarrierProfile::UDP
            },
            None => PreauthCarrierProfile::UDP,
        }
    }

    fn now_ms(&self) -> u64 {
        self.started
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    pub(crate) fn expire(&mut self) -> Vec<PreauthStateId> {
        self.process
            .expire_states(self.now_ms())
            .unwrap_or_default()
    }

    #[allow(dead_code)]
    pub(crate) fn admit(&mut self, peer: SocketAddr) -> Result<AdmissionTicket, ()> {
        self.admit_carrier(CarrierKind::Tcp, peer)
    }

    pub(crate) fn admit_carrier(
        &mut self,
        carrier: CarrierKind,
        peer: SocketAddr,
    ) -> Result<AdmissionTicket, ()> {
        let _ = self.expire();
        let now = self.now_ms();
        let source = source_key(carrier, peer);
        // D082: the UDP carrier uses its own per-carrier pre-auth profile
        // (both the per-ticket packet ceilings — 12 in / 12 out — and the
        // per-state idle/lifetime + per-source response-packet profile);
        // every other carrier keeps `PreauthLimits::default()` and the
        // process-default state profile. Global window ceilings are shared
        // and unchanged.
        let (id, limits) = match carrier {
            CarrierKind::Udp => {
                let id = self
                    .process
                    .admit_state_with_profile(
                        &source,
                        RESERVED_STATE_BYTES,
                        now,
                        self.udp_profile(),
                    )
                    .map_err(|_| ())?;
                (id, PreauthLimits::UDP_RETRY)
            }
            CarrierKind::Tcp => {
                let id = self
                    .process
                    .admit_state(&source, RESERVED_STATE_BYTES, now)
                    .map_err(|_| ())?;
                (id, PreauthLimits::default())
            }
        };
        let budget = match PreauthBudget::new(limits) {
            Ok(budget) => budget,
            Err(_) => {
                let _ = self.process.release(id);
                return Err(());
            }
        };
        Ok(AdmissionTicket { id, budget })
    }

    pub(crate) fn begin_tcp_input_record(
        &mut self,
        ticket: &mut AdmissionTicket,
        header_bytes: usize,
        header_work: usize,
    ) -> Result<TcpInputReservation, ()> {
        let inner = match ticket.budget.begin_input_record(header_bytes) {
            Ok(permit) => permit,
            Err(_) => {
                self.process.reject_state(ticket.id);
                return Err(());
            }
        };
        let outer = match self.process.begin_input_record(
            ticket.id,
            header_bytes,
            header_work,
            self.now_ms(),
        ) {
            Ok(permit) => permit,
            Err(_) => {
                self.process.reject_state(ticket.id);
                return Err(());
            }
        };
        Ok(TcpInputReservation { inner, outer })
    }

    pub(crate) fn extend_tcp_input_record(
        &mut self,
        ticket: &mut AdmissionTicket,
        reservation: &mut TcpInputReservation,
        body_bytes: usize,
        body_work: usize,
    ) -> Result<(), ()> {
        if ticket
            .budget
            .extend_input_record(&mut reservation.inner, body_bytes)
            .is_err()
        {
            self.process.reject_state(ticket.id);
            return Err(());
        }
        if self
            .process
            .extend_input_record(&mut reservation.outer, body_bytes, body_work, self.now_ms())
            .is_err()
        {
            self.process.reject_state(ticket.id);
            return Err(());
        }
        Ok(())
    }

    pub(crate) fn complete_tcp_input_record(
        &mut self,
        ticket: &mut AdmissionTicket,
        reservation: &mut TcpInputReservation,
    ) -> Result<(), ()> {
        if ticket
            .budget
            .complete_input_record(&mut reservation.inner)
            .is_err()
        {
            self.process.reject_state(ticket.id);
            return Err(());
        }
        if self
            .process
            .complete_input_record(&mut reservation.outer, self.now_ms())
            .is_err()
        {
            self.process.reject_state(ticket.id);
            return Err(());
        }
        Ok(())
    }

    pub(crate) fn charge_input(
        &mut self,
        ticket: &mut AdmissionTicket,
        bytes: usize,
        work_units: usize,
    ) -> Result<(), ()> {
        let now = self.now_ms();
        if ticket.budget.charge_input(bytes).is_err() {
            self.process.reject_state(ticket.id);
            return Err(());
        }
        if self
            .process
            .charge_input(ticket.id, bytes, work_units, now)
            .is_err()
        {
            let _ = ticket.budget.rollback_input(bytes);
            return Err(());
        }
        Ok(())
    }

    pub(crate) fn charge_response(
        &mut self,
        ticket: &mut AdmissionTicket,
        bytes: usize,
    ) -> Result<PreauthResponsePermit, ()> {
        let now = self.now_ms();
        if ticket.budget.charge_response(bytes).is_err() {
            self.process.reject_state(ticket.id);
            return Err(());
        }
        match self.process.charge_response(ticket.id, bytes, now) {
            Ok(permit) => Ok(permit),
            Err(_) => {
                let _ = ticket.budget.rollback_response(bytes);
                Err(())
            }
        }
    }

    fn effective_response_deadline(
        &self,
        permit: &PreauthResponsePermit,
        existing_timeout: Option<Duration>,
    ) -> Result<u64, ()> {
        let now = self.now_ms();
        remaining_budget(now, permit.deadline_ms()).map_err(|_| ())?;
        existing_timeout.map_or(Ok(permit.deadline_ms()), |timeout| {
            let millis: u64 = timeout.as_millis().try_into().map_err(|_| ())?;
            let caller_deadline = now.checked_add(millis).ok_or(())?;
            Ok(permit.deadline_ms().min(caller_deadline))
        })
    }

    pub(crate) fn suppress_charged_response(
        &mut self,
        permit: PreauthResponsePermit,
    ) -> Result<(), ()> {
        self.process
            .complete_response(permit, self.now_ms())
            .map_err(|_| ())
    }

    pub(crate) fn send_tcp_response(
        &mut self,
        stream: &mut TcpStream,
        payload: &[u8],
        permit: PreauthResponsePermit,
    ) -> Result<(), ()> {
        let previous_timeout = match stream.write_timeout() {
            Ok(timeout) => timeout,
            Err(_) => {
                let _ = self.process.abandon_response(permit);
                return Err(());
            }
        };
        let deadline = match self.effective_response_deadline(&permit, previous_timeout) {
            Ok(deadline) => deadline,
            Err(()) => {
                let _ = self.process.abandon_response(permit);
                return Err(());
            }
        };
        let frame_len: u32 = match payload.len().try_into() {
            Ok(len) => len,
            Err(_) => {
                let _ = self.process.abandon_response(permit);
                return Err(());
            }
        };
        if write_frame_restoring_timeout(
            stream,
            payload,
            frame_len,
            || self.now_ms(),
            deadline,
            previous_timeout,
        )
        .is_err()
        {
            let _ = self.process.abandon_response(permit);
            return Err(());
        }
        self.process
            .complete_response(permit, self.now_ms())
            .map_err(|_| ())
    }

    pub(crate) fn send_udp_response(
        &mut self,
        socket: &UdpSocket,
        payload: &[u8],
        peer: SocketAddr,
        permit: PreauthResponsePermit,
    ) -> Result<(), ()> {
        let previous_timeout = match socket.write_timeout() {
            Ok(timeout) => timeout,
            Err(_) => {
                let _ = self.process.abandon_response(permit);
                return Err(());
            }
        };
        let deadline = match self.effective_response_deadline(&permit, previous_timeout) {
            Ok(deadline) => deadline,
            Err(()) => {
                let _ = self.process.abandon_response(permit);
                return Err(());
            }
        };
        let budget = match remaining_budget(self.now_ms(), deadline) {
            Ok(budget) => budget,
            Err(_) => {
                let _ = self.process.abandon_response(permit);
                return Err(());
            }
        };
        if socket.set_write_timeout(Some(budget)).is_err() {
            let _ = self.process.abandon_response(permit);
            return Err(());
        }
        let sent = socket.send_to(payload, peer);
        if socket.set_write_timeout(previous_timeout).is_err() {
            let _ = self.process.abandon_response(permit);
            return Err(());
        }
        match sent {
            Ok(sent) if sent == payload.len() => self
                .process
                .complete_response(permit, self.now_ms())
                .map_err(|_| ()),
            _ => {
                let _ = self.process.abandon_response(permit);
                Err(())
            }
        }
    }

    pub(crate) fn enqueue(&mut self, ticket: &mut AdmissionTicket) -> Result<QueueReservation, ()> {
        let permit = self
            .process
            .enqueue(ticket.id, self.now_ms())
            .map_err(|_| ())?;
        Ok(QueueReservation {
            permit: Some(permit),
        })
    }

    pub(crate) fn dequeue(&mut self, reservation: &mut QueueReservation) -> Result<(), ()> {
        let permit = reservation.permit.take().ok_or(())?;
        self.process.dequeue(permit).map_err(|_| ())
    }

    pub(crate) fn release(&mut self, ticket: AdmissionTicket) {
        let _ = self.process.release(ticket.id);
    }
}

fn source_key(carrier: CarrierKind, peer: SocketAddr) -> Vec<u8> {
    let mut key = Vec::with_capacity(20);
    key.push(match carrier {
        CarrierKind::Tcp => 1,
        CarrierKind::Udp => 2,
    });
    match peer.ip() {
        std::net::IpAddr::V4(ip) => {
            key.push(4);
            key.extend_from_slice(&ip.octets());
        }
        std::net::IpAddr::V6(ip) => {
            key.push(6);
            key.extend_from_slice(&ip.octets());
        }
    }
    key.extend_from_slice(&peer.port().to_be_bytes());
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_projection_is_family_and_port_bound_without_text() {
        let a: SocketAddr = "127.0.0.1:40080".parse().unwrap();
        let b: SocketAddr = "127.0.0.1:40081".parse().unwrap();
        let v6: SocketAddr = "[::1]:40080".parse().unwrap();
        assert_ne!(
            source_key(CarrierKind::Tcp, a),
            source_key(CarrierKind::Tcp, b)
        );
        assert_ne!(
            source_key(CarrierKind::Tcp, a),
            source_key(CarrierKind::Tcp, v6)
        );
        assert_ne!(
            source_key(CarrierKind::Tcp, a),
            source_key(CarrierKind::Udp, a)
        );
        assert_eq!(source_key(CarrierKind::Tcp, a).len(), 8);
        assert_eq!(source_key(CarrierKind::Udp, v6).len(), 20);
    }

    #[test]
    fn expired_ticket_invalidates_application_queue_owner() {
        let mut admission = ListenerAdmission::new();
        let peer: SocketAddr = "127.0.0.1:40080".parse().unwrap();
        let mut ticket = admission.admit_carrier(CarrierKind::Tcp, peer).unwrap();
        let mut queue = admission.enqueue(&mut ticket).unwrap();
        let expired = admission.process.expire_states(5000).unwrap();
        assert!(ticket.was_expired(&expired));
        queue.invalidate_after_process_expiry();
        assert!(admission.dequeue(&mut queue).is_err());
        admission.release(ticket);
        assert_eq!(
            (admission.process.live_states(), admission.process.queued()),
            (0, 0)
        );
    }

    #[test]
    fn ordinary_expiry_invalidates_pending_owner_without_stopping_controller() {
        let mut admission = ListenerAdmission::new();
        let first_peer: SocketAddr = "127.0.0.1:40080".parse().unwrap();
        let next_peer: SocketAddr = "127.0.0.1:40081".parse().unwrap();
        let mut ticket = admission.admit(first_peer).unwrap();
        let mut queue = admission.enqueue(&mut ticket).unwrap();
        let expired = admission.process.expire_states(1_000).unwrap();
        assert!(ticket.was_expired(&expired));
        queue.invalidate_after_process_expiry();
        assert!(admission.dequeue(&mut queue).is_err());
        admission.release(ticket);
        let next = admission.admit(next_peer).unwrap();
        admission.release(next);
        assert_eq!(
            (admission.process.live_states(), admission.process.queued()),
            (0, 0)
        );
    }

    #[test]
    fn framed_response_uses_one_absolute_deadline_across_partial_writes() {
        struct PartialWriter {
            bytes: Vec<u8>,
            chunk: usize,
        }
        impl BoundedWrite for PartialWriter {
            fn write_with_budget(&mut self, bytes: &[u8], _budget: Duration) -> io::Result<usize> {
                let count = bytes.len().min(self.chunk);
                self.bytes.extend_from_slice(&bytes[..count]);
                Ok(count)
            }
            fn flush_with_budget(&mut self, _budget: Duration) -> io::Result<()> {
                Ok(())
            }
            fn restore_write_timeout(&mut self, _timeout: Option<Duration>) -> io::Result<()> {
                Ok(())
            }
        }
        let ticks = [0, 10, 20, 30, 99];
        let mut index = 0;
        let mut writer = PartialWriter {
            bytes: Vec::new(),
            chunk: 2,
        };
        write_frame_until(
            &mut writer,
            b"abcd",
            4,
            || {
                let tick = ticks[index.min(ticks.len() - 1)];
                index += 1;
                tick
            },
            100,
        )
        .unwrap();
        assert_eq!(writer.bytes, [0, 0, 0, 4, b'a', b'b', b'c', b'd']);

        let ticks = [0, 10, 20, 100];
        let mut index = 0;
        let mut writer = PartialWriter {
            bytes: Vec::new(),
            chunk: 2,
        };
        assert_eq!(
            write_frame_until(
                &mut writer,
                b"abcd",
                4,
                || {
                    let tick = ticks[index.min(ticks.len() - 1)];
                    index += 1;
                    tick
                },
                100
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::TimedOut
        );
        assert_ne!(writer.bytes, [0, 0, 0, 4, b'a', b'b', b'c', b'd']);
    }

    #[test]
    fn cached_and_nonmatching_inputs_share_one_source_owned_packet_ceiling() {
        let mut admission = ListenerAdmission::new();
        let peer: SocketAddr = "127.0.0.1:40080".parse().unwrap();
        let mut ticket = admission.admit_carrier(CarrierKind::Udp, peer).unwrap();

        // One cached first-Noise retry is input-charged once, then its exact
        // response is charged and intentionally suppressed.
        admission.charge_input(&mut ticket, 64, 16).unwrap();
        let permit = admission.charge_response(&mut ticket, 64).unwrap();
        admission.suppress_charged_response(permit).unwrap();

        // D082: the UDP carrier profile allows 12 input packets per ticket.
        // Eleven non-matching post-Noise datagrams consume the same retained
        // owner's remaining input budget before classification; the 13th
        // input packet (1 cached + 11 non-matching + 1) is refused.
        for _ in 0..11 {
            admission.charge_input(&mut ticket, 64, 16).unwrap();
        }
        assert!(admission.charge_input(&mut ticket, 1, 1).is_err());
        assert!(admission.charge_response(&mut ticket, 1).is_err());
        admission.release(ticket);
        assert_eq!(admission.process.live_states(), 0);
    }

    #[test]
    fn response_deadline_preserves_an_earlier_socket_timeout() {
        let mut admission = ListenerAdmission::new();
        let peer: SocketAddr = "127.0.0.1:40080".parse().unwrap();
        let mut ticket = admission.admit(peer).unwrap();
        admission.charge_input(&mut ticket, 64, 16).unwrap();
        let permit = admission.charge_response(&mut ticket, 8).unwrap();
        let now = admission.now_ms();
        let deadline = admission
            .effective_response_deadline(&permit, Some(Duration::from_millis(20)))
            .unwrap();
        assert!(deadline <= now + 20);
        admission.process.abandon_response(permit).unwrap();
        admission.release(ticket);
    }

    #[test]
    fn framed_response_restores_timeout_after_write_error() {
        struct FailingWriter {
            restored: bool,
        }
        impl BoundedWrite for FailingWriter {
            fn write_with_budget(&mut self, _bytes: &[u8], _budget: Duration) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "injected"))
            }
            fn flush_with_budget(&mut self, _budget: Duration) -> io::Result<()> {
                unreachable!()
            }
            fn restore_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
                assert_eq!(timeout, Some(Duration::from_secs(2)));
                self.restored = true;
                Ok(())
            }
        }
        let mut writer = FailingWriter { restored: false };
        assert_eq!(
            write_frame_restoring_timeout(
                &mut writer,
                b"test",
                4,
                || 0,
                100,
                Some(Duration::from_secs(2)),
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::BrokenPipe
        );
        assert!(writer.restored);
    }

    #[test]
    fn response_send_restores_socket_write_timeouts() {
        let mut admission = ListenerAdmission::new();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || TcpStream::connect(address).unwrap());
        let (mut server, remote) = listener.accept().unwrap();
        let _client = client.join().unwrap();
        let previous = Some(Duration::from_secs(2));
        server.set_write_timeout(previous).unwrap();
        let mut ticket = admission.admit(remote).unwrap();
        admission.charge_input(&mut ticket, 64, 16).unwrap();
        let permit = admission.charge_response(&mut ticket, 8).unwrap();
        admission
            .send_tcp_response(&mut server, b"test", permit)
            .unwrap();
        assert_eq!(server.write_timeout().unwrap(), previous);

        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        udp.set_write_timeout(previous).unwrap();
        let mut ticket = admission.admit(receiver.local_addr().unwrap()).unwrap();
        admission.charge_input(&mut ticket, 64, 16).unwrap();
        let permit = admission.charge_response(&mut ticket, 4).unwrap();
        admission
            .send_udp_response(&udp, b"test", receiver.local_addr().unwrap(), permit)
            .unwrap();
        assert_eq!(udp.write_timeout().unwrap(), previous);
    }

    #[test]
    fn inner_budget_rejection_terminalizes_outer_ticket() {
        let mut admission = ListenerAdmission::new();
        let peer: SocketAddr = "127.0.0.1:40080".parse().unwrap();
        let mut input = admission.admit_carrier(CarrierKind::Tcp, peer).unwrap();
        assert!(admission.charge_input(&mut input, usize::MAX, 1).is_err());
        assert!(admission.charge_input(&mut input, 1, 1).is_err());
        assert!(admission.enqueue(&mut input).is_err());
        assert!(admission.charge_response(&mut input, 1).is_err());
        admission.release(input);

        let mut response = admission.admit_carrier(CarrierKind::Tcp, peer).unwrap();
        admission.charge_input(&mut response, 1, 1).unwrap();
        assert!(admission.charge_response(&mut response, 4).is_err());
        assert!(admission.charge_input(&mut response, 1, 1).is_err());
        assert!(admission.enqueue(&mut response).is_err());
        admission.release(response);
    }

    #[test]
    fn staged_outer_rejection_terminalizes_inner_and_ticket() {
        let mut admission = ListenerAdmission::new();
        let peer: SocketAddr = "127.0.0.1:40081".parse().unwrap();
        let mut ticket = admission.admit_carrier(CarrierKind::Tcp, peer).unwrap();
        assert!(
            admission
                .begin_tcp_input_record(&mut ticket, 8192, 4097)
                .is_err()
        );
        assert!(admission.charge_input(&mut ticket, 1, 1).is_err());
        assert!(admission.charge_response(&mut ticket, 1).is_err());
        assert!(admission.enqueue(&mut ticket).is_err());
        admission.release(ticket);
    }

    #[test]
    fn response_requires_charged_input_and_release_reopens_source() {
        let mut admission = ListenerAdmission::new();
        let peer: SocketAddr = "127.0.0.1:40080".parse().unwrap();
        let mut rejected = admission.admit(peer).unwrap();
        assert!(admission.charge_response(&mut rejected, 1).is_err());
        assert!(admission.charge_input(&mut rejected, 64, 16).is_err());
        admission.release(rejected);

        let mut ticket = admission.admit_carrier(CarrierKind::Tcp, peer).unwrap();
        admission.charge_input(&mut ticket, 64, 16).unwrap();
        let permit = admission.charge_response(&mut ticket, 64).unwrap();
        admission
            .process
            .complete_response(permit, admission.now_ms())
            .unwrap();
        admission.release(ticket);
        assert!(admission.admit(peer).is_ok());
    }

    #[test]
    fn adversarial_same_source_reservations_are_bounded_and_redacted() {
        let mut admission = ListenerAdmission::new();
        let peer: SocketAddr = "198.51.100.7:40100".parse().unwrap();
        let mut tickets = Vec::new();
        for _ in 0..8 {
            tickets.push(admission.admit_carrier(CarrierKind::Udp, peer).unwrap());
        }
        assert!(admission.admit_carrier(CarrierKind::Udp, peer).is_err());
        assert_eq!(admission.process.live_states(), 8);
        let debug = format!("{:?}", admission.process);
        assert_eq!(
            debug,
            "ProcessPreauthAdmission { live_states: 8, source_count: 1, memory_bytes: 131072, queued: 0, window_input_bytes: 0, window_input_packets: 0, window_work_units: 0, window_response_bytes: 0, window_response_packets: 0 }"
        );
        assert!(!debug.contains("[198, 51, 100, 7]"));
        for ticket in tickets {
            admission.release(ticket);
        }
        assert_eq!(admission.process.live_states(), 0);
        assert_eq!(admission.process.memory_bytes(), 0);
    }

    #[test]
    fn adversarial_input_budget_rejects_before_parse_and_reopens_source() {
        let mut admission = ListenerAdmission::new();
        let peer: SocketAddr = "127.0.0.1:40101".parse().unwrap();
        let mut ticket = admission.admit_carrier(CarrierKind::Udp, peer).unwrap();
        for _ in 0..12 {
            admission.charge_input(&mut ticket, 64, 64).unwrap();
        }
        assert!(admission.charge_input(&mut ticket, 64, 64).is_err());
        assert!(admission.charge_response(&mut ticket, 1).is_err());
        admission.release(ticket);
        let next = admission.admit_carrier(CarrierKind::Udp, peer).unwrap();
        admission.release(next);
        assert_eq!(admission.process.live_states(), 0);
    }

    #[test]
    fn source_key_pins_family_carrier_and_port_bytes_exactly() {
        let v4: SocketAddr = "127.0.0.1:40080".parse().unwrap();
        let v6: SocketAddr = "[::1]:40080".parse().unwrap();
        // carrier tag | family tag | address octets | big-endian port
        assert_eq!(
            source_key(CarrierKind::Tcp, v4),
            vec![1, 4, 127, 0, 0, 1, 0x9c, 0x90]
        );
        assert_eq!(
            source_key(CarrierKind::Udp, v4),
            vec![2, 4, 127, 0, 0, 1, 0x9c, 0x90]
        );
        let mut v6_tcp = vec![1u8, 6];
        v6_tcp.extend_from_slice(&[0u8; 15]);
        v6_tcp.push(1);
        v6_tcp.extend_from_slice(&[0x9c, 0x90]);
        assert_eq!(source_key(CarrierKind::Tcp, v6), v6_tcp);
        let mut v6_udp = v6_tcp.clone();
        v6_udp[0] = 2;
        assert_eq!(source_key(CarrierKind::Udp, v6), v6_udp);
    }

    #[test]
    fn deadline_budget_is_exact_millis_remaining() {
        #[derive(Default)]
        struct RecordingWriter {
            budgets: Vec<Duration>,
            bytes: Vec<u8>,
        }
        impl BoundedWrite for RecordingWriter {
            fn write_with_budget(&mut self, bytes: &[u8], budget: Duration) -> io::Result<usize> {
                self.budgets.push(budget);
                self.bytes.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush_with_budget(&mut self, budget: Duration) -> io::Result<()> {
                self.budgets.push(budget);
                Ok(())
            }
            fn restore_write_timeout(&mut self, _timeout: Option<Duration>) -> io::Result<()> {
                Ok(())
            }
        }
        // A fixed clock 10ms into a deadline at 110 gives every write and the
        // flush exactly 100ms of remaining budget.
        let mut fixed = RecordingWriter::default();
        write_frame_until(&mut fixed, b"ab", 2, || 10, 110).unwrap();
        assert_eq!(fixed.bytes, [0, 0, 0, 2, b'a', b'b']);
        assert!(!fixed.budgets.is_empty());
        assert!(
            fixed
                .budgets
                .iter()
                .all(|b| *b == Duration::from_millis(100))
        );
        // An advancing clock must shrink the budget by the elapsed amount, not
        // hand out the same full deadline again.
        let ticks = [10u64, 40, 70];
        let mut index = 0;
        let mut advancing = RecordingWriter::default();
        write_frame_until(
            &mut advancing,
            b"ab",
            2,
            || {
                let tick = ticks[index.min(ticks.len() - 1)];
                index += 1;
                tick
            },
            110,
        )
        .unwrap();
        assert_eq!(
            advancing.budgets,
            vec![
                Duration::from_millis(100),
                Duration::from_millis(70),
                Duration::from_millis(40),
            ]
        );
    }

    #[test]
    fn a_stalled_writer_fails_as_write_zero_before_the_deadline() {
        struct StalledWriter;
        impl BoundedWrite for StalledWriter {
            fn write_with_budget(&mut self, _bytes: &[u8], _budget: Duration) -> io::Result<usize> {
                Ok(0)
            }
            fn flush_with_budget(&mut self, _budget: Duration) -> io::Result<()> {
                Ok(())
            }
            fn restore_write_timeout(&mut self, _timeout: Option<Duration>) -> io::Result<()> {
                Ok(())
            }
        }
        // A writer that accepts nothing must be reported as a stalled write,
        // never as a silent success and never as a deadline expiry.
        let mut ticks = 0u64;
        let error = write_frame_until(
            &mut StalledWriter,
            b"ab",
            2,
            || {
                ticks += 50;
                ticks
            },
            100,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    }

    #[test]
    fn an_interrupted_write_is_retried_rather_than_failing() {
        struct InterruptOnce {
            calls: usize,
            bytes: Vec<u8>,
        }
        impl BoundedWrite for InterruptOnce {
            fn write_with_budget(&mut self, bytes: &[u8], _budget: Duration) -> io::Result<usize> {
                self.calls += 1;
                if self.calls == 1 {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "injected"));
                }
                self.bytes.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush_with_budget(&mut self, _budget: Duration) -> io::Result<()> {
                Ok(())
            }
            fn restore_write_timeout(&mut self, _timeout: Option<Duration>) -> io::Result<()> {
                Ok(())
            }
        }
        let mut writer = InterruptOnce {
            calls: 0,
            bytes: Vec::new(),
        };
        write_frame_until(&mut writer, b"ab", 2, || 0, 100).unwrap();
        assert_eq!(writer.bytes, [0, 0, 0, 2, b'a', b'b']);
        assert_eq!(writer.calls, 3, "the interrupted write is retried once");
    }

    #[test]
    fn flush_happens_once_and_observes_the_deadline() {
        struct CountingWriter {
            flushes: usize,
            bytes: Vec<u8>,
        }
        impl BoundedWrite for CountingWriter {
            fn write_with_budget(&mut self, bytes: &[u8], _budget: Duration) -> io::Result<usize> {
                self.bytes.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush_with_budget(&mut self, _budget: Duration) -> io::Result<()> {
                self.flushes += 1;
                Ok(())
            }
            fn restore_write_timeout(&mut self, _timeout: Option<Duration>) -> io::Result<()> {
                Ok(())
            }
        }
        let mut ok = CountingWriter {
            flushes: 0,
            bytes: Vec::new(),
        };
        write_frame_until(&mut ok, b"ab", 2, || 0, 100).unwrap();
        assert_eq!(ok.bytes, [0, 0, 0, 2, b'a', b'b']);
        assert_eq!(ok.flushes, 1, "the frame is flushed exactly once");
        // The clock reaches the deadline exactly at flush time: the frame must
        // fail as timed out and the partial frame must not be flushed.
        let ticks = [0u64, 0, 100];
        let mut index = 0;
        let mut late = CountingWriter {
            flushes: 0,
            bytes: Vec::new(),
        };
        assert_eq!(
            write_frame_until(
                &mut late,
                b"ab",
                2,
                || {
                    let tick = ticks[index.min(ticks.len() - 1)];
                    index += 1;
                    tick
                },
                100
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(late.flushes, 0, "an expired frame is never flushed");
    }

    #[test]
    fn response_deadline_uses_the_permit_deadline_without_a_socket_timeout() {
        let mut admission = ListenerAdmission::new();
        let peer: SocketAddr = "127.0.0.1:40090".parse().unwrap();
        let mut ticket = admission.admit(peer).unwrap();
        admission.charge_input(&mut ticket, 64, 16).unwrap();
        let permit = admission.charge_response(&mut ticket, 8).unwrap();
        let permit_deadline = permit.deadline_ms();
        // With no pre-existing socket timeout there is nothing earlier to
        // preserve: the permit's own deadline is the response deadline.
        assert_eq!(
            admission
                .effective_response_deadline(&permit, None)
                .unwrap(),
            permit_deadline
        );
        assert!(permit_deadline > 0);
        admission.process.abandon_response(permit).unwrap();
        admission.release(ticket);
    }

    #[test]
    fn abandoning_a_staged_input_record_rejects_the_ticket() {
        let mut admission = ListenerAdmission::new();
        let peer: SocketAddr = "127.0.0.1:40091".parse().unwrap();
        let mut ticket = admission.admit(peer).unwrap();
        let mut reservation = admission.begin_tcp_input_record(&mut ticket, 8, 0).unwrap();
        reservation.abandon(&mut admission, &mut ticket);
        // The abandoned record terminalizes the outer ticket, so no later
        // application work can be admitted for it.
        assert!(admission.enqueue(&mut ticket).is_err());
        assert!(admission.charge_response(&mut ticket, 1).is_err());
        admission.release(ticket);
        assert_eq!(admission.process.live_states(), 0);
    }

    #[test]
    fn an_elapsed_response_permit_is_rejected_before_use() {
        let mut admission = ListenerAdmission::new();
        let peer: SocketAddr = "127.0.0.1:40092".parse().unwrap();
        let mut ticket = admission.admit(peer).unwrap();
        admission.charge_input(&mut ticket, 64, 16).unwrap();
        let permit = admission.charge_response(&mut ticket, 8).unwrap();
        let charged_at = admission.now_ms();
        // The permit carries a short, bounded send deadline of its own; while it
        // is still in the future the permit resolves to a usable deadline.
        let budget_ms = permit.deadline_ms().saturating_sub(charged_at);
        assert!(budget_ms > 0 && budget_ms <= 1_000, "bounded send budget");
        assert!(admission.effective_response_deadline(&permit, None).is_ok());
        // Once the permit's own deadline has passed it must be refused rather
        // than resolved to a deadline that is already in the past.
        std::thread::sleep(Duration::from_millis(budget_ms + 100));
        assert!(
            admission
                .effective_response_deadline(&permit, None)
                .is_err(),
            "an elapsed permit deadline must not resolve to a usable deadline"
        );
        let _ = admission.process.abandon_response(permit);
        admission.release(ticket);
    }

    /// D082: UDP admits its per-carrier retry profile (12 in / 12 out), TCP
    /// keeps the 4 / 4 default; the test-only idle seam is bounded to the UDP
    /// lifetime ceiling (1..=5000) and defaults to off.
    #[test]
    fn udp_carrier_profile_packet_ceilings_and_tcp_default() {
        let mut admission = ListenerAdmission::new();
        let udp_peer: SocketAddr = "127.0.0.1:40092".parse().unwrap();
        let tcp_peer: SocketAddr = "127.0.0.1:40093".parse().unwrap();
        let mut udp_ticket = admission.admit_carrier(CarrierKind::Udp, udp_peer).unwrap();
        for _ in 0..12 {
            admission.charge_input(&mut udp_ticket, 6, 6).unwrap();
            let permit = admission.charge_response(&mut udp_ticket, 6).unwrap();
            admission.suppress_charged_response(permit).unwrap();
        }
        // 13th input and 13th response are refused (boundary: 12 accepted).
        assert!(admission.charge_input(&mut udp_ticket, 6, 6).is_err());
        admission.release(udp_ticket);

        let mut tcp_ticket = admission.admit_carrier(CarrierKind::Tcp, tcp_peer).unwrap();
        for _ in 0..4 {
            admission.charge_input(&mut tcp_ticket, 6, 6).unwrap();
            let permit = admission.charge_response(&mut tcp_ticket, 6).unwrap();
            admission.suppress_charged_response(permit).unwrap();
        }
        assert!(admission.charge_input(&mut tcp_ticket, 6, 6).is_err());
        admission.release(tcp_ticket);

        // Input and response packet ceilings are independent boundary checks:
        // 12 accepted inputs, then 12 accepted responses, and the 13th of
        // either kind is refused.
        let mut response_ticket = admission
            .admit_carrier(CarrierKind::Udp, "127.0.0.1:40094".parse().unwrap())
            .unwrap();
        for _ in 0..12 {
            admission.charge_input(&mut response_ticket, 6, 6).unwrap();
        }
        for _ in 0..12 {
            let permit = admission.charge_response(&mut response_ticket, 6).unwrap();
            admission.suppress_charged_response(permit).unwrap();
        }
        assert!(admission.charge_response(&mut response_ticket, 6).is_err());
        admission.release(response_ticket);

        // The idle override seam is test-only and bounded 1..=5000 ms.
        assert!(admission.set_udp_idle_timeout_ms(0).is_err());
        assert!(admission.set_udp_idle_timeout_ms(5_001).is_err());
        assert!(admission.set_udp_idle_timeout_ms(1_000).is_ok());
        assert_eq!(admission.udp_profile().idle_timeout_ms, 1_000);
    }

    #[test]
    fn udp_same_source_replay_is_charged_and_terminalized_after_twelve() {
        // D082 same-source replay is never free: a byte-identical hello (or a
        // cached Noise-first retry) is charged one input and one response each
        // arrival; the 13th replay is refused, the ticket is terminal, and no
        // further response is granted.
        let mut admission = ListenerAdmission::new();
        let peer: SocketAddr = "127.0.0.1:40095".parse().unwrap();
        let mut ticket = admission.admit_carrier(CarrierKind::Udp, peer).unwrap();
        for _ in 0..12 {
            admission.charge_input(&mut ticket, 24, 64).unwrap();
            let permit = admission.charge_response(&mut ticket, 16).unwrap();
            admission.suppress_charged_response(permit).unwrap();
        }
        // 13th replay: input refused (ticket terminal), then no response and
        // no later input can be admitted on the same ticket.
        assert!(admission.charge_input(&mut ticket, 24, 64).is_err());
        assert!(admission.charge_response(&mut ticket, 16).is_err());
        assert!(admission.charge_input(&mut ticket, 24, 64).is_err());
        admission.release(ticket);
        assert_eq!(admission.process.live_states(), 0);

        // A TCP ticket from the same address is still the 4/4 default.
        let mut tcp = admission.admit_carrier(CarrierKind::Tcp, peer).unwrap();
        for _ in 0..4 {
            admission.charge_input(&mut tcp, 24, 64).unwrap();
            let permit = admission.charge_response(&mut tcp, 16).unwrap();
            admission.suppress_charged_response(permit).unwrap();
        }
        assert!(admission.charge_input(&mut tcp, 24, 64).is_err());
        admission.release(tcp);
        assert_eq!(admission.process.live_states(), 0);
    }
}
