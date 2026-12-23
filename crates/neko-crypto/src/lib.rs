//! Bounded cryptographic/session primitives for local research.
//!
//! This crate deliberately exposes no listener, runtime, key loading, or
//! production configuration.  It provides the small fail-closed state pieces
//! that a future Noise session must compose.

use snow::params::NoiseParams;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_PREAUTH_CONTROLLER_ID: AtomicU64 = AtomicU64::new(1);

pub const MAX_REPLAY_WINDOW: u64 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    NonceExhausted,
    Replay,
    TooOld,
    InvalidWindow,
}

/// Direction-local monotonically increasing nonce counter. Counter exhaustion
/// is terminal: it never wraps and never returns a reused nonce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NonceManager {
    next: u64,
    exhausted: bool,
}
impl NonceManager {
    pub const fn new(start: u64) -> Self {
        Self {
            next: start,
            exhausted: false,
        }
    }
    pub const fn next_value(&self) -> u64 {
        self.next
    }
    pub const fn is_exhausted(&self) -> bool {
        self.exhausted
    }
    pub fn next_nonce(&mut self) -> Result<u64, CryptoError> {
        if self.exhausted {
            return Err(CryptoError::NonceExhausted);
        }
        let value = self.next;
        match self.next.checked_add(1) {
            Some(next) => self.next = next,
            None => self.exhausted = true,
        }
        Ok(value)
    }
}

/// Bounded sliding replay window. Authentication must be performed by the
/// caller before `accept`; this type only tracks authenticated sequence IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayWindow {
    width: u64,
    highest: Option<u64>,
    seen: u64,
}
impl ReplayWindow {
    pub fn new(width: u64) -> Result<Self, CryptoError> {
        if width == 0 || width > MAX_REPLAY_WINDOW {
            return Err(CryptoError::InvalidWindow);
        }
        Ok(Self {
            width,
            highest: None,
            seen: 0,
        })
    }
    pub const fn highest(&self) -> Option<u64> {
        self.highest
    }
    pub fn accept(&mut self, sequence: u64) -> Result<(), CryptoError> {
        let Some(highest) = self.highest else {
            self.highest = Some(sequence);
            self.seen = 1;
            return Ok(());
        };
        if sequence > highest {
            let shift = sequence - highest;
            self.seen = if shift >= self.width {
                1
            } else {
                (self.seen << shift) | 1
            };
            self.highest = Some(sequence);
            return Ok(());
        }
        let distance = highest - sequence;
        if distance >= self.width {
            return Err(CryptoError::TooOld);
        }
        let bit = 1u64 << distance;
        if self.seen & bit != 0 {
            return Err(CryptoError::Replay);
        }
        self.seen |= bit;
        Ok(())
    }
}

/// The only handshake pattern admitted by this research boundary.
pub fn noise_ik_params() -> NoiseParams {
    "Noise_IK_25519_ChaChaPoly_SHA256"
        .parse()
        .expect("constant Noise params")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_is_direction_local_and_fails_closed_at_wrap() {
        let mut n = NonceManager::new(u64::MAX - 1);
        assert_eq!(n.next_nonce(), Ok(u64::MAX - 1));
        assert_eq!(n.next_nonce(), Ok(u64::MAX));
        assert_eq!(n.next_nonce(), Err(CryptoError::NonceExhausted));
        assert_eq!(n.next_nonce(), Err(CryptoError::NonceExhausted));
        assert!(n.is_exhausted());
    }

    #[test]
    fn replay_window_rejects_duplicates_and_old_values() {
        let mut w = ReplayWindow::new(4).unwrap();
        assert_eq!(w.accept(10), Ok(()));
        assert_eq!(w.accept(10), Err(CryptoError::Replay));
        assert_eq!(w.accept(9), Ok(()));
        assert_eq!(w.accept(9), Err(CryptoError::Replay));
        assert_eq!(w.accept(5), Err(CryptoError::TooOld));
        assert_eq!(w.accept(14), Ok(()));
        assert_eq!(w.accept(10), Err(CryptoError::TooOld));
    }

    #[test]
    fn replay_window_shift_discards_only_outside_window() {
        let mut w = ReplayWindow::new(4).unwrap();
        w.accept(1).unwrap();
        w.accept(2).unwrap();
        w.accept(5).unwrap();
        assert_eq!(w.accept(4), Ok(()));
        assert_eq!(w.accept(1), Err(CryptoError::TooOld));
    }

    #[test]
    fn invalid_replay_windows_are_rejected() {
        assert_eq!(ReplayWindow::new(0), Err(CryptoError::InvalidWindow));
        assert_eq!(
            ReplayWindow::new(MAX_REPLAY_WINDOW + 1),
            Err(CryptoError::InvalidWindow)
        );
        assert_eq!(noise_ik_params().name, "Noise_IK_25519_ChaChaPoly_SHA256");
    }
}

pub const MAX_HANDSHAKE_MESSAGE: usize = 1024;
pub const MAX_RECORD_PLAINTEXT: usize = 4096;
/// D069 R2 batch packing domain: u32 count + N×(u32 len + record). The
/// binding constraint is snow's Noise transport MAXMSGLEN (65535): the
/// sealed inner = record context (26B) + staged body must fit one AEAD
/// message, so the body budget is 65535 − 26. The count cap (64, aligned
/// with `DEFAULT_MAX_FRAMES_PER_PACKET`) stands; the byte cap is the real
/// transport bound. At 1170B bulk records the effective ceiling is ~54
/// records per batch. Distinct from the single-record `MAX_RECORD_PLAINTEXT`
/// domain, which stays untouched.
pub const MAX_BATCH_PLAINTEXT: usize = 65535 - RECORD_CONTEXT_LEN;
pub const MAX_UNRELIABLE_DATAGRAM: usize = 1200;
pub const RECORD_CONTEXT_LEN: usize = 26;
/// Fixed bytes a sealed record adds to its plaintext: sequence 8, record
/// context, AEAD tag 16.
pub const RECORD_SEAL_OVERHEAD: usize = 8 + RECORD_CONTEXT_LEN + 16;
/// D067 opt-in PLPMTUD exception to D031 (experimental, not release policy):
/// the largest IP packet a probe may form. This is the administrator-approved
/// experimental `max_mtu`; every probe bound below is derived from it.
pub const PLPMTUD_MAX_MTU: usize = 1500;

/// Address family of the probe socket, which fixes the IP + UDP header bytes
/// subtracted from [`PLPMTUD_MAX_MTU`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeFamily {
    V4,
    V6,
}
impl ProbeFamily {
    pub const fn ip_udp_header_bytes(self) -> usize {
        match self {
            Self::V4 => 20 + 8,
            Self::V6 => 40 + 8,
        }
    }
    /// Largest probe plaintext for this family: 1422 (IPv4) / 1402 (IPv6).
    pub const fn max_probe_plaintext(self) -> usize {
        PLPMTUD_MAX_MTU - self.ip_udp_header_bytes() - RECORD_SEAL_OVERHEAD
    }
}

/// Byte layout of a `ProcessMessage::PmtuProbe` (neko-session kind 6). The
/// layout is repeated here because neko-crypto does not depend on
/// neko-session. A cross-crate test in neko-carrier pins that both agree.
/// Only a structurally valid probe may use the enlarged bound: magic "NK",
/// version 1, kind 6, a 24-byte header, then exactly `padding_len` zero bytes.
fn is_pmtu_probe_plaintext(plain: &[u8]) -> bool {
    const HEADER: usize = 24;
    if plain.len() < HEADER || plain[..4] != [b'N', b'K', 1, 6] {
        return false;
    }
    let padding_len = usize::from(u16::from_be_bytes([plain[22], plain[23]]));
    plain.len() == HEADER + padding_len && plain[HEADER..].iter().all(|b| *b == 0)
}
pub const MAX_KEY_PHASE: u8 = 1;
const PROLOGUE_PREFIX: &[u8] = b"nekomusume/noise-ik/v0\0";

/// External failures intentionally collapse to one non-sensitive class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionRejected;

/// Long-term local key material. Debug is deliberately not implemented.
pub struct LocalIdentity {
    private: Vec<u8>,
    public: Vec<u8>,
}
impl LocalIdentity {
    pub fn generate() -> Result<Self, SessionRejected> {
        let pair = snow::Builder::new(noise_ik_params())
            .generate_keypair()
            .map_err(|_| SessionRejected)?;
        Ok(Self {
            private: pair.private,
            public: pair.public,
        })
    }
    pub fn public_key(&self) -> &[u8] {
        &self.public
    }
    pub fn private_key(&self) -> &[u8] {
        &self.private
    }
    pub fn from_keypair(private: &[u8], public: &[u8]) -> Result<Self, SessionRejected> {
        if private.len() != 32 || public.len() != 32 {
            return Err(SessionRejected);
        }
        Ok(Self {
            private: private.to_vec(),
            public: public.to_vec(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustStatus {
    Active,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustRecord {
    pub version: u16,
    pub public_key: Vec<u8>,
    pub scope: Vec<u8>,
    pub status: TrustStatus,
}

/// Minimal fail-closed trust and authorization policy. Presence alone is not
/// enough: version, active status, exact identity and requested scope must all match.
#[derive(Debug, Clone, Default)]
pub struct TrustPolicy {
    records: Vec<TrustRecord>,
}
impl TrustPolicy {
    pub fn new(records: Vec<TrustRecord>) -> Self {
        Self { records }
    }
    pub fn authorize(&self, public_key: &[u8], scope: &[u8]) -> Result<(), SessionRejected> {
        self.records
            .iter()
            .any(|r| {
                r.version == 1
                    && r.status == TrustStatus::Active
                    && r.public_key == public_key
                    && r.scope == scope
            })
            .then_some(())
            .ok_or(SessionRejected)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordContext {
    pub delivery_epoch: u64,
    pub key_phase: u8,
    pub path_generation: u64,
    pub stream_id: u64,
    pub direction: u8,
}
impl RecordContext {
    fn encode(self) -> [u8; RECORD_CONTEXT_LEN] {
        let mut out = [0; RECORD_CONTEXT_LEN];
        out[0..8].copy_from_slice(&self.delivery_epoch.to_be_bytes());
        out[8] = self.key_phase;
        out[9..17].copy_from_slice(&self.path_generation.to_be_bytes());
        out[17..25].copy_from_slice(&self.stream_id.to_be_bytes());
        out[25] = self.direction;
        out
    }
}

fn prologue(application_domain: &[u8]) -> Result<Vec<u8>, SessionRejected> {
    if application_domain.is_empty() || application_domain.len() > 128 {
        return Err(SessionRejected);
    }
    let mut p = Vec::with_capacity(PROLOGUE_PREFIX.len() + application_domain.len());
    p.extend_from_slice(PROLOGUE_PREFIX);
    p.extend_from_slice(application_domain);
    Ok(p)
}
fn bound_prologue(application_domain: &[u8], binding: &[u8]) -> Result<Vec<u8>, SessionRejected> {
    if binding.len() > 256 {
        return Err(SessionRejected);
    }
    if binding.is_empty() {
        return prologue(application_domain);
    }
    if application_domain.is_empty() || application_domain.len() > 128 {
        return Err(SessionRejected);
    }
    let mut p =
        Vec::with_capacity(PROLOGUE_PREFIX.len() + 4 + application_domain.len() + binding.len());
    p.extend_from_slice(PROLOGUE_PREFIX);
    p.extend_from_slice(&(application_domain.len() as u16).to_be_bytes());
    p.extend_from_slice(application_domain);
    p.extend_from_slice(&(binding.len() as u16).to_be_bytes());
    p.extend_from_slice(binding);
    Ok(p)
}

pub struct InitiatorHandshake {
    /// D082: `Option` so `finish` can hand the handshake state over exactly
    /// once (as before), while `try_finish` can reject a non-matching
    /// datagram without consuming the initiator's handshake state.
    state: Option<snow::HandshakeState>,
    scope: Vec<u8>,
}
pub struct ResponderHandshake {
    state: snow::HandshakeState,
    policy: TrustPolicy,
}

impl InitiatorHandshake {
    pub fn new_with_prologue_binding(
        local: &LocalIdentity,
        responder_public: &[u8],
        scope: &[u8],
        application_domain: &[u8],
        binding: &[u8],
    ) -> Result<Self, SessionRejected> {
        if scope.is_empty() || scope.len() > 128 {
            return Err(SessionRejected);
        }
        let p = bound_prologue(application_domain, binding)?;
        let state = snow::Builder::new(noise_ik_params())
            .local_private_key(&local.private)
            .and_then(|b| b.remote_public_key(responder_public))
            .and_then(|b| b.prologue(&p))
            .and_then(snow::Builder::build_initiator)
            .map_err(|_| SessionRejected)?;
        Ok(Self {
            state: Some(state),
            scope: scope.to_vec(),
        })
    }
    pub fn new(
        local: &LocalIdentity,
        responder_public: &[u8],
        scope: &[u8],
        application_domain: &[u8],
    ) -> Result<Self, SessionRejected> {
        if scope.is_empty() || scope.len() > 128 {
            return Err(SessionRejected);
        }
        let p = prologue(application_domain)?;
        let state = snow::Builder::new(noise_ik_params())
            .local_private_key(&local.private)
            .and_then(|b| b.remote_public_key(responder_public))
            .and_then(|b| b.prologue(&p))
            .and_then(snow::Builder::build_initiator)
            .map_err(|_| SessionRejected)?;
        Ok(Self {
            state: Some(state),
            scope: scope.to_vec(),
        })
    }
    pub fn with_resume_binding(
        local: &LocalIdentity,
        responder_public: &[u8],
        scope: &[u8],
        application_domain: &[u8],
        binding: &ResumeBinding,
    ) -> Result<Self, SessionRejected> {
        if scope.is_empty() || scope.len() > 62 {
            return Err(SessionRejected);
        }
        let mut payload = Vec::with_capacity(1 + scope.len() + 65);
        payload.push(scope.len() as u8);
        payload.extend_from_slice(scope);
        payload.extend_from_slice(&binding.encode());
        let p = prologue(application_domain)?;
        let state = snow::Builder::new(noise_ik_params())
            .local_private_key(&local.private)
            .and_then(|b| b.remote_public_key(responder_public))
            .and_then(|b| b.prologue(&p))
            .and_then(snow::Builder::build_initiator)
            .map_err(|_| SessionRejected)?;
        Ok(Self {
            state: Some(state),
            scope: payload,
        })
    }
    pub fn with_resume_negotiation_binding(
        local: &LocalIdentity,
        responder_public: &[u8],
        scope: &[u8],
        application_domain: &[u8],
        binding: &ResumeBinding,
        negotiation_binding: &[u8],
    ) -> Result<Self, SessionRejected> {
        if negotiation_binding.is_empty()
            || negotiation_binding.len() > 256
            || scope.is_empty()
            || scope.len() > 60
        {
            return Err(SessionRejected);
        }
        let mut payload = Vec::with_capacity(1 + scope.len() + 65 + 2 + negotiation_binding.len());
        payload.push(scope.len() as u8);
        payload.extend_from_slice(scope);
        payload.extend_from_slice(&binding.encode());
        payload.extend_from_slice(&(negotiation_binding.len() as u16).to_be_bytes());
        payload.extend_from_slice(negotiation_binding);
        let p = bound_prologue(application_domain, negotiation_binding)?;
        let state = snow::Builder::new(noise_ik_params())
            .local_private_key(&local.private)
            .and_then(|b| b.remote_public_key(responder_public))
            .and_then(|b| b.prologue(&p))
            .and_then(snow::Builder::build_initiator)
            .map_err(|_| SessionRejected)?;
        Ok(Self {
            state: Some(state),
            scope: payload,
        })
    }
    pub fn first_message(&mut self) -> Result<Vec<u8>, SessionRejected> {
        let mut out = vec![0; MAX_HANDSHAKE_MESSAGE];
        let state = self.state.as_mut().ok_or(SessionRejected)?;
        let n = state
            .write_message(&self.scope, &mut out)
            .map_err(|_| SessionRejected)?;
        out.truncate(n);
        Ok(out)
    }
    pub fn finish(
        mut self,
        response: &[u8],
        context: RecordContext,
    ) -> Result<SecureSession, SessionRejected> {
        self.try_finish(response, context)
    }
    /// D082: finish that does not consume the initiator state on rejection.
    /// A received datagram that is not this handshake's Noise response (a
    /// late/retransmitted negotiation selection or any other non-response
    /// frame) fails `snow::HandshakeState::read_message`, and snow 0.10
    /// restores its symmetric-state checkpoint on that error
    /// (`snow-0.10.0/src/handshakestate.rs:336-351`, `read_message`), so the
    /// handshake state stays usable and the caller may keep waiting for the
    /// real response. On success the state is moved out exactly once, like
    /// `finish`.
    ///
    /// Scope: this retryability holds only at the Noise_IK message-2
    /// position of an initiator handshake. Each retry re-runs `E`/`EE`/`SE`
    /// from the restored symmetric-state checkpoint, and `mix_key` resets
    /// the cipher nonce, so the same msg2 can be processed again. A frame
    /// that `read_message` accepts but that does not finish the handshake
    /// has already advanced the state (pattern position, `my_turn`, cipher
    /// state) WITHOUT a restore and returns `Err(SessionRejected)`; the
    /// caller must not retry the state after that case. In Noise_IK msg2 is
    /// the single final (and only payload-bearing) handshake message, so a
    /// successful read means the handshake is finished and that case cannot
    /// arise here.
    pub fn try_finish(
        &mut self,
        response: &[u8],
        context: RecordContext,
    ) -> Result<SecureSession, SessionRejected> {
        let state = self.state.as_mut().ok_or(SessionRejected)?;
        let mut payload = [0; 1];
        let n = state
            .read_message(response, &mut payload)
            .map_err(|_| SessionRejected)?;
        if n != 0 || !state.is_handshake_finished() {
            return Err(SessionRejected);
        }
        let state = self.state.take().ok_or(SessionRejected)?;
        SecureSession::from_handshake(state, context)
    }
}

impl ResponderHandshake {
    pub fn new_with_prologue_binding(
        local: &LocalIdentity,
        policy: TrustPolicy,
        application_domain: &[u8],
        binding: &[u8],
    ) -> Result<Self, SessionRejected> {
        let p = bound_prologue(application_domain, binding)?;
        let state = snow::Builder::new(noise_ik_params())
            .local_private_key(&local.private)
            .and_then(|b| b.prologue(&p))
            .and_then(snow::Builder::build_responder)
            .map_err(|_| SessionRejected)?;
        Ok(Self { state, policy })
    }
    pub fn new(
        local: &LocalIdentity,
        policy: TrustPolicy,
        application_domain: &[u8],
    ) -> Result<Self, SessionRejected> {
        let p = prologue(application_domain)?;
        let state = snow::Builder::new(noise_ik_params())
            .local_private_key(&local.private)
            .and_then(|b| b.prologue(&p))
            .and_then(snow::Builder::build_responder)
            .map_err(|_| SessionRejected)?;
        Ok(Self { state, policy })
    }
    pub fn new_with_resume_negotiation_binding(
        local: &LocalIdentity,
        policy: TrustPolicy,
        application_domain: &[u8],
        negotiation_binding: &[u8],
    ) -> Result<Self, SessionRejected> {
        let p = bound_prologue(application_domain, negotiation_binding)?;
        let state = snow::Builder::new(noise_ik_params())
            .local_private_key(&local.private)
            .and_then(|b| b.prologue(&p))
            .and_then(snow::Builder::build_responder)
            .map_err(|_| SessionRejected)?;
        Ok(Self { state, policy })
    }
    pub fn receive_first_with_resume(
        mut self,
        message: &[u8],
        context: RecordContext,
    ) -> Result<(Vec<u8>, SecureSession, Vec<u8>, ResumeBinding), SessionRejected> {
        if message.len() > MAX_HANDSHAKE_MESSAGE {
            return Err(SessionRejected);
        }
        let mut payload = [0; 128];
        let n = self
            .state
            .read_message(message, &mut payload)
            .map_err(|_| SessionRejected)?;
        if n < 67 {
            return Err(SessionRejected);
        }
        let scope_len = payload[0] as usize;
        if scope_len == 0 || n < 1 + scope_len + 65 {
            return Err(SessionRejected);
        }
        let scope = payload[1..1 + scope_len].to_vec();
        let binding = ResumeBinding::decode(&payload[1 + scope_len..1 + scope_len + 65])?;
        if n > 1 + scope_len + 65 {
            let rest = &payload[1 + scope_len + 65..n];
            if rest.len() < 2 || u16::from_be_bytes([rest[0], rest[1]]) as usize != rest.len() - 2 {
                return Err(SessionRejected);
            }
        }

        let remote = self
            .state
            .get_remote_static()
            .ok_or(SessionRejected)?
            .to_vec();
        self.policy.authorize(&remote, &scope)?;
        let mut response = vec![0; MAX_HANDSHAKE_MESSAGE];
        let n = self
            .state
            .write_message(&[], &mut response)
            .map_err(|_| SessionRejected)?;
        response.truncate(n);
        let session = SecureSession::from_handshake(self.state, context)?;
        Ok((response, session, remote, binding))
    }
    pub fn receive_first(
        mut self,
        message: &[u8],
        context: RecordContext,
    ) -> Result<(Vec<u8>, SecureSession), SessionRejected> {
        if message.len() > MAX_HANDSHAKE_MESSAGE {
            return Err(SessionRejected);
        }
        let mut scope = [0; 128];
        let n = self
            .state
            .read_message(message, &mut scope)
            .map_err(|_| SessionRejected)?;
        let remote = self.state.get_remote_static().ok_or(SessionRejected)?;
        self.policy.authorize(remote, &scope[..n])?;
        let mut response = vec![0; MAX_HANDSHAKE_MESSAGE];
        let n = self
            .state
            .write_message(&[], &mut response)
            .map_err(|_| SessionRejected)?;
        response.truncate(n);
        let session = SecureSession::from_handshake(self.state, context)?;
        Ok((response, session))
    }
}

pub struct SecureSession {
    transport: snow::StatelessTransportState,
    send: NonceManager,
    replay: ReplayWindow,
    context: RecordContext,
}
impl SecureSession {
    fn from_handshake(
        state: snow::HandshakeState,
        context: RecordContext,
    ) -> Result<Self, SessionRejected> {
        Ok(Self {
            transport: state
                .into_stateless_transport_mode()
                .map_err(|_| SessionRejected)?,
            send: NonceManager::new(0),
            replay: ReplayWindow::new(MAX_REPLAY_WINDOW).map_err(|_| SessionRejected)?,
            context,
        })
    }
    pub fn seal_unreliable(&mut self, payload: &[u8]) -> Result<Vec<u8>, SessionRejected> {
        if payload.len() > MAX_UNRELIABLE_DATAGRAM {
            return Err(SessionRejected);
        }
        self.seal(payload)
    }
    pub fn open_unreliable(&mut self, record: &[u8]) -> Result<Vec<u8>, SessionRejected> {
        // Reject oversized datagrams before authentication/replay mutation. The
        // authenticated record has 8 bytes of sequence, context, payload and tag.
        if record.len() > 8 + RECORD_CONTEXT_LEN + MAX_UNRELIABLE_DATAGRAM + 16 {
            return Err(SessionRejected);
        }
        self.open(record)
    }

    /// D069 R2: batch-seal N plaintext records with ONE AEAD pass. The batch
    /// body is length-prefixed framing (`u32 BE count`, then per record
    /// `u32 BE len + bytes`), sealed with one nonce, one tag, replay counted
    /// per sealed batch.
    ///
    /// Budget note (D069 design intent): `MAX_RECORD_PLAINTEXT` (4096) is the
    /// SINGLE-record domain budget enforced by `seal()`; the batch is a new
    /// packing domain whose plaintext budget is `MAX_BATCH_PLAINTEXT`
    /// (N×(4+1200)+4 at N=64). The record-level bound
    /// (`MAX_UNRELIABLE_DATAGRAM`) and the single-record seal path are
    /// untouched — layering per D069: batch is a crypto packing primitive,
    /// never enters ProcessMessage, packing point lives at the frame->packet
    /// layer aligned with `MAX_FRAMES_PER_PACKET = 64`. On UDP the caller
    /// must keep the whole batch <= 1464 B (auto-N-reduction is caller-side).
    pub fn seal_batch(&mut self, payloads: &[&[u8]]) -> Result<Vec<u8>, SessionRejected> {
        const MAX_BATCH_RECORDS: usize = 64;
        if payloads.is_empty() || payloads.len() > MAX_BATCH_RECORDS {
            return Err(SessionRejected);
        }
        for p in payloads {
            if p.len() > MAX_UNRELIABLE_DATAGRAM {
                return Err(SessionRejected);
            }
        }
        self.seal_batch_inner(payloads)
    }

    /// R1 (D074): seal ONE large payload (≤ 28 KiB) as an N=1 batch frame.
    /// Wire shape is exactly a seal_batch frame with count=1 — the batch
    /// framing/decode/replay path (already fuzzed under D069) carries it
    /// unchanged; only the per-element ceiling widens from 1200 to 28672
    /// for this entry point. MAX_BATCH_PLAINTEXT (65509) bounds the body,
    /// so no wire-level constant moves.
    pub fn seal_large(&mut self, payload: &[u8]) -> Result<Vec<u8>, SessionRejected> {
        const MAX_LARGE_RECORD: usize = 28_672;
        if payload.is_empty() || payload.len() > MAX_LARGE_RECORD {
            return Err(SessionRejected);
        }
        self.seal_batch_inner(&[payload])
    }

    /// R1 (D074): open a large-record frame sealed by `seal_large`. Wire
    /// shape is a batch frame with count=1; the element may be up to
    /// 28 KiB. Every batch framing invariant (count bounds, length
    /// consistency, no trailing bytes, replay-after-auth) is enforced by
    /// the shared batch decode path.
    pub fn open_large(&mut self, record: &[u8]) -> Result<Vec<u8>, SessionRejected> {
        const MAX_LARGE_RECORD: usize = 28_672;
        let records = self.open_batch(record)?;
        match records.as_slice() {
            [one] if one.len() <= MAX_LARGE_RECORD => Ok(one.clone()),
            _ => Err(SessionRejected),
        }
    }

    /// Shared batch sealer: `payloads` is pre-validated by the callers
    /// (count and per-element ceilings differ per entry point; the body
    /// budget is the common invariant).
    fn seal_batch_inner(&mut self, payloads: &[&[u8]]) -> Result<Vec<u8>, SessionRejected> {
        let mut body = Vec::with_capacity(4 + payloads.len() * 4);
        body.extend_from_slice(&(payloads.len() as u32).to_be_bytes());
        for p in payloads {
            body.extend_from_slice(&(p.len() as u32).to_be_bytes());
            body.extend_from_slice(p);
        }
        if body.len() > MAX_BATCH_PLAINTEXT {
            return Err(SessionRejected);
        }
        // Inline of seal() with the batch budget (single-record seal() and
        // its MAX_RECORD_PLAINTEXT domain stay untouched).
        let sequence = self.send.next_nonce().map_err(|_| SessionRejected)?;
        let mut inner = Vec::with_capacity(RECORD_CONTEXT_LEN + body.len());
        inner.extend_from_slice(&self.context.encode());
        inner.extend_from_slice(&body);
        let mut out = vec![0; 8 + inner.len() + 16];
        out[..8].copy_from_slice(&sequence.to_be_bytes());
        let n = self
            .transport
            .write_message(sequence, &inner, &mut out[8..])
            .map_err(|_| SessionRejected)?;
        out.truncate(8 + n);
        Ok(out)
    }

    /// open() with the batch packing-domain budget instead of the
    /// single-record one. AEAD authentication and context validation are
    /// byte-for-byte the same semantics as `open()`; only the pre-auth size
    /// bound differs (MAX_BATCH_PLAINTEXT). The replay window is NOT advanced
    /// here — the caller must validate the batch framing first, so a
    /// single-record frame (or any malformed batch shape) probed through this
    /// path cannot burn the sequence number the single-record fallback path
    /// still needs (R2 compat-window fix).
    fn open_batch_inner(&mut self, record: &[u8]) -> Result<(u64, Vec<u8>), SessionRejected> {
        if record.len() < 24 {
            return Err(SessionRejected);
        }
        let sequence = u64::from_be_bytes(record[..8].try_into().map_err(|_| SessionRejected)?);
        let mut plain = vec![0; record.len() - 8];
        let n = self
            .transport
            .read_message(sequence, &record[8..], &mut plain)
            .map_err(|_| SessionRejected)?;
        if n < RECORD_CONTEXT_LEN || plain[..RECORD_CONTEXT_LEN] != self.context.encode() {
            return Err(SessionRejected);
        }
        Ok((sequence, plain[RECORD_CONTEXT_LEN..n].to_vec()))
    }

    /// D069 R2: open a batch sealed by `seal_batch`. One AEAD authentication
    /// and replay check covers the whole batch (a corrupted or replayed batch
    /// is rejected as a unit). The length-prefix framing must be exact:
    /// truncation, overlap or a count mismatch is rejected without partial
    /// delivery.
    pub fn open_batch(&mut self, record: &[u8]) -> Result<Vec<Vec<u8>>, SessionRejected> {
        const MAX_BATCH_RECORDS: usize = 64;
        if record.len() > 8 + RECORD_CONTEXT_LEN + MAX_BATCH_PLAINTEXT + 16 {
            return Err(SessionRejected);
        }
        let (sequence, body) = self.open_batch_inner(record)?;
        if body.len() < 4 {
            return Err(SessionRejected);
        }
        let count = u32::from_be_bytes(body[..4].try_into().map_err(|_| SessionRejected)?);
        let count = usize::try_from(count).map_err(|_| SessionRejected)?;
        if count == 0 || count > MAX_BATCH_RECORDS {
            return Err(SessionRejected);
        }
        let mut records = Vec::with_capacity(count);
        let mut off = 4usize;
        for _ in 0..count {
            if off + 4 > body.len() {
                return Err(SessionRejected);
            }
            let len =
                u32::from_be_bytes(body[off..off + 4].try_into().map_err(|_| SessionRejected)?);
            let len = usize::try_from(len).map_err(|_| SessionRejected)?;
            off += 4;
            if off + len > body.len() {
                return Err(SessionRejected);
            }
            records.push(body[off..off + len].to_vec());
            off += len;
        }
        if off != body.len() {
            // trailing bytes: overlap/truncation attack shape
            return Err(SessionRejected);
        }
        // Replay state advances only after AEAD authentication, context
        // validation AND complete framing validation. A frame rejected for
        // batch-shape reasons must not consume the sequence number the
        // single-record fallback path may still need (R2 compat window).
        self.replay.accept(sequence).map_err(|_| SessionRejected)?;
        Ok(records)
    }

    /// D067 opt-in probe seal. It uses the same nonce manager as every other
    /// record. The plaintext must be a structurally valid PMTU probe, so this
    /// can never be used to seal an oversized Data or ACK frame.
    pub fn seal_probe(
        &mut self,
        family: ProbeFamily,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, SessionRejected> {
        if plaintext.len() > family.max_probe_plaintext() || !is_pmtu_probe_plaintext(plaintext) {
            return Err(SessionRejected);
        }
        self.seal(plaintext)
    }
    /// D067 opt-in probe open. The size is checked against the socket family's
    /// probe bound before authentication or replay mutation. After
    /// authentication the plaintext must be a valid PMTU probe. Every failure is
    /// the same `SessionRejected` as `open_unreliable`.
    pub fn open_probe(
        &mut self,
        family: ProbeFamily,
        record: &[u8],
    ) -> Result<Vec<u8>, SessionRejected> {
        if record.len() > RECORD_SEAL_OVERHEAD + family.max_probe_plaintext() {
            return Err(SessionRejected);
        }
        let plain = self.open(record)?;
        if !is_pmtu_probe_plaintext(&plain) {
            return Err(SessionRejected);
        }
        Ok(plain)
    }
    /// Receive-side dispatch for one UDP datagram. With `plpmtud == None`
    /// (flag off, the default) this is exactly `open_unreliable`, and
    /// `open_probe` is never reached. With the flag on, only a record larger
    /// than the D031 unreliable bound goes to `open_probe`, which admits
    /// nothing but a probe.
    pub fn open_datagram(
        &mut self,
        record: &[u8],
        plpmtud: Option<ProbeFamily>,
    ) -> Result<Vec<u8>, SessionRejected> {
        match plpmtud {
            Some(family) if record.len() > RECORD_SEAL_OVERHEAD + MAX_UNRELIABLE_DATAGRAM => {
                self.open_probe(family, record)
            }
            _ => self.open_unreliable(record),
        }
    }

    /// Rekey both directions at an authenticated phase boundary. The caller
    /// must invoke this on both peers in the same order; no old-phase records
    /// are accepted after commit.
    pub fn update_key_phase(&mut self) -> Result<(), SessionRejected> {
        if self.context.key_phase >= MAX_KEY_PHASE {
            return Err(SessionRejected);
        }
        self.transport.rekey_outgoing();
        self.transport.rekey_incoming();
        self.context.key_phase = self
            .context
            .key_phase
            .checked_add(1)
            .ok_or(SessionRejected)?;
        self.send = NonceManager::new(0);
        self.replay = ReplayWindow::new(MAX_REPLAY_WINDOW).map_err(|_| SessionRejected)?;
        Ok(())
    }
    pub fn key_phase(&self) -> u8 {
        self.context.key_phase
    }

    /// Format: sequence (8-byte BE) || Noise ciphertext. The canonical record
    /// context is inside the authenticated ciphertext and compared before release.
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, SessionRejected> {
        if plaintext.len() > MAX_RECORD_PLAINTEXT {
            return Err(SessionRejected);
        }
        let sequence = self.send.next_nonce().map_err(|_| SessionRejected)?;
        let mut inner = Vec::with_capacity(RECORD_CONTEXT_LEN + plaintext.len());
        inner.extend_from_slice(&self.context.encode());
        inner.extend_from_slice(plaintext);
        let mut out = vec![0; 8 + inner.len() + 16];
        out[..8].copy_from_slice(&sequence.to_be_bytes());
        let n = self
            .transport
            .write_message(sequence, &inner, &mut out[8..])
            .map_err(|_| SessionRejected)?;
        out.truncate(8 + n);
        Ok(out)
    }
    pub fn open(&mut self, record: &[u8]) -> Result<Vec<u8>, SessionRejected> {
        if record.len() < 24 || record.len() > 8 + RECORD_CONTEXT_LEN + MAX_RECORD_PLAINTEXT + 16 {
            return Err(SessionRejected);
        }
        let sequence = u64::from_be_bytes(record[..8].try_into().map_err(|_| SessionRejected)?);
        let mut plain = vec![0; record.len() - 8];
        let n = self
            .transport
            .read_message(sequence, &record[8..], &mut plain)
            .map_err(|_| SessionRejected)?;
        if n < RECORD_CONTEXT_LEN || plain[..RECORD_CONTEXT_LEN] != self.context.encode() {
            return Err(SessionRejected);
        }
        // Replay state advances only after AEAD authentication and context validation.
        self.replay.accept(sequence).map_err(|_| SessionRejected)?;
        Ok(plain[RECORD_CONTEXT_LEN..n].to_vec())
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    pub(super) fn ctx(direction: u8) -> RecordContext {
        RecordContext {
            delivery_epoch: 7,
            key_phase: 0,
            path_generation: 3,
            stream_id: 11,
            direction,
        }
    }
    pub(super) fn pair() -> (SecureSession, SecureSession) {
        let initiator = LocalIdentity::generate().unwrap();
        let responder = LocalIdentity::generate().unwrap();
        let policy = TrustPolicy::new(vec![TrustRecord {
            version: 1,
            public_key: initiator.public_key().to_vec(),
            scope: b"echo".to_vec(),
            status: TrustStatus::Active,
        }]);
        let mut i =
            InitiatorHandshake::new(&initiator, responder.public_key(), b"echo", b"test-domain")
                .unwrap();
        let first = i.first_message().unwrap();
        let r = ResponderHandshake::new(&responder, policy, b"test-domain").unwrap();
        let (response, rs) = r.receive_first(&first, ctx(0)).unwrap();
        let is = i.finish(&response, ctx(0)).unwrap();
        (is, rs)
    }

    /// D082: a non-response frame (e.g. a late retransmitted negotiation
    /// selection) must not poison the initiator: `try_finish` rejects it and
    /// the same handshake state still finishes on the real Noise response.
    #[test]
    fn try_finish_rejects_foreign_frame_and_keeps_state_reusable() {
        let initiator = LocalIdentity::generate().unwrap();
        let responder = LocalIdentity::generate().unwrap();
        let policy = TrustPolicy::new(vec![TrustRecord {
            version: 1,
            public_key: initiator.public_key().to_vec(),
            scope: b"echo".to_vec(),
            status: TrustStatus::Active,
        }]);
        let mut i =
            InitiatorHandshake::new(&initiator, responder.public_key(), b"echo", b"test-domain")
                .unwrap();
        let first = i.first_message().unwrap();
        let r = ResponderHandshake::new(&responder, policy, b"test-domain").unwrap();
        let (response, mut rs) = r.receive_first(&first, ctx(0)).unwrap();
        // A 6-byte negotiation-selection-shaped frame and a corrupted noise
        // response both fail without consuming the handshake state.
        assert!(i.try_finish(b"selection-like", ctx(0)).is_err());
        let mut tampered = response.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x80;
        assert!(i.try_finish(&tampered, ctx(0)).is_err());
        let mut is = i.try_finish(&response, ctx(0)).unwrap();
        assert_eq!(
            rs.open(&is.seal(b"admitted").unwrap()).unwrap(),
            b"admitted"
        );
        // A second finish on the consumed state fails closed.
        assert!(i.try_finish(&response, ctx(0)).is_err());
    }

    // ==== D069 R2 batch assertions (seal_batch/open_batch) ====
    // Checklist mirrors the D069 decision section: roundtrip at N edges,
    // malformed length prefixes, N=1 equivalence, cross-batch replay,
    // mixed single/batch streams, N=64 pin, oversized record rejection.

    fn batch_payload(len: usize, fill: u8) -> Vec<u8> {
        vec![fill; len]
    }

    #[test]
    fn batch_roundtrip_preserves_record_order_and_content() {
        let (mut i, mut r) = pair();
        let recs: Vec<Vec<u8>> = (0..8).map(|k| batch_payload(1170, 0xA0 + k)).collect();
        let refs: Vec<&[u8]> = recs.iter().map(|v| v.as_slice()).collect();
        let sealed = i.seal_batch(&refs).unwrap();
        let opened = r.open_batch(&sealed).unwrap();
        assert_eq!(opened, recs);
    }

    #[test]
    fn batch_n1_degenerates_to_single_record_equivalence() {
        // N=1 must deliver the same plaintext as the single-record path,
        // though the sealed bytes differ (batch framing bytes inside).
        let (mut i, mut r) = pair();
        let one = batch_payload(300, 0x42);
        let sealed = i.seal_batch(&[&one]).unwrap();
        let opened = r.open_batch(&sealed).unwrap();
        assert_eq!(opened, vec![one.clone()]);
        // And the stream stays interchangeable: a single-record seal after a
        // batch still opens on the same session.
        let single = i.seal_unreliable(&one).unwrap();
        let got = r.open_unreliable(&single).unwrap();
        assert_eq!(got, one);
    }

    #[test]
    fn single_record_probed_through_open_batch_falls_back() {
        // R2 compat-window regression: the receiver tries open_batch FIRST
        // and falls back to open_unreliable. A genuine single-record frame
        // authenticates under the batch path's AEAD and context but fails
        // the batch framing check — that failure must NOT advance the
        // replay window, or the fallback open_unreliable on the same frame
        // would be rejected as a duplicate (this exact bug killed the first
        // cross-border R2 run: bytes identical on both sides, yet rejected).
        let (mut i, mut r) = pair();
        let one = batch_payload(1170, 0x77);
        let single = i.seal_unreliable(&one).unwrap();
        // batch probe rejects (framing), must not burn the sequence number
        assert_eq!(r.open_batch(&single), Err(SessionRejected));
        // fallback succeeds on the very same sealed bytes
        assert_eq!(r.open_unreliable(&single).unwrap(), one);
        // and the stream continues cleanly afterwards
        let two = batch_payload(500, 0x88);
        let sealed2 = i.seal_unreliable(&two).unwrap();
        assert_eq!(r.open_unreliable(&sealed2).unwrap(), two);
    }

    #[test]
    fn batch_empty_and_over_n64_are_rejected() {
        let (mut i, _r) = pair();
        assert_eq!(i.seal_batch(&[]), Err(SessionRejected));
        let recs: Vec<Vec<u8>> = (0..65).map(|_| batch_payload(1, 1)).collect();
        let refs: Vec<&[u8]> = recs.iter().map(|v| v.as_slice()).collect();
        assert_eq!(i.seal_batch(&refs), Err(SessionRejected));
    }

    #[test]
    fn batch_n64_boundary_is_accepted() {
        // 64 = DEFAULT_MAX_FRAMES_PER_PACKET pin (D069 decision).
        let (mut i, mut r) = pair();
        let recs: Vec<Vec<u8>> = (0..64).map(|_| batch_payload(1, 7)).collect();
        let refs: Vec<&[u8]> = recs.iter().map(|v| v.as_slice()).collect();
        let sealed = i.seal_batch(&refs).unwrap();
        assert_eq!(r.open_batch(&sealed).unwrap().len(), 64);
    }

    #[test]
    fn batch_oversized_single_record_is_rejected() {
        // Each member must satisfy the unreliable-datagram bound.
        let (mut i, _r) = pair();
        let big = batch_payload(MAX_UNRELIABLE_DATAGRAM + 1, 9);
        assert_eq!(i.seal_batch(&[&big]), Err(SessionRejected));
    }

    #[test]
    fn batch_replay_across_batches_is_rejected() {
        // Replay protection is per sealed batch: resubmitting an opened
        // batch (or a single record) again must fail.
        let (mut i, mut r) = pair();
        let recs = [batch_payload(64, 1), batch_payload(64, 2)];
        let refs: Vec<&[u8]> = recs.iter().map(|v| v.as_slice()).collect();
        let sealed = i.seal_batch(&refs).unwrap();
        assert!(r.open_batch(&sealed).is_ok());
        assert_eq!(r.open_batch(&sealed), Err(SessionRejected));
        // Cross-direction replay: single-record replay also still rejected.
        let single = i.seal_unreliable(b"x").unwrap();
        assert!(r.open_unreliable(&single).is_ok());
        assert_eq!(r.open_unreliable(&single), Err(SessionRejected));
    }

    #[test]
    fn batch_nonce_sequence_is_contiguous_with_singles() {
        // A batch consumes exactly ONE nonce; interleaving singles and
        // batches keeps the send sequence contiguous so the receiver's
        // replay window accepts everything in order.
        let (mut i, mut r) = pair();
        let a = i.seal_unreliable(b"a").unwrap();
        let b = i.seal_batch(&[b"b", b"c"]).unwrap();
        let c = i.seal_unreliable(b"d").unwrap();
        assert_eq!(r.open_unreliable(&a).unwrap(), b"a");
        let got = r.open_batch(&b).unwrap();
        assert_eq!(got, vec![b"b".to_vec(), b"c".to_vec()]);
        assert_eq!(r.open_unreliable(&c).unwrap(), b"d");
        // Sequences were 0 (single), 1 (batch), 2 (single): verify via
        // header bytes.
        assert_eq!(u64::from_be_bytes(a[..8].try_into().unwrap()), 0);
        assert_eq!(u64::from_be_bytes(b[..8].try_into().unwrap()), 1);
        assert_eq!(u64::from_be_bytes(c[..8].try_into().unwrap()), 2);
    }

    #[test]
    fn batch_tampered_length_prefix_fails_as_a_unit() {
        // Corrupt the sealed bytes (flip a byte in what is very likely the
        // framing region): authentication must fail, nothing delivered.
        let (mut i, mut r) = pair();
        let recs = [batch_payload(500, 5), batch_payload(500, 6)];
        let refs: Vec<&[u8]> = recs.iter().map(|v| v.as_slice()).collect();
        let mut sealed = i.seal_batch(&refs).unwrap();
        let mid = sealed.len() / 2;
        sealed[mid] ^= 0xFF;
        assert_eq!(r.open_batch(&sealed), Err(SessionRejected));
    }

    #[test]
    fn batch_mixed_stream_survives_reordering_within_window() {
        // Two batches + two singles delivered slightly out of order (within
        // the replay window) all open fine: window semantics unchanged.
        let (mut i, mut r) = pair();
        let s0 = i.seal_unreliable(b"s0").unwrap();
        let b1 = {
            let recs = [batch_payload(32, 1), batch_payload(32, 2)];
            let refs: Vec<&[u8]> = recs.iter().map(|v| v.as_slice()).collect();
            i.seal_batch(&refs).unwrap()
        };
        let b2 = {
            let recs = [batch_payload(32, 3)];
            let refs: Vec<&[u8]> = recs.iter().map(|v| v.as_slice()).collect();
            i.seal_batch(&refs).unwrap()
        };
        let s3 = i.seal_unreliable(b"s3").unwrap();
        // Deliver b1, b2, then s0 (older, still in window), then s3.
        assert_eq!(r.open_batch(&b1).unwrap().len(), 2);
        assert_eq!(r.open_batch(&b2).unwrap().len(), 1);
        assert!(r.open_unreliable(&s0).is_ok());
        assert!(r.open_unreliable(&s3).is_ok());
    }

    #[test]
    fn batch_max_batch_records_pin_is_64() {
        // Compile/runtime pin aligned with neko-reliable
        // DEFAULT_MAX_FRAMES_PER_PACKET (see cross-crate pin in neko-cli).
        let recs_64: Vec<Vec<u8>> = (0..64).map(|_| vec![0u8; 1]).collect();
        let refs: Vec<&[u8]> = recs_64.iter().map(|v| v.as_slice()).collect();
        let (mut i, _r) = pair();
        assert!(i.seal_batch(&refs).is_ok());
        let recs_65: Vec<Vec<u8>> = (0..65).map(|_| vec![0u8; 1]).collect();
        let refs65: Vec<&[u8]> = recs_65.iter().map(|v| v.as_slice()).collect();
        assert_eq!(i.seal_batch(&refs65), Err(SessionRejected));
    }

    #[test]
    fn batch_record_count_in_framing_survives_zero_length_records() {
        // Zero-length member records are legal framing-wise (a stream can
        // legitimately carry them); the framing must not collapse them.
        let (mut i, mut r) = pair();
        let recs: Vec<Vec<u8>> = vec![vec![], b"x".to_vec(), vec![]];
        let refs: Vec<&[u8]> = recs.iter().map(|v| v.as_slice()).collect();
        let sealed = i.seal_batch(&refs).unwrap();
        assert_eq!(r.open_batch(&sealed).unwrap(), recs);
    }

    #[test]
    fn batch_udp_budget_helper_reduces_n_to_fit_1464() {
        // D069: on UDP the whole batch must stay <= 1464 B. The CLI-side
        // helper (fn in neko-cli) reduces N; here we pin the arithmetic the
        // helper mirrors: per-record budget = 4 + len; with 1170B records,
        // floor((1464 - overhead) / (4 + 1170)) must be 1, i.e. auto-N = 1.
        let per_record = 4 + MAX_UNRELIABLE_DATAGRAM - 30; // 1144
        let budget = 1464usize;
        let max_n = budget / per_record.max(1);
        assert!(max_n >= 1, "auto-N must never reach zero");
        // With the real 1170B record size the fit is exactly 1 record:
        let real_per = 4 + 1170;
        assert_eq!(budget / real_per, 1);
    }

    #[test]
    fn batch_record_sizes_sum_cannot_exceed_transport_budget() {
        // The staged body is bounded by MAX_BATCH_PLAINTEXT (snow's Noise
        // transport MAXMSGLEN 65535 minus the record context): a batch whose
        // total exceeds it is rejected BEFORE any nonce is consumed. 56 ×
        // 1200B records stage 67228B > 65509.
        let (mut i, _r) = pair();
        let big_total: Vec<Vec<u8>> = (0..56)
            .map(|_| batch_payload(MAX_UNRELIABLE_DATAGRAM, 3))
            .collect();
        let refs: Vec<&[u8]> = big_total.iter().map(|v| v.as_slice()).collect();
        assert_eq!(i.seal_batch(&refs), Err(SessionRejected));
        // And a subsequent small batch still seals (no nonce burned on reject).
        let ok = i.seal_batch(&[b"fine"]).unwrap();
        assert!(!ok.is_empty());
    }

    #[test]
    fn batch_open_rejects_trailing_bytes_shape() {
        // Craft an authenticated-looking record whose framing leaves
        // trailing bytes: cannot be forged without the key, so instead pin
        // the decoder's exactness indirectly — a legit batch never has
        // trailing bytes, and count/len desync is caught by the tamper test.
        // This pin ensures the strict `off == body.len()` check exists in
        // source (regression guard for the overlap/truncation attack shape).
        let src = include_str!("lib.rs");
        assert!(
            src.contains("if off != body.len()"),
            "open_batch must keep the exact-consumption check"
        );
    }
    #[test]
    fn authenticated_binding_matches_and_one_bit_mismatch_fails_before_session() {
        let initiator = LocalIdentity::generate().unwrap();
        let responder = LocalIdentity::generate().unwrap();
        let policy = || {
            TrustPolicy::new(vec![TrustRecord {
                version: 1,
                public_key: initiator.public_key().to_vec(),
                scope: b"echo".to_vec(),
                status: TrustStatus::Active,
            }])
        };
        let binding = b"exact transcript";
        let mut i = InitiatorHandshake::new_with_prologue_binding(
            &initiator,
            responder.public_key(),
            b"echo",
            b"bound",
            binding,
        )
        .unwrap();
        let first = i.first_message().unwrap();
        let r =
            ResponderHandshake::new_with_prologue_binding(&responder, policy(), b"bound", binding)
                .unwrap();
        let (response, mut receiver) = r.receive_first(&first, ctx(0)).unwrap();
        let mut sender = i.finish(&response, ctx(0)).unwrap();
        assert_eq!(
            receiver.open(&sender.seal(b"admitted").unwrap()).unwrap(),
            b"admitted"
        );
        let mut i = InitiatorHandshake::new_with_prologue_binding(
            &initiator,
            responder.public_key(),
            b"echo",
            b"bound",
            binding,
        )
        .unwrap();
        let first = i.first_message().unwrap();
        let mut bad = binding.to_vec();
        bad[0] ^= 1;
        let r = ResponderHandshake::new_with_prologue_binding(&responder, policy(), b"bound", &bad)
            .unwrap();
        assert!(r.receive_first(&first, ctx(0)).is_err());
        assert!(
            InitiatorHandshake::new_with_prologue_binding(
                &initiator,
                responder.public_key(),
                b"echo",
                b"bound",
                &[0; 257]
            )
            .is_err()
        );
    }
    #[test]
    fn ik_handshake_and_bidirectional_records() {
        let (mut a, mut b) = pair();
        let x = a.seal(b"hello").unwrap();
        assert_eq!(b.open(&x).unwrap(), b"hello");
        let y = b.seal(b"world").unwrap();
        assert_eq!(a.open(&y).unwrap(), b"world");
    }
    #[test]
    fn tamper_and_replay_collapse_to_uniform_rejection() {
        let (mut a, mut b) = pair();
        let x = a.seal(b"secret").unwrap();
        let mut bad = x.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(b.open(&bad), Err(SessionRejected));
        assert_eq!(b.open(&x).unwrap(), b"secret");
        assert_eq!(b.open(&x), Err(SessionRejected));
    }
    #[test]
    fn record_context_mismatch_is_rejected() {
        let initiator = LocalIdentity::generate().unwrap();
        let responder = LocalIdentity::generate().unwrap();
        let policy = TrustPolicy::new(vec![TrustRecord {
            version: 1,
            public_key: initiator.public_key().to_vec(),
            scope: b"echo".to_vec(),
            status: TrustStatus::Active,
        }]);
        let mut i =
            InitiatorHandshake::new(&initiator, responder.public_key(), b"echo", b"context-test")
                .unwrap();
        let first = i.first_message().unwrap();
        let r = ResponderHandshake::new(&responder, policy, b"context-test").unwrap();
        let (response, mut receiver) = r.receive_first(&first, ctx(1)).unwrap();
        let mut sender = i.finish(&response, ctx(0)).unwrap();
        let record = sender.seal(b"bound").unwrap();
        assert_eq!(receiver.open(&record), Err(SessionRejected));
    }
    #[test]
    fn revoked_or_wrong_scope_is_not_authorized() {
        let initiator = LocalIdentity::generate().unwrap();
        let responder = LocalIdentity::generate().unwrap();
        let policy = TrustPolicy::new(vec![TrustRecord {
            version: 1,
            public_key: initiator.public_key().to_vec(),
            scope: b"other".to_vec(),
            status: TrustStatus::Active,
        }]);
        let mut i =
            InitiatorHandshake::new(&initiator, responder.public_key(), b"echo", b"d").unwrap();
        let first = i.first_message().unwrap();
        let r = ResponderHandshake::new(&responder, policy, b"d").unwrap();
        assert!(r.receive_first(&first, ctx(0)).is_err());
    }
    fn probe_plain(total: usize) -> Vec<u8> {
        let pad = total - 24;
        let mut p = vec![b'N', b'K', 1, 6];
        p.extend_from_slice(&7u64.to_be_bytes());
        p.extend_from_slice(&9u64.to_be_bytes());
        p.extend_from_slice(&1500u16.to_be_bytes());
        p.extend_from_slice(&(pad as u16).to_be_bytes());
        p.resize(total, 0);
        p
    }
    fn data_plain(total: usize) -> Vec<u8> {
        // A kind 1 Data-shaped process frame: NK, version 1, kind 1, then bytes.
        let mut p = vec![b'N', b'K', 1, 1];
        p.resize(total, 0xAB);
        p
    }
    #[test]
    fn probe_bounds_are_derived_from_max_mtu_per_family() {
        assert_eq!(RECORD_SEAL_OVERHEAD, 50);
        assert_eq!(ProbeFamily::V4.max_probe_plaintext(), 1500 - 28 - 50);
        assert_eq!(ProbeFamily::V6.max_probe_plaintext(), 1500 - 48 - 50);
        assert_eq!(ProbeFamily::V4.max_probe_plaintext(), 1422);
        assert_eq!(ProbeFamily::V6.max_probe_plaintext(), 1402);
    }
    #[test]
    fn probe_seal_and_open_are_inclusive_at_each_family_bound() {
        for family in [ProbeFamily::V4, ProbeFamily::V6] {
            let (mut a, mut b) = pair();
            let max = family.max_probe_plaintext();
            let r = a.seal_probe(family, &probe_plain(max)).unwrap();
            assert_eq!(r.len(), RECORD_SEAL_OVERHEAD + max);
            assert_eq!(b.open_probe(family, &r).unwrap(), probe_plain(max));
            assert_eq!(
                a.seal_probe(family, &probe_plain(max + 1)),
                Err(SessionRejected),
                "{family:?} seal max+1"
            );
            // A record one byte over the family bound is refused before
            // authentication: the replay window is untouched, so the same
            // record still opens through the generic path afterwards.
            let over = a.seal(&probe_plain(max + 1)).unwrap();
            assert_eq!(b.open_probe(family, &over), Err(SessionRejected));
            assert_eq!(b.open(&over).unwrap(), probe_plain(max + 1));
        }
    }
    #[test]
    fn family_bounds_are_not_interchangeable() {
        let (mut a, mut b) = pair();
        let v4_max = ProbeFamily::V4.max_probe_plaintext();
        assert!(v4_max > ProbeFamily::V6.max_probe_plaintext());
        assert_eq!(
            a.seal_probe(ProbeFamily::V6, &probe_plain(v4_max)),
            Err(SessionRejected)
        );
        let r = a.seal_probe(ProbeFamily::V4, &probe_plain(v4_max)).unwrap();
        assert_eq!(b.open_probe(ProbeFamily::V6, &r), Err(SessionRejected));
        assert_eq!(
            b.open_probe(ProbeFamily::V4, &r).unwrap(),
            probe_plain(v4_max)
        );
    }
    #[test]
    fn probe_path_admits_only_a_zero_padded_kind_6_probe() {
        let (mut a, mut b) = pair();
        // Data, ACK-shaped and other kinds cannot borrow the enlarged bound,
        // whatever their size, at either end.
        for plain in [data_plain(1300), data_plain(100), {
            let mut ack = probe_plain(1300);
            ack[3] = 7;
            ack
        }] {
            assert_eq!(a.seal_probe(ProbeFamily::V4, &plain), Err(SessionRejected));
            let r = a.seal(&plain).unwrap();
            assert_eq!(b.open_probe(ProbeFamily::V4, &r), Err(SessionRejected));
        }
        // A nonzero padding byte, a length/padding mismatch or a wrong
        // version are refused too.
        let mut bad_pad = probe_plain(1300);
        bad_pad[1299] = 1;
        let mut short = probe_plain(1300);
        short.pop();
        let mut long = probe_plain(1300);
        long.push(0);
        let mut bad_version = probe_plain(1300);
        bad_version[2] = 2;
        for plain in [bad_pad, short, long, bad_version] {
            assert_eq!(a.seal_probe(ProbeFamily::V4, &plain), Err(SessionRejected));
            let r = a.seal(&plain).unwrap();
            assert_eq!(b.open_probe(ProbeFamily::V4, &r), Err(SessionRejected));
        }
        // The session stays usable after those refusals.
        let ok = a.seal_probe(ProbeFamily::V4, &probe_plain(1300)).unwrap();
        assert_eq!(
            b.open_probe(ProbeFamily::V4, &ok).unwrap(),
            probe_plain(1300)
        );
    }
    #[test]
    fn flag_off_datagram_path_never_reaches_the_probe_bound() {
        let (mut a, mut b) = pair();
        // A sealed probe of 1251 bytes is one byte over the D031 record bound.
        let plain = probe_plain(1251 - RECORD_SEAL_OVERHEAD);
        let r = a.seal_probe(ProbeFamily::V4, &plain).unwrap();
        assert_eq!(r.len(), 1251);
        assert_eq!(b.open_datagram(&r, None), Err(SessionRejected));
        // Pre-authentication refusal: the same record then opens with the flag on.
        assert_eq!(b.open_datagram(&r, Some(ProbeFamily::V4)).unwrap(), plain);
        // Flag on: an oversized Data record is still refused.
        let data = a.seal(&data_plain(1300)).unwrap();
        assert_eq!(
            b.open_datagram(&data, Some(ProbeFamily::V4)),
            Err(SessionRejected)
        );
        // Flag on or off: a normal-size datagram of any kind uses the D031 path.
        for flag in [None, Some(ProbeFamily::V4)] {
            let small = a.seal_unreliable(&data_plain(1200)).unwrap();
            assert_eq!(b.open_datagram(&small, flag).unwrap(), data_plain(1200));
        }
    }
    #[test]
    fn probe_records_share_the_single_nonce_and_replay_state() {
        let (mut a, mut b) = pair();
        let p = a.seal_probe(ProbeFamily::V4, &probe_plain(1400)).unwrap();
        let d = a.seal_unreliable(&data_plain(64)).unwrap();
        // One sender counter: consecutive sequences across both kinds.
        let seq = |r: &[u8]| u64::from_be_bytes(r[..8].try_into().unwrap());
        assert_eq!(seq(&d), seq(&p) + 1);
        assert!(b.open_probe(ProbeFamily::V4, &p).is_ok());
        // One replay window: a replayed probe is refused through either path.
        assert_eq!(b.open_probe(ProbeFamily::V4, &p), Err(SessionRejected));
        assert_eq!(b.open(&p), Err(SessionRejected));
        assert!(b.open_unreliable(&d).is_ok());
    }
    #[test]
    fn payload_ceilings_are_inclusive_on_both_the_reliable_and_unreliable_paths() {
        let (mut a, mut b) = pair();
        // Reliable: exactly MAX_RECORD_PLAINTEXT is the largest sealable record
        // and it must round-trip; one byte more is refused.
        let full = vec![7u8; MAX_RECORD_PLAINTEXT];
        let r = a.seal(&full).unwrap();
        assert_eq!(r.len(), 8 + RECORD_CONTEXT_LEN + MAX_RECORD_PLAINTEXT + 16);
        assert_eq!(b.open(&r).unwrap(), full);
        assert!(a.seal(&vec![7u8; MAX_RECORD_PLAINTEXT + 1]).is_err());
        // Unreliable: the datagram ceiling applies before sealing, and a
        // max-size datagram must still survive open_unreliable's own bound.
        let d = a
            .seal_unreliable(&vec![9u8; MAX_UNRELIABLE_DATAGRAM])
            .unwrap();
        assert_eq!(
            b.open_unreliable(&d).unwrap(),
            vec![9u8; MAX_UNRELIABLE_DATAGRAM]
        );
        assert!(
            a.seal_unreliable(&vec![9u8; MAX_UNRELIABLE_DATAGRAM + 1])
                .is_err()
        );
    }

    #[test]
    fn an_empty_payload_round_trips() {
        // With a zero-length payload the authenticated body is exactly the
        // record context, so the context-length check is at its boundary and
        // must accept equality rather than refuse it.
        let (mut a, mut b) = pair();
        let r = a.seal(b"").unwrap();
        assert_eq!(r.len(), 8 + RECORD_CONTEXT_LEN + 16);
        assert_eq!(b.open(&r).unwrap(), b"");
    }

    #[test]
    fn the_record_sequence_is_big_endian_and_advances_across_records() {
        // A single record cannot show the sequence encoding (record 0 is all
        // zero bytes under either byte order), so take the second record.
        let (mut a, mut b) = pair();
        let r0 = a.seal(b"first").unwrap();
        let r1 = a.seal(b"second").unwrap();
        assert_eq!(&r0[..8], &0u64.to_be_bytes());
        assert_eq!(&r1[..8], &1u64.to_be_bytes());
        // Both open in order; the second would be a replay if its sequence
        // byte order or presence were wrong.
        assert_eq!(b.open(&r0).unwrap(), b"first");
        assert_eq!(b.open(&r1).unwrap(), b"second");
    }

    #[test]
    fn the_session_replay_window_spans_the_full_configured_width() {
        // Four records sealed, delivered out of order: the newest first, then
        // one that is three sequence numbers behind. A full-width window must
        // still hold that bit; a one-wide window would classify it as too old.
        let (mut a, mut b) = pair();
        let records: Vec<Vec<u8>> = (0..4).map(|_| a.seal(b"x").unwrap()).collect();
        assert_eq!(b.open(&records[3]).unwrap(), b"x");
        assert_eq!(b.open(&records[0]).unwrap(), b"x");
        // Repeating one is still a replay, and repeating the newest is too.
        assert!(b.open(&records[0]).is_err());
        assert!(b.open(&records[3]).is_err());
    }

    fn resume_binding_fixture() -> ResumeBinding {
        ResumeBinding {
            session_id: 5,
            delivery_epoch: 2,
            key_phase: 1,
            path_generation: 3,
            expires_at_ms: 1_000,
            token: [4; 32],
        }
    }

    fn trust_for(key: &[u8], scope: &[u8]) -> TrustPolicy {
        TrustPolicy::new(vec![TrustRecord {
            version: 1,
            public_key: key.to_vec(),
            scope: scope.to_vec(),
            status: TrustStatus::Active,
        }])
    }

    #[test]
    fn each_initiator_constructor_has_its_own_scope_ceiling() {
        let i = LocalIdentity::generate().unwrap();
        let r = LocalIdentity::generate().unwrap();
        let key = r.public_key();
        let b = resume_binding_fixture();
        // Plain: 1..=128.
        assert!(InitiatorHandshake::new(&i, key, b"", b"dom").is_err());
        assert!(InitiatorHandshake::new(&i, key, &[7u8; 128], b"dom").is_ok());
        assert!(InitiatorHandshake::new(&i, key, &[7u8; 129], b"dom").is_err());
        // Resumable: the resume binding shares the handshake payload, so the
        // scope ceiling is tighter (1..=62) than the plain constructor's.
        assert!(InitiatorHandshake::with_resume_binding(&i, key, b"", b"dom", &b).is_err());
        assert!(InitiatorHandshake::with_resume_binding(&i, key, &[7u8; 62], b"dom", &b).is_ok());
        assert!(InitiatorHandshake::with_resume_binding(&i, key, &[7u8; 63], b"dom", &b).is_err());
        // Resumable with a negotiation binding: tighter again (1..=60), and the
        // negotiation binding itself must be present and at most 256 bytes.
        let nb = |n: usize| vec![7u8; n];
        assert!(
            InitiatorHandshake::with_resume_negotiation_binding(&i, key, b"", b"dom", &b, &nb(1))
                .is_err()
        );
        assert!(
            InitiatorHandshake::with_resume_negotiation_binding(
                &i,
                key,
                &[7u8; 60],
                b"dom",
                &b,
                &nb(1)
            )
            .is_ok()
        );
        assert!(
            InitiatorHandshake::with_resume_negotiation_binding(
                &i,
                key,
                &[7u8; 61],
                b"dom",
                &b,
                &nb(1)
            )
            .is_err()
        );
        assert!(
            InitiatorHandshake::with_resume_negotiation_binding(&i, key, b"s", b"dom", &b, &[])
                .is_err()
        );
        assert!(
            InitiatorHandshake::with_resume_negotiation_binding(
                &i,
                key,
                b"s",
                b"dom",
                &b,
                &nb(256)
            )
            .is_ok()
        );
        assert!(
            InitiatorHandshake::with_resume_negotiation_binding(
                &i,
                key,
                b"s",
                b"dom",
                &b,
                &nb(257)
            )
            .is_err()
        );
    }

    #[test]
    fn resume_negotiation_round_trip_binds_the_exact_transcript() {
        // The responder reads the handshake payload into a 128-byte buffer, so
        // a 6-byte scope leaves at most 54 bytes of negotiation binding: 1 + 6
        // + 65 + 2 + 54 == 128 exactly. The length is also not a multiple of
        // 256, so its big-endian prefix (0x0036) and a little-endian reading of
        // it (0x3600) differ - a swapped or dropped prefix fails the check.
        let nb = vec![0x5au8; 54];
        let i = LocalIdentity::generate().unwrap();
        let r = LocalIdentity::generate().unwrap();
        let b = resume_binding_fixture();
        let policy = trust_for(i.public_key(), b"resume");
        let mut ih = InitiatorHandshake::with_resume_negotiation_binding(
            &i,
            r.public_key(),
            b"resume",
            b"dom",
            &b,
            &nb,
        )
        .unwrap();
        let first = ih.first_message().unwrap();
        let rh = ResponderHandshake::new_with_resume_negotiation_binding(&r, policy, b"dom", &nb)
            .unwrap();
        let (response, _session, remote, decoded) =
            rh.receive_first_with_resume(&first, ctx(0)).unwrap();
        // The responder recovered the peer identity and the exact binding.
        assert_eq!(remote, i.public_key().to_vec());
        assert_eq!(decoded, b);
        // The initiator finishes - which only works if both sides derived the
        // same negotiation-bound prologue.
        assert!(ih.finish(&response, ctx(0)).is_ok());
    }

    #[test]
    fn the_responder_payload_buffer_is_the_real_negotiation_ceiling() {
        // One byte more than the 128-byte read buffer allows: the same scope
        // can no longer be carried, even though the constructor's own limit
        // (256) would admit it.
        let i = LocalIdentity::generate().unwrap();
        let r = LocalIdentity::generate().unwrap();
        let b = resume_binding_fixture();
        let policy = trust_for(i.public_key(), b"resume");
        for (nb_len, expected_ok) in [(54usize, true), (55, false)] {
            let nb = vec![0x5au8; nb_len];
            let mut ih = InitiatorHandshake::with_resume_negotiation_binding(
                &i,
                r.public_key(),
                b"resume",
                b"dom",
                &b,
                &nb,
            )
            .unwrap();
            let first = ih.first_message().unwrap();
            let rh = ResponderHandshake::new_with_resume_negotiation_binding(
                &r,
                policy.clone(),
                b"dom",
                &nb,
            )
            .unwrap();
            assert_eq!(
                rh.receive_first_with_resume(&first, ctx(0)).is_ok(),
                expected_ok,
                "nb_len={nb_len}"
            );
        }
    }

    #[test]
    fn a_one_byte_scope_is_the_minimum_resumable_payload() {
        // 1 (scope len) + 1 (scope) + 65 (binding) == 67, the exact minimum the
        // responder's length floor must accept.
        let i = LocalIdentity::generate().unwrap();
        let r = LocalIdentity::generate().unwrap();
        let b = resume_binding_fixture();
        let policy = trust_for(i.public_key(), b"s");
        let mut ih =
            InitiatorHandshake::with_resume_binding(&i, r.public_key(), b"s", b"dom", &b).unwrap();
        let first = ih.first_message().unwrap();
        let rh = ResponderHandshake::new(&r, policy, b"dom").unwrap();
        let (_response, _session, _remote, decoded) =
            rh.receive_first_with_resume(&first, ctx(0)).unwrap();
        assert_eq!(decoded, b);
    }

    #[test]
    fn the_responder_refuses_a_peer_the_policy_does_not_authorize() {
        let i = LocalIdentity::generate().unwrap();
        let r = LocalIdentity::generate().unwrap();
        let b = resume_binding_fixture();
        // The policy trusts a DIFFERENT identity of the same key length.
        let other = LocalIdentity::generate().unwrap();
        // Plain path.
        let mut ih = InitiatorHandshake::new(&i, r.public_key(), b"echo", b"dom").unwrap();
        let first = ih.first_message().unwrap();
        let rh =
            ResponderHandshake::new(&r, trust_for(other.public_key(), b"echo"), b"dom").unwrap();
        assert!(rh.receive_first(&first, ctx(0)).is_err());
        // Resumable path: authorization happens before the response is written.
        let mut ih =
            InitiatorHandshake::with_resume_binding(&i, r.public_key(), b"echo", b"dom", &b)
                .unwrap();
        let first = ih.first_message().unwrap();
        let rh =
            ResponderHandshake::new(&r, trust_for(other.public_key(), b"echo"), b"dom").unwrap();
        assert!(rh.receive_first_with_resume(&first, ctx(0)).is_err());
    }

    #[test]
    fn prologue_mismatch_and_oversize_fail_uniformly() {
        let initiator = LocalIdentity::generate().unwrap();
        let responder = LocalIdentity::generate().unwrap();
        let policy = TrustPolicy::new(vec![TrustRecord {
            version: 1,
            public_key: initiator.public_key().to_vec(),
            scope: b"echo".to_vec(),
            status: TrustStatus::Active,
        }]);
        let mut i =
            InitiatorHandshake::new(&initiator, responder.public_key(), b"echo", b"a").unwrap();
        let first = i.first_message().unwrap();
        let r = ResponderHandshake::new(&responder, policy, b"b").unwrap();
        assert!(r.receive_first(&first, ctx(0)).is_err());
    }
    mod r1_large {
        use super::*;

        /// R1 round-trip: seal_large at every tier edge and the exact
        /// ceiling, decoded back through open_large (assertion ④).
        #[test]
        fn large_round_trip_all_tiers() {
            let (mut a, mut b) = pair();
            for len in [1_usize, 1170, 4096, 14_336, 28_672] {
                let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
                let sealed = a.seal_large(&payload).unwrap();
                let opened = b.open_large(&sealed).unwrap();
                assert_eq!(opened, payload, "tier {len}");
            }
        }

        /// Element > 28672 is refused (assertion ⑤).
        #[test]
        fn large_over_ceiling_is_refused() {
            let (mut a, _b) = pair();
            let oversize = vec![0u8; 28_673];
            assert_eq!(a.seal_large(&oversize), Err(SessionRejected));
            assert_eq!(a.seal_large(&[]), Err(SessionRejected));
        }

        /// N=1 degradation: a seal_large frame decodes as a 1-element
        /// open_batch — the wire shape is shared (assertion ⑥). The
        /// reverse (seal_batch → open_large) only exists for elements
        /// inside BOTH domains (≤1200, seal_batch's per-element ceiling).
        #[test]
        fn large_is_n1_batch_on_the_wire() {
            let (mut a, mut b) = pair();
            let payload: Vec<u8> = (0..4096).map(|i| (i % 241) as u8).collect();
            let sealed = a.seal_large(&payload).unwrap();
            let as_batch = b.open_batch(&sealed).unwrap();
            assert_eq!(as_batch.len(), 1);
            assert_eq!(as_batch[0], payload);
            let small = vec![3u8; 1200];
            let sealed2 = a.seal_batch(&[&small]).unwrap();
            let as_large = b.open_large(&sealed2).unwrap();
            assert_eq!(as_large, small);
        }

        /// open_large refuses multi-element frames even when each element
        /// is small (shape, not size, is the gate).
        #[test]
        fn large_refuses_multi_element_shapes() {
            let (mut a, mut b) = pair();
            let p = vec![7u8; 100];
            let sealed = a.seal_batch(&[&p, &p]).unwrap();
            assert_eq!(b.open_large(&sealed), Err(SessionRejected));
        }

        /// Replay: a duplicated large frame is rejected exactly like a
        /// duplicated batch frame (replay-after-auth invariant, shared path).
        #[test]
        fn large_replay_is_rejected() {
            let (mut a, mut b) = pair();
            let payload = vec![9u8; 28_672];
            let sealed = a.seal_large(&payload).unwrap();
            assert!(b.open_large(&sealed).is_ok());
            assert_eq!(b.open_large(&sealed), Err(SessionRejected));
        }

        /// Corruption at the head, middle, and tail of the tag/body is
        /// rejected (AEAD invariant over the widened domain).
        #[test]
        fn large_corruption_is_rejected() {
            let (mut a, mut b) = pair();
            let payload = vec![5u8; 14_336];
            let sealed = a.seal_large(&payload).unwrap();
            for pos in [8_usize, sealed.len() / 2, sealed.len() - 1] {
                let mut broken = sealed.clone();
                broken[pos] ^= 0x40;
                assert_eq!(
                    b.open_large(&broken),
                    Err(SessionRejected),
                    "corrupt at {pos}"
                );
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreauthLimits {
    pub max_input_bytes: usize,
    pub max_input_packets: u8,
    pub max_response_bytes: usize,
    pub max_response_packets: u8,
}
impl Default for PreauthLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 8192,
            max_input_packets: 4,
            max_response_bytes: 2048,
            max_response_packets: 4,
        }
    }
}
impl PreauthLimits {
    /// D082: per-carrier UDP pre-auth packet ceilings. The bounded UDP
    /// carrier handshake (450 ms retransmit, 4000 ms deadline) resends
    /// byte-identical hello / Noise-first flights; every retry is still
    /// charged one input and one response, and the bounded client cadence
    /// issues at most 10 flights (D082), so the per-ticket packet ceilings
    /// grow to 12 while the byte ceilings (8192 in / 2048 out, 3× input
    /// bytes) are unchanged. Applied by every UDP admission site
    /// (`server --transport udp`, `failover-server`, `endpoint-rebind-server`);
    /// `default()` stays the TCP / every-other-surface profile (4 / 4).
    pub const UDP_RETRY: Self = Self {
        max_input_bytes: 8192,
        max_input_packets: 12,
        max_response_bytes: 2048,
        max_response_packets: 12,
    };
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreauthInputRecord {
    active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreauthBudget {
    limits: PreauthLimits,
    input_bytes: usize,
    input_packets: u8,
    response_bytes: usize,
    response_packets: u8,
}
impl PreauthBudget {
    pub fn begin_input_record(
        &mut self,
        bytes: usize,
    ) -> Result<PreauthInputRecord, SessionRejected> {
        let new_bytes = self.input_bytes.checked_add(bytes).ok_or(SessionRejected)?;
        let new_packets = self.input_packets.checked_add(1).ok_or(SessionRejected)?;
        if new_bytes > self.limits.max_input_bytes || new_packets > self.limits.max_input_packets {
            return Err(SessionRejected);
        }
        self.input_bytes = new_bytes;
        self.input_packets = new_packets;
        Ok(PreauthInputRecord { active: true })
    }

    pub fn extend_input_record(
        &mut self,
        permit: &mut PreauthInputRecord,
        bytes: usize,
    ) -> Result<(), SessionRejected> {
        if !permit.active {
            return Err(SessionRejected);
        }
        let result = (|| {
            let new_bytes = self.input_bytes.checked_add(bytes).ok_or(SessionRejected)?;
            if new_bytes > self.limits.max_input_bytes {
                return Err(SessionRejected);
            }
            self.input_bytes = new_bytes;
            Ok(())
        })();
        if result.is_err() {
            permit.active = false;
        }
        result
    }

    pub fn complete_input_record(
        &mut self,
        permit: &mut PreauthInputRecord,
    ) -> Result<(), SessionRejected> {
        if !permit.active {
            return Err(SessionRejected);
        }
        permit.active = false;
        Ok(())
    }

    pub fn abandon_input_record(
        &mut self,
        permit: &mut PreauthInputRecord,
    ) -> Result<(), SessionRejected> {
        if !permit.active {
            return Err(SessionRejected);
        }
        permit.active = false;
        Ok(())
    }

    pub fn new(limits: PreauthLimits) -> Result<Self, SessionRejected> {
        if limits.max_input_bytes == 0
            || limits.max_input_packets == 0
            || limits.max_response_bytes == 0
            || limits.max_response_packets == 0
        {
            return Err(SessionRejected);
        }
        Ok(Self {
            limits,
            input_bytes: 0,
            input_packets: 0,
            response_bytes: 0,
            response_packets: 0,
        })
    }
    pub fn charge_input(&mut self, bytes: usize) -> Result<(), SessionRejected> {
        let new_bytes = self.input_bytes.checked_add(bytes).ok_or(SessionRejected)?;
        let new_packets = self.input_packets.checked_add(1).ok_or(SessionRejected)?;
        if new_bytes > self.limits.max_input_bytes || new_packets > self.limits.max_input_packets {
            return Err(SessionRejected);
        }
        self.input_bytes = new_bytes;
        self.input_packets = new_packets;
        Ok(())
    }
    pub fn charge_response(&mut self, bytes: usize) -> Result<(), SessionRejected> {
        let new_bytes = self
            .response_bytes
            .checked_add(bytes)
            .ok_or(SessionRejected)?;
        let new_packets = self
            .response_packets
            .checked_add(1)
            .ok_or(SessionRejected)?;
        let amplification = self
            .input_bytes
            .checked_mul(3)
            .ok_or(SessionRejected)?
            .min(self.limits.max_response_bytes);
        let packet_allowance = self.input_packets.min(self.limits.max_response_packets);
        if new_bytes > amplification || new_packets > packet_allowance {
            return Err(SessionRejected);
        }
        self.response_bytes = new_bytes;
        self.response_packets = new_packets;
        Ok(())
    }

    pub fn rollback_input(&mut self, bytes: usize) -> Result<(), SessionRejected> {
        self.input_bytes = self.input_bytes.checked_sub(bytes).ok_or(SessionRejected)?;
        self.input_packets = self.input_packets.checked_sub(1).ok_or(SessionRejected)?;
        Ok(())
    }

    pub fn rollback_response(&mut self, bytes: usize) -> Result<(), SessionRejected> {
        self.response_bytes = self
            .response_bytes
            .checked_sub(bytes)
            .ok_or(SessionRejected)?;
        self.response_packets = self
            .response_packets
            .checked_sub(1)
            .ok_or(SessionRejected)?;
        Ok(())
    }
}

/// D082: per-carrier pre-auth state profile. The process-level window/source
/// ceilings of `ProcessPreauthLimits` stay process-owned and unchanged; a
/// profile only selects, inside those ceilings, the state's idle/lifetime
/// deadlines and the per-source response-packet ceiling for its carrier
/// (all states admitted by one carrier share the profile). `idle_timeout_ms`
/// bounds both the pending-negotiation ticket and the retained post-auth
/// (secure) ticket: they are the same state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreauthCarrierProfile {
    pub idle_timeout_ms: u64,
    pub max_lifetime_ms: u64,
    pub response_packets_per_source: usize,
}
impl PreauthCarrierProfile {
    /// D082: the UDP carrier's pre-auth state profile. It is applied by
    /// `admit_carrier(CarrierKind::Udp, …)` — i.e. at every UDP admission
    /// site (`server --transport udp`, `failover-server`,
    /// `endpoint-rebind-server`); TCP admissions are profile-less and keep
    /// the process defaults (1000 ms idle, 4 per-source response packets).
    /// The client retransmits its handshake flight every 450 ms; four
    /// consecutive lost retries (4 × 450 = 1800 ms) must stay inside the
    /// idle window, hence 2000 ms (> the default 1000 ms, which expires
    /// after a single lost 450 ms retry). Lifetime stays the 5000 ms default
    /// ceiling; the per-source response-packet ceiling matches the UDP
    /// per-ticket response ceiling 12.
    pub const UDP: Self = Self {
        idle_timeout_ms: 2000,
        max_lifetime_ms: 5000,
        response_packets_per_source: 12,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessPreauthLimits {
    pub max_states_per_source: usize,
    pub max_states_global: usize,
    pub max_memory_per_state: usize,
    pub max_memory_global: usize,
    pub max_queue_per_source: usize,
    pub max_queue_global: usize,
    pub max_input_bytes_per_source: usize,
    pub max_input_packets_per_source: usize,
    pub max_input_bytes_per_window: usize,
    pub max_input_packets_per_window: usize,
    pub max_work_per_packet: usize,
    pub max_work_per_source: usize,
    pub max_work_per_window: usize,
    pub max_response_bytes_per_source: usize,
    pub max_response_packets_per_source: usize,
    pub max_response_bytes_per_window: usize,
    pub max_response_packets_per_window: usize,
    pub admission_window_ms: u64,
    pub idle_timeout_ms: u64,
    pub max_lifetime_ms: u64,
    pub response_send_deadline_ms: u64,
}
impl Default for ProcessPreauthLimits {
    fn default() -> Self {
        Self {
            max_states_per_source: 8,
            max_states_global: 1024,
            max_memory_per_state: 16 * 1024,
            max_memory_global: 16 * 1024 * 1024,
            max_queue_per_source: 4,
            max_queue_global: 256,
            max_input_bytes_per_source: 64 * 1024,
            max_input_packets_per_source: 64,
            max_input_bytes_per_window: 8 * 1024 * 1024,
            max_input_packets_per_window: 8192,
            max_work_per_packet: 4096,
            max_work_per_source: 131_072,
            max_work_per_window: 1_048_576,
            max_response_bytes_per_source: 2048,
            max_response_packets_per_source: 4,
            max_response_bytes_per_window: 256 * 1024,
            max_response_packets_per_window: 512,
            admission_window_ms: 1000,
            idle_timeout_ms: 1000,
            max_lifetime_ms: 5000,
            response_send_deadline_ms: 100,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PreauthStateId(pub u64);

/// One-shot ownership of a staged logical input record. Header and body
/// extensions share one packet ownership and one cumulative work ceiling.
#[derive(Debug)]
pub struct PreauthInputRecordPermit {
    state_id: PreauthStateId,
    source: Vec<u8>,
    work_units: usize,
    active: bool,
}

/// One-shot ownership of a charged unauthenticated response send attempt.
/// It must be explicitly completed, suppressed, or abandoned through its issuing
/// controller; dropping it leaves pending ownership until release or expiry.
#[derive(Debug)]
#[must_use = "a charged pre-auth response must be completed or explicitly abandoned"]
pub struct PreauthResponsePermit {
    controller_id: u64,
    attempt_id: u64,
    state_id: PreauthStateId,
    admitted_at_ms: u64,
    deadline_ms: u64,
}

/// One-shot ownership of a pending unauthenticated queue entry.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "a pending pre-auth queue reservation must be completed or abandoned"]
pub struct PreauthQueuePermit {
    state_id: PreauthStateId,
}

impl PreauthResponsePermit {
    pub fn admitted_at_ms(&self) -> u64 {
        self.admitted_at_ms
    }

    pub fn deadline_ms(&self) -> u64 {
        self.deadline_ms
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProcessPreauthState {
    source: Vec<u8>,
    memory_bytes: usize,
    queued: usize,
    created_at_ms: u64,
    last_progress_ms: u64,
    pending_response: Option<u64>,
    rejected: bool,
    profile: PreauthCarrierProfile,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ProcessPreauthSource {
    states: usize,
    queued: usize,
    input_bytes: usize,
    input_packets: usize,
    work_units: usize,
    response_bytes: usize,
    response_packets: usize,
}

/// Process-owned admission accounting for unauthenticated work. Source keys are
/// opaque bounded caller projections; raw addresses or identities need not be
/// retained. Charges are atomic and happen before the protected operation.
pub struct ProcessPreauthAdmission {
    limits: ProcessPreauthLimits,
    controller_id: u64,
    next_id: u64,
    next_response_attempt: u64,
    states: BTreeMap<PreauthStateId, ProcessPreauthState>,
    sources: BTreeMap<Vec<u8>, ProcessPreauthSource>,
    memory_bytes: usize,
    queued: usize,
    window_started_ms: u64,
    input_bytes: usize,
    input_packets: usize,
    work_units: usize,
    response_bytes: usize,
    response_packets: usize,
}

impl std::fmt::Debug for ProcessPreauthAdmission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessPreauthAdmission")
            .field("live_states", &self.states.len())
            .field("source_count", &self.sources.len())
            .field("memory_bytes", &self.memory_bytes)
            .field("queued", &self.queued)
            .field("window_input_bytes", &self.input_bytes)
            .field("window_input_packets", &self.input_packets)
            .field("window_work_units", &self.work_units)
            .field("window_response_bytes", &self.response_bytes)
            .field("window_response_packets", &self.response_packets)
            .finish()
    }
}

impl ProcessPreauthAdmission {
    pub fn new(limits: ProcessPreauthLimits, now_ms: u64) -> Result<Self, SessionRejected> {
        if limits.max_states_per_source == 0
            || limits.max_states_global == 0
            || limits.max_states_per_source > limits.max_states_global
            || limits.max_memory_per_state == 0
            || limits.max_memory_global == 0
            || limits.max_memory_per_state > limits.max_memory_global
            || limits.max_queue_per_source == 0
            || limits.max_queue_global == 0
            || limits.max_queue_per_source > limits.max_queue_global
            || limits.max_input_bytes_per_source == 0
            || limits.max_input_packets_per_source == 0
            || limits.max_input_bytes_per_window == 0
            || limits.max_input_packets_per_window == 0
            || limits.max_work_per_packet == 0
            || limits.max_work_per_source == 0
            || limits.max_work_per_window == 0
            || limits.max_response_bytes_per_source == 0
            || limits.max_response_packets_per_source == 0
            || limits.max_response_bytes_per_window == 0
            || limits.max_response_packets_per_window == 0
            || limits.admission_window_ms == 0
            || limits.idle_timeout_ms == 0
            || limits.idle_timeout_ms > limits.max_lifetime_ms
            || limits.max_lifetime_ms == 0
            || limits.response_send_deadline_ms == 0
            || limits.response_send_deadline_ms > limits.max_lifetime_ms
        {
            return Err(SessionRejected);
        }
        // fetch_update was renamed try_update on newer stable toolchains
        // (2026-10) and the rename is deprecated-as-error under -D warnings;
        // a plain CAS loop compiles on every version and needs no cfg gate.
        let mut current = NEXT_PREAUTH_CONTROLLER_ID.load(Ordering::Relaxed);
        let controller_id = loop {
            let Some(next) = current.checked_add(1) else {
                return Err(SessionRejected);
            };
            match NEXT_PREAUTH_CONTROLLER_ID.compare_exchange(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break current,
                Err(observed) => current = observed,
            }
        };
        Ok(Self {
            limits,
            controller_id,
            next_id: 0,
            next_response_attempt: 0,
            states: BTreeMap::new(),
            sources: BTreeMap::new(),
            memory_bytes: 0,
            queued: 0,
            window_started_ms: now_ms,
            input_bytes: 0,
            input_packets: 0,
            work_units: 0,
            response_bytes: 0,
            response_packets: 0,
        })
    }

    fn reject(&mut self, id: PreauthStateId) {
        if let Some(state) = self.states.get_mut(&id) {
            state.rejected = true;
        }
    }

    /// Idempotently marks an existing logical pre-auth state terminal.
    pub fn reject_state(&mut self, id: PreauthStateId) {
        self.reject(id);
    }

    fn refresh_window(&mut self, now_ms: u64) -> Result<(), SessionRejected> {
        if now_ms < self.window_started_ms {
            return Err(SessionRejected);
        }
        if now_ms - self.window_started_ms >= self.limits.admission_window_ms {
            self.window_started_ms = now_ms;
            self.input_bytes = 0;
            self.input_packets = 0;
            self.work_units = 0;
            self.response_bytes = 0;
            self.response_packets = 0;
        }
        Ok(())
    }

    fn live(
        &self,
        id: PreauthStateId,
        now_ms: u64,
    ) -> Result<&ProcessPreauthState, SessionRejected> {
        let state = self.states.get(&id).ok_or(SessionRejected)?;
        if state.rejected
            || now_ms < state.created_at_ms
            || now_ms < state.last_progress_ms
            || now_ms - state.last_progress_ms >= state.profile.idle_timeout_ms
            || now_ms - state.created_at_ms >= state.profile.max_lifetime_ms
        {
            return Err(SessionRejected);
        }
        Ok(state)
    }

    fn default_carrier_profile(&self) -> PreauthCarrierProfile {
        PreauthCarrierProfile {
            idle_timeout_ms: self.limits.idle_timeout_ms,
            max_lifetime_ms: self.limits.max_lifetime_ms,
            response_packets_per_source: self.limits.max_response_packets_per_source,
        }
    }

    pub fn admit_state(
        &mut self,
        source: &[u8],
        memory_bytes: usize,
        now_ms: u64,
    ) -> Result<PreauthStateId, SessionRejected> {
        let profile = self.default_carrier_profile();
        self.admit_state_with_profile(source, memory_bytes, now_ms, profile)
    }

    /// D082: admit one state under an explicit per-carrier profile. The
    /// profile is validated against the process-owned ceilings and can only
    /// select deadlines/packet ceilings *inside* them (`idle ≤ lifetime ≤
    /// ProcessPreauthLimits::max_lifetime_ms`; `1 ≤ per-source response
    /// packets ≤ max_response_packets_per_window`). Window counters, byte
    /// ceilings and every other process limit are unchanged and shared.
    pub fn admit_state_with_profile(
        &mut self,
        source: &[u8],
        memory_bytes: usize,
        now_ms: u64,
        profile: PreauthCarrierProfile,
    ) -> Result<PreauthStateId, SessionRejected> {
        self.refresh_window(now_ms)?;
        if profile.idle_timeout_ms == 0
            || profile.idle_timeout_ms > profile.max_lifetime_ms
            || profile.max_lifetime_ms == 0
            || profile.max_lifetime_ms > self.limits.max_lifetime_ms
            || self.limits.response_send_deadline_ms > profile.max_lifetime_ms
            || profile.response_packets_per_source == 0
            || profile.response_packets_per_source > self.limits.max_response_packets_per_window
        {
            return Err(SessionRejected);
        }
        if source.is_empty()
            || source.len() > 256
            || memory_bytes == 0
            || memory_bytes > self.limits.max_memory_per_state
            || self.states.len() >= self.limits.max_states_global
            || self.sources.get(source).map_or(0, |usage| usage.states)
                >= self.limits.max_states_per_source
            || self
                .memory_bytes
                .checked_add(memory_bytes)
                .ok_or(SessionRejected)?
                > self.limits.max_memory_global
        {
            return Err(SessionRejected);
        }
        let id = PreauthStateId(self.next_id);
        self.next_id = self.next_id.checked_add(1).ok_or(SessionRejected)?;
        self.states.insert(
            id,
            ProcessPreauthState {
                source: source.to_vec(),
                memory_bytes,
                queued: 0,
                created_at_ms: now_ms,
                last_progress_ms: now_ms,
                pending_response: None,
                rejected: false,
                profile,
            },
        );
        self.memory_bytes += memory_bytes;
        self.sources.entry(source.to_vec()).or_default().states += 1;
        Ok(id)
    }

    pub fn begin_input_record(
        &mut self,
        id: PreauthStateId,
        bytes: usize,
        work_units: usize,
        now_ms: u64,
    ) -> Result<PreauthInputRecordPermit, SessionRejected> {
        let result = self.begin_input_record_checked(id, bytes, work_units, now_ms);
        if result.is_err() {
            self.reject(id);
        }
        result
    }

    fn begin_input_record_checked(
        &mut self,
        id: PreauthStateId,
        bytes: usize,
        work_units: usize,
        now_ms: u64,
    ) -> Result<PreauthInputRecordPermit, SessionRejected> {
        self.refresh_window(now_ms)?;
        if work_units > self.limits.max_work_per_packet {
            return Err(SessionRejected);
        }
        let source = self.live(id, now_ms)?.source.clone();
        let usage = self.sources.get(&source).ok_or(SessionRejected)?;
        let sb = usage
            .input_bytes
            .checked_add(bytes)
            .ok_or(SessionRejected)?;
        let sp = usage.input_packets.checked_add(1).ok_or(SessionRejected)?;
        let sw = usage
            .work_units
            .checked_add(work_units)
            .ok_or(SessionRejected)?;
        let ib = self.input_bytes.checked_add(bytes).ok_or(SessionRejected)?;
        let ip = self.input_packets.checked_add(1).ok_or(SessionRejected)?;
        let iw = self
            .work_units
            .checked_add(work_units)
            .ok_or(SessionRejected)?;
        if sb > self.limits.max_input_bytes_per_source
            || sp > self.limits.max_input_packets_per_source
            || sw > self.limits.max_work_per_source
            || ib > self.limits.max_input_bytes_per_window
            || ip > self.limits.max_input_packets_per_window
            || iw > self.limits.max_work_per_window
        {
            return Err(SessionRejected);
        }
        let u = self.sources.get_mut(&source).ok_or(SessionRejected)?;
        u.input_bytes = sb;
        u.input_packets = sp;
        u.work_units = sw;
        self.input_bytes = ib;
        self.input_packets = ip;
        self.work_units = iw;
        self.states
            .get_mut(&id)
            .ok_or(SessionRejected)?
            .last_progress_ms = now_ms;
        Ok(PreauthInputRecordPermit {
            state_id: id,
            source,
            work_units,
            active: true,
        })
    }

    pub fn extend_input_record(
        &mut self,
        permit: &mut PreauthInputRecordPermit,
        bytes: usize,
        work_units: usize,
        now_ms: u64,
    ) -> Result<(), SessionRejected> {
        if !permit.active {
            self.reject(permit.state_id);
            return Err(SessionRejected);
        }
        let result = self.extend_input_record_checked(permit, bytes, work_units, now_ms);
        if result.is_err() {
            permit.active = false;
            self.reject(permit.state_id);
        }
        result
    }

    fn extend_input_record_checked(
        &mut self,
        permit: &mut PreauthInputRecordPermit,
        bytes: usize,
        work_units: usize,
        now_ms: u64,
    ) -> Result<(), SessionRejected> {
        if work_units
            > self
                .limits
                .max_work_per_packet
                .saturating_sub(permit.work_units)
        {
            return Err(SessionRejected);
        }
        self.refresh_window(now_ms)?;
        self.live(permit.state_id, now_ms)?;
        let usage = self.sources.get(&permit.source).ok_or(SessionRejected)?;
        let sb = usage
            .input_bytes
            .checked_add(bytes)
            .ok_or(SessionRejected)?;
        let sw = usage
            .work_units
            .checked_add(work_units)
            .ok_or(SessionRejected)?;
        let ib = self.input_bytes.checked_add(bytes).ok_or(SessionRejected)?;
        let iw = self
            .work_units
            .checked_add(work_units)
            .ok_or(SessionRejected)?;
        if sb > self.limits.max_input_bytes_per_source
            || sw > self.limits.max_work_per_source
            || ib > self.limits.max_input_bytes_per_window
            || iw > self.limits.max_work_per_window
        {
            return Err(SessionRejected);
        }
        let u = self
            .sources
            .get_mut(&permit.source)
            .ok_or(SessionRejected)?;
        u.input_bytes = sb;
        u.work_units = sw;
        self.input_bytes = ib;
        self.work_units = iw;
        permit.work_units += work_units;
        self.states
            .get_mut(&permit.state_id)
            .ok_or(SessionRejected)?
            .last_progress_ms = now_ms;
        Ok(())
    }

    pub fn complete_input_record(
        &mut self,
        permit: &mut PreauthInputRecordPermit,
        now_ms: u64,
    ) -> Result<(), SessionRejected> {
        if !permit.active {
            return Err(SessionRejected);
        }
        let live = self.live(permit.state_id, now_ms).is_ok();
        if !live {
            permit.active = false;
            self.reject(permit.state_id);
            return Err(SessionRejected);
        }
        permit.active = false;
        Ok(())
    }

    pub fn abandon_input_record(
        &mut self,
        permit: &mut PreauthInputRecordPermit,
        now_ms: u64,
    ) -> Result<(), SessionRejected> {
        if !permit.active {
            return Err(SessionRejected);
        }
        if self.live(permit.state_id, now_ms).is_err() {
            permit.active = false;
            self.reject(permit.state_id);
            return Err(SessionRejected);
        }
        permit.active = false;
        self.reject(permit.state_id);
        Ok(())
    }

    pub fn charge_input(
        &mut self,
        id: PreauthStateId,
        bytes: usize,
        work_units: usize,
        now_ms: u64,
    ) -> Result<(), SessionRejected> {
        let result = self.charge_input_checked(id, bytes, work_units, now_ms);
        if result.is_err() {
            self.reject(id);
        }
        result
    }

    fn charge_input_checked(
        &mut self,
        id: PreauthStateId,
        bytes: usize,
        work_units: usize,
        now_ms: u64,
    ) -> Result<(), SessionRejected> {
        self.refresh_window(now_ms)?;
        let source = self.live(id, now_ms)?.source.clone();
        let usage = self.sources.get(&source).ok_or(SessionRejected)?;
        let source_bytes = usage
            .input_bytes
            .checked_add(bytes)
            .ok_or(SessionRejected)?;
        let source_packets = usage.input_packets.checked_add(1).ok_or(SessionRejected)?;
        let source_work = usage
            .work_units
            .checked_add(work_units)
            .ok_or(SessionRejected)?;
        let input_bytes = self.input_bytes.checked_add(bytes).ok_or(SessionRejected)?;
        let input_packets = self.input_packets.checked_add(1).ok_or(SessionRejected)?;
        let work = self
            .work_units
            .checked_add(work_units)
            .ok_or(SessionRejected)?;
        if work_units > self.limits.max_work_per_packet
            || source_bytes > self.limits.max_input_bytes_per_source
            || source_packets > self.limits.max_input_packets_per_source
            || source_work > self.limits.max_work_per_source
            || input_bytes > self.limits.max_input_bytes_per_window
            || input_packets > self.limits.max_input_packets_per_window
            || work > self.limits.max_work_per_window
        {
            self.reject(id);
            return Err(SessionRejected);
        }
        let usage = self.sources.get_mut(&source).ok_or(SessionRejected)?;
        usage.input_bytes = source_bytes;
        usage.input_packets = source_packets;
        usage.work_units = source_work;
        self.input_bytes = input_bytes;
        self.input_packets = input_packets;
        self.work_units = work;
        self.states
            .get_mut(&id)
            .ok_or(SessionRejected)?
            .last_progress_ms = now_ms;
        Ok(())
    }

    pub fn enqueue(
        &mut self,
        id: PreauthStateId,
        now_ms: u64,
    ) -> Result<PreauthQueuePermit, SessionRejected> {
        let result = self.enqueue_checked(id, now_ms);
        if result.is_err() {
            self.reject(id);
        }
        result
    }

    fn enqueue_checked(
        &mut self,
        id: PreauthStateId,
        now_ms: u64,
    ) -> Result<PreauthQueuePermit, SessionRejected> {
        self.refresh_window(now_ms)?;
        let source = self.live(id, now_ms)?.source.clone();
        let source_queued = self.sources.get(&source).ok_or(SessionRejected)?.queued;
        if source_queued >= self.limits.max_queue_per_source
            || self.queued >= self.limits.max_queue_global
        {
            self.reject(id);
            return Err(SessionRejected);
        }
        self.states.get_mut(&id).ok_or(SessionRejected)?.queued += 1;
        self.sources.get_mut(&source).ok_or(SessionRejected)?.queued += 1;
        self.queued += 1;
        Ok(PreauthQueuePermit { state_id: id })
    }

    pub fn dequeue(&mut self, permit: PreauthQueuePermit) -> Result<(), SessionRejected> {
        let state = self
            .states
            .get_mut(&permit.state_id)
            .ok_or(SessionRejected)?;
        if state.queued == 0 {
            return Err(SessionRejected);
        }
        let source = state.source.clone();
        state.queued -= 1;
        self.sources.get_mut(&source).ok_or(SessionRejected)?.queued -= 1;
        self.queued -= 1;
        Ok(())
    }

    pub fn charge_response(
        &mut self,
        id: PreauthStateId,
        bytes: usize,
        now_ms: u64,
    ) -> Result<PreauthResponsePermit, SessionRejected> {
        let result = self.charge_response_checked(id, bytes, now_ms);
        if result.is_err() {
            self.reject(id);
        }
        result
    }

    fn charge_response_checked(
        &mut self,
        id: PreauthStateId,
        bytes: usize,
        now_ms: u64,
    ) -> Result<PreauthResponsePermit, SessionRejected> {
        self.refresh_window(now_ms)?;
        let state = self.live(id, now_ms)?;
        if state.pending_response.is_some() {
            return Err(SessionRejected);
        }
        let source = state.source.clone();
        let profile = state.profile;
        let idle_deadline_ms = state
            .last_progress_ms
            .checked_add(profile.idle_timeout_ms)
            .ok_or(SessionRejected)?;
        let lifetime_deadline_ms = state
            .created_at_ms
            .checked_add(profile.max_lifetime_ms)
            .ok_or(SessionRejected)?;
        let attempt_id = self.next_response_attempt;
        let next_attempt = attempt_id.checked_add(1).ok_or(SessionRejected)?;
        let usage = self.sources.get(&source).ok_or(SessionRejected)?;
        let source_bytes = usage
            .response_bytes
            .checked_add(bytes)
            .ok_or(SessionRejected)?;
        let source_packets = usage
            .response_packets
            .checked_add(1)
            .ok_or(SessionRejected)?;
        let response_bytes = self
            .response_bytes
            .checked_add(bytes)
            .ok_or(SessionRejected)?;
        let response_packets = self
            .response_packets
            .checked_add(1)
            .ok_or(SessionRejected)?;
        if source_bytes > self.limits.max_response_bytes_per_source
            || source_packets > profile.response_packets_per_source
            || response_bytes > self.limits.max_response_bytes_per_window
            || response_packets > self.limits.max_response_packets_per_window
        {
            self.reject(id);
            return Err(SessionRejected);
        }
        let response_deadline_ms = now_ms
            .checked_add(self.limits.response_send_deadline_ms)
            .ok_or(SessionRejected)?;
        let deadline_ms = response_deadline_ms
            .min(idle_deadline_ms)
            .min(lifetime_deadline_ms);
        let usage = self.sources.get_mut(&source).ok_or(SessionRejected)?;
        usage.response_bytes = source_bytes;
        usage.response_packets = source_packets;
        self.response_bytes = response_bytes;
        self.response_packets = response_packets;
        self.next_response_attempt = next_attempt;
        self.states
            .get_mut(&id)
            .ok_or(SessionRejected)?
            .pending_response = Some(attempt_id);
        Ok(PreauthResponsePermit {
            controller_id: self.controller_id,
            attempt_id,
            state_id: id,
            admitted_at_ms: now_ms,
            deadline_ms,
        })
    }

    /// Permanently abandons a charged response attempt. Accounting remains
    /// charged and the logical pre-auth state cannot be reused.
    pub fn abandon_response(
        &mut self,
        permit: PreauthResponsePermit,
    ) -> Result<(), SessionRejected> {
        if permit.controller_id != self.controller_id {
            return Err(SessionRejected);
        }
        let state = self
            .states
            .get_mut(&permit.state_id)
            .ok_or(SessionRejected)?;
        if state.pending_response != Some(permit.attempt_id) {
            return Err(SessionRejected);
        }
        state.pending_response = None;
        state.rejected = true;
        Ok(())
    }

    /// Completes one bounded send attempt. The D019 deadline is inclusive: an
    /// attempt completed at exactly 100 ms is accepted; 101 ms is late.
    pub fn complete_response(
        &mut self,
        permit: PreauthResponsePermit,
        now_ms: u64,
    ) -> Result<(), SessionRejected> {
        let id = permit.state_id;
        let controller_matches = permit.controller_id == self.controller_id;
        let result = self.complete_response_checked(permit, now_ms);
        if result.is_err() && controller_matches {
            self.reject(id);
        }
        result
    }

    fn complete_response_checked(
        &mut self,
        permit: PreauthResponsePermit,
        now_ms: u64,
    ) -> Result<(), SessionRejected> {
        if permit.controller_id != self.controller_id {
            return Err(SessionRejected);
        }
        let state = self.live(permit.state_id, now_ms)?;
        if state.pending_response != Some(permit.attempt_id)
            || now_ms < permit.admitted_at_ms
            || now_ms > permit.deadline_ms
        {
            return Err(SessionRejected);
        }
        self.states
            .get_mut(&permit.state_id)
            .ok_or(SessionRejected)?
            .pending_response = None;
        Ok(())
    }

    pub fn release(&mut self, id: PreauthStateId) -> Result<(), SessionRejected> {
        let state = self.states.remove(&id).ok_or(SessionRejected)?;
        self.memory_bytes -= state.memory_bytes;
        self.queued -= state.queued;
        let remove_source = {
            let usage = self.sources.get_mut(&state.source).ok_or(SessionRejected)?;
            usage.states -= 1;
            usage.queued -= state.queued;
            usage.states == 0
        };
        if remove_source {
            self.sources.remove(&state.source);
        }
        Ok(())
    }

    pub fn expire_states(&mut self, now_ms: u64) -> Result<Vec<PreauthStateId>, SessionRejected> {
        if now_ms < self.window_started_ms {
            return Err(SessionRejected);
        }
        let expired: Vec<_> = self
            .states
            .iter()
            .filter_map(|(id, state)| {
                (now_ms >= state.created_at_ms
                    && now_ms >= state.last_progress_ms
                    && (now_ms - state.last_progress_ms >= state.profile.idle_timeout_ms
                        || now_ms - state.created_at_ms >= state.profile.max_lifetime_ms))
                    .then_some(*id)
            })
            .collect();
        for id in &expired {
            self.release(*id)?;
        }
        Ok(expired)
    }

    pub fn expire(&mut self, now_ms: u64) -> Result<usize, SessionRejected> {
        Ok(self.expire_states(now_ms)?.len())
    }

    pub fn live_states(&self) -> usize {
        self.states.len()
    }
    pub fn memory_bytes(&self) -> usize {
        self.memory_bytes
    }
    pub fn queued(&self) -> usize {
        self.queued
    }

    pub fn response_accounting(&self) -> (usize, usize) {
        (self.response_bytes, self.response_packets)
    }
}

#[cfg(test)]
mod preauth_tests {
    use super::session_tests::pair;
    use super::*;
    #[test]
    fn response_requires_charged_input_and_respects_amplification() {
        let mut b = PreauthBudget::new(PreauthLimits::default()).unwrap();
        assert_eq!(b.charge_response(1), Err(SessionRejected));
        b.charge_input(10).unwrap();
        assert_eq!(b.charge_response(30), Ok(()));
        assert_eq!(b.charge_response(1), Err(SessionRejected));
    }
    #[test]
    fn staged_input_record_terminal_paths_are_one_shot() {
        let mut budget = PreauthBudget::new(PreauthLimits::default()).unwrap();
        let mut permit = budget.begin_input_record(4).unwrap();
        budget.extend_input_record(&mut permit, 8).unwrap();
        assert_eq!(budget.complete_input_record(&mut permit), Ok(()));
        assert_eq!(
            budget.complete_input_record(&mut permit),
            Err(SessionRejected)
        );
        assert_eq!(
            budget.abandon_input_record(&mut permit),
            Err(SessionRejected)
        );

        let mut abandoned = budget.begin_input_record(1).unwrap();
        assert_eq!(budget.abandon_input_record(&mut abandoned), Ok(()));
        assert_eq!(
            budget.abandon_input_record(&mut abandoned),
            Err(SessionRejected)
        );
        assert_eq!(
            budget.complete_input_record(&mut abandoned),
            Err(SessionRejected)
        );
    }

    #[test]
    fn staged_process_abandon_is_terminal_and_keeps_budget_consumed() {
        let mut admission = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = admission.admit_state(b"staged", 2, 0).unwrap();
        let mut permit = admission.begin_input_record(id, 4, 3, 0).unwrap();
        assert_eq!(admission.abandon_input_record(&mut permit, 0), Ok(()));
        assert_eq!(
            admission.abandon_input_record(&mut permit, 0),
            Err(SessionRejected)
        );
        assert_eq!(
            admission.complete_input_record(&mut permit, 0),
            Err(SessionRejected)
        );
        assert!(admission.begin_input_record(id, 1, 1, 0).is_err());
        assert_eq!(admission.charge_input(id, 1, 1, 0), Err(SessionRejected));
    }

    #[test]
    fn staged_extension_failures_terminalize_permit_and_state() {
        let mut admission = ProcessPreauthAdmission::new(process_limits(), 10).unwrap();
        let backwards = admission.admit_state(b"backwards", 2, 10).unwrap();
        let mut permit = admission.begin_input_record(backwards, 1, 1, 10).unwrap();
        assert_eq!(
            admission.extend_input_record(&mut permit, 1, 1, 9),
            Err(SessionRejected)
        );
        assert!(!permit.active);
        assert!(admission.complete_input_record(&mut permit, 10).is_err());
        assert!(admission.begin_input_record(backwards, 1, 1, 10).is_err());

        let mut limits = process_limits();
        limits.max_work_per_packet = 2;
        let mut admission = ProcessPreauthAdmission::new(limits, 0).unwrap();
        let limited = admission.admit_state(b"limited", 2, 0).unwrap();
        let mut permit = admission.begin_input_record(limited, 1, 2, 0).unwrap();
        assert!(admission.extend_input_record(&mut permit, 1, 1, 0).is_err());
        assert!(!permit.active);
        assert!(admission.complete_input_record(&mut permit, 0).is_err());
    }

    #[test]
    fn direct_inner_staged_extension_failure_is_not_retryable() {
        let mut budget = PreauthBudget::new(PreauthLimits {
            max_input_bytes: 4,
            ..PreauthLimits::default()
        })
        .unwrap();
        let mut permit = budget.begin_input_record(4).unwrap();
        assert!(budget.extend_input_record(&mut permit, 1).is_err());
        assert!(budget.extend_input_record(&mut permit, 0).is_err());
        assert!(budget.complete_input_record(&mut permit).is_err());
    }

    #[test]
    fn rejected_charge_is_atomic() {
        let mut b = PreauthBudget::new(PreauthLimits {
            max_input_bytes: 4,
            max_input_packets: 1,
            max_response_bytes: 12,
            max_response_packets: 1,
        })
        .unwrap();
        assert_eq!(b.charge_input(5), Err(SessionRejected));
        b.charge_input(4).unwrap();
        b.charge_response(12).unwrap();
        assert_eq!(b.charge_response(1), Err(SessionRejected));
    }
    fn process_limits() -> ProcessPreauthLimits {
        ProcessPreauthLimits {
            max_states_per_source: 1,
            max_states_global: 2,
            max_memory_per_state: 4,
            max_memory_global: 6,
            max_queue_per_source: 1,
            max_queue_global: 1,
            max_input_bytes_per_source: 4,
            max_input_packets_per_source: 2,
            max_input_bytes_per_window: 4,
            max_input_packets_per_window: 2,
            max_work_per_packet: 5,
            max_work_per_source: 5,
            max_work_per_window: 5,
            max_response_bytes_per_source: 3,
            max_response_packets_per_source: 1,
            max_response_bytes_per_window: 3,
            max_response_packets_per_window: 1,
            admission_window_ms: 10,
            idle_timeout_ms: 200,
            max_lifetime_ms: 200,
            response_send_deadline_ms: 100,
        }
    }

    #[test]
    fn preauth_limits_consistency_laws_and_zero_guards_are_exact() {
        let base = process_limits();
        // The base is itself valid, and it contains two equalities (queue
        // per-source == global, idle timeout == max lifetime), so the laws are
        // inclusive bounds rather than strict ones.
        assert!(ProcessPreauthAdmission::new(base, 0).is_ok());
        assert_eq!(base.max_queue_per_source, base.max_queue_global);
        assert_eq!(base.idle_timeout_ms, base.max_lifetime_ms);

        // Each per-source/global pairing is a law that must hold.
        let laws: [fn(&mut ProcessPreauthLimits); 5] = [
            |l| l.max_states_per_source = l.max_states_global + 1,
            |l| l.max_memory_per_state = l.max_memory_global + 1,
            |l| l.max_queue_per_source = l.max_queue_global + 1,
            |l| l.idle_timeout_ms = l.max_lifetime_ms + 1,
            |l| l.response_send_deadline_ms = l.max_lifetime_ms + 1,
        ];
        for mutate in laws {
            let mut l = base;
            mutate(&mut l);
            assert_eq!(
                ProcessPreauthAdmission::new(l, 0).err(),
                Some(SessionRejected)
            );
        }
        // Zero is refused for the window and rate fields too - a zero window
        // would mean "never roll" and a zero rate would mean "no work at all".
        let guards: [fn(&mut ProcessPreauthLimits); 4] = [
            |l| l.admission_window_ms = 0,
            |l| l.max_work_per_packet = 0,
            |l| l.max_input_bytes_per_window = 0,
            |l| l.max_response_packets_per_window = 0,
        ];
        for mutate in guards {
            let mut l = base;
            mutate(&mut l);
            assert_eq!(
                ProcessPreauthAdmission::new(l, 0).err(),
                Some(SessionRejected)
            );
        }
    }

    #[test]
    fn admit_state_bounds_are_exact() {
        let mut a = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        // A state must reserve something: zero memory is refused.
        assert_eq!(a.admit_state(b"s", 0, 0).err(), Some(SessionRejected));
        // An empty source identity is refused.
        assert_eq!(a.admit_state(b"", 1, 0).err(), Some(SessionRejected));
        // 256 bytes of source identity is legal; 257 is not.
        assert!(a.admit_state(&[7u8; 256], 1, 0).is_ok());
        assert_eq!(
            a.admit_state(&[8u8; 257], 1, 0).err(),
            Some(SessionRejected)
        );
        // The per-state memory ceiling is inclusive.
        let mut b = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        assert!(b.admit_state(b"s", 4, 0).is_ok());
        assert_eq!(b.admit_state(b"t", 5, 0).err(), Some(SessionRejected));
    }

    #[test]
    fn the_first_admitted_state_id_is_zero() {
        let mut a = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        assert_eq!(a.admit_state(b"s", 1, 0).unwrap(), PreauthStateId(0));
        assert_eq!(a.admit_state(b"t", 1, 0).unwrap(), PreauthStateId(1));
    }

    #[test]
    fn releasing_a_state_returns_its_per_source_slot() {
        let mut a = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = a.admit_state(b"same", 1, 0).unwrap();
        assert_eq!(a.admit_state(b"same", 1, 0).err(), Some(SessionRejected));
        a.release(id).unwrap();
        assert_eq!((a.live_states(), a.memory_bytes()), (0, 0));
        // The per-source count really went back down, so the same source can be
        // admitted again.
        assert!(a.admit_state(b"same", 1, 0).is_ok());
    }

    #[test]
    fn window_rollover_releases_the_charged_response_budget() {
        let mut l = process_limits();
        l.admission_window_ms = 10;
        let mut a = ProcessPreauthAdmission::new(l, 0).unwrap();
        let id = a.admit_state(b"s", 1, 0).unwrap();
        a.charge_input(id, 1, 1, 0).unwrap();
        let _ = a.charge_response(id, 1, 0).unwrap();
        assert_eq!(a.response_accounting(), (1, 1));
        // A call at exactly the window width starts a fresh window, and the
        // charged response budget is released with it.
        let _ = a.admit_state(b"t", 1, 10).unwrap();
        assert_eq!(a.response_accounting(), (0, 0));
    }

    #[test]
    fn the_admission_window_starts_at_the_construction_time() {
        let mut l = process_limits();
        l.admission_window_ms = 10;
        l.max_input_bytes_per_source = 1;
        l.max_input_bytes_per_window = 2;
        let mut a = ProcessPreauthAdmission::new(l, 5).unwrap();
        // Two rounds from the same source, released in between so the
        // per-source counter clears each time; the shared window counter is
        // what accumulates.
        for _ in 0..2 {
            let id = a.admit_state(b"s", 1, 5).unwrap();
            a.charge_input(id, 1, 0, 5).unwrap();
            a.release(id).unwrap();
        }
        // At t=10 only five milliseconds have elapsed since construction, so
        // the window must not have rolled and the ceiling still holds.
        let id = a.admit_state(b"s", 1, 10).unwrap();
        assert_eq!(a.charge_input(id, 1, 0, 10).err(), Some(SessionRejected));
    }

    #[test]
    fn live_refuses_the_lifetime_boundary() {
        // Keep the idle clock fresh so only the lifetime limit can be due.
        let mut a = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = a.admit_state(b"s", 1, 0).unwrap();
        a.charge_input(id, 1, 1, 150).unwrap();
        // now == created_at + max_lifetime is already expired (>=), while one
        // millisecond earlier the state is still live.
        assert_eq!(a.charge_input(id, 1, 1, 200).err(), Some(SessionRejected));
        let mut b = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = b.admit_state(b"s", 1, 0).unwrap();
        b.charge_input(id, 1, 1, 150).unwrap();
        assert!(b.charge_input(id, 1, 1, 199).is_ok());
    }

    #[test]
    fn a_clock_reading_before_the_progress_mark_is_refused() {
        let mut a = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = a.admit_state(b"s", 1, 0).unwrap();
        a.charge_input(id, 1, 1, 5).unwrap();
        // A reading before the last progress must be refused rather than
        // treated as a negative idle period.
        assert_eq!(a.charge_input(id, 1, 1, 3).err(), Some(SessionRejected));
    }

    #[test]
    fn dequeuing_returns_the_per_source_queue_slot() {
        let mut l = process_limits();
        l.max_queue_per_source = 1;
        l.max_queue_global = 2;
        let mut a = ProcessPreauthAdmission::new(l, 0).unwrap();
        let id = a.admit_state(b"s", 1, 0).unwrap();
        let first = a.enqueue(id, 0).unwrap();
        assert_eq!(a.queued(), 1);
        a.dequeue(first).unwrap();
        assert_eq!(a.queued(), 0);
        // The per-source slot was genuinely returned, not just the global
        // counter: the same source can reserve again.
        let second = a.enqueue(id, 0).unwrap();
        a.dequeue(second).unwrap();
    }

    #[test]
    fn completing_a_response_checks_the_controller_and_the_admission_instant() {
        // A reading before the instant the response was admitted is refused,
        // and one after the inclusive deadline is refused while the deadline
        // instant itself is accepted.
        let mut a = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = a.admit_state(b"s", 1, 0).unwrap();
        a.charge_input(id, 1, 1, 0).unwrap();
        let p = a.charge_response(id, 1, 10).unwrap();
        assert_eq!(p.admitted_at_ms(), 10);
        assert_eq!(p.deadline_ms(), 110);
        assert_eq!(a.complete_response(p, 5).err(), Some(SessionRejected));

        let mut b = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = b.admit_state(b"s", 1, 0).unwrap();
        b.charge_input(id, 1, 1, 0).unwrap();
        let p = b.charge_response(id, 1, 0).unwrap();
        assert_eq!(p.deadline_ms(), 100);
        assert_eq!(b.complete_response(p, 100), Ok(()));

        let mut c = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = c.admit_state(b"s", 1, 0).unwrap();
        c.charge_input(id, 1, 1, 0).unwrap();
        let p = c.charge_response(id, 1, 0).unwrap();
        assert_eq!(c.complete_response(p, 101).err(), Some(SessionRejected));

        // A permit issued by another controller must be refused even when the
        // foreign state id and attempt id both match a live local one.
        let mut x = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let idx = x.admit_state(b"s", 1, 0).unwrap();
        x.charge_input(idx, 1, 1, 0).unwrap();
        let _own = x.charge_response(idx, 1, 0).unwrap();
        let mut y = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let idy = y.admit_state(b"s", 1, 0).unwrap();
        y.charge_input(idy, 1, 1, 0).unwrap();
        let foreign = y.charge_response(idy, 1, 0).unwrap();
        assert_eq!(x.complete_response(foreign, 0).err(), Some(SessionRejected));
    }

    #[test]
    fn abandoning_a_response_leaves_the_accounting_charged_and_terminal() {
        let mut a = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = a.admit_state(b"s", 1, 0).unwrap();
        a.charge_input(id, 1, 1, 0).unwrap();
        let p = a.charge_response(id, 1, 0).unwrap();
        assert_eq!(a.response_accounting(), (1, 1));
        a.abandon_response(p).unwrap();
        // The charge is not refunded...
        assert_eq!(a.response_accounting(), (1, 1));
        // ...and the logical state is terminal, so it can never send again.
        assert_eq!(a.charge_input(id, 1, 0, 0).err(), Some(SessionRejected));
        assert_eq!(
            a.charge_response(id, 1, 0).map(|_| ()).err(),
            Some(SessionRejected)
        );
        // The state can still be released, which is how the charge is reclaimed.
        a.release(id).unwrap();
        assert_eq!(a.live_states(), 0);

        // A foreign abandon is refused for the same reason a foreign complete is.
        let mut y = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let idy = y.admit_state(b"s", 1, 0).unwrap();
        y.charge_input(idy, 1, 1, 0).unwrap();
        let foreign = y.charge_response(idy, 1, 0).unwrap();
        let mut z = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let idz = z.admit_state(b"s", 1, 0).unwrap();
        z.charge_input(idz, 1, 1, 0).unwrap();
        let _own = z.charge_response(idz, 1, 0).unwrap();
        assert_eq!(z.abandon_response(foreign).err(), Some(SessionRejected));
    }

    #[test]
    fn forged_permits_cannot_complete_or_abandon_a_response() {
        // The ownership checks are exercised with forged permits, since an
        // honest permit is one-shot and always matches its own state.
        let mut a = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = a.admit_state(b"s", 1, 0).unwrap();
        a.charge_input(id, 1, 1, 0).unwrap();
        let _real = a.charge_response(id, 1, 0).unwrap();
        let controller = a.controller_id;
        // Correct controller, wrong attempt id: the pending slot does not match.
        let wrong_attempt = PreauthResponsePermit {
            controller_id: controller,
            attempt_id: 999,
            state_id: id,
            admitted_at_ms: 0,
            deadline_ms: 1_000,
        };
        assert_eq!(
            a.complete_response(wrong_attempt, 0).err(),
            Some(SessionRejected)
        );
        let wrong_attempt = PreauthResponsePermit {
            controller_id: controller,
            attempt_id: 999,
            state_id: id,
            admitted_at_ms: 0,
            deadline_ms: 1_000,
        };
        assert_eq!(
            a.abandon_response(wrong_attempt).err(),
            Some(SessionRejected)
        );
        // A foreign controller id is refused even with the right attempt id.
        let foreign = PreauthResponsePermit {
            controller_id: controller + 1,
            attempt_id: 0,
            state_id: id,
            admitted_at_ms: 0,
            deadline_ms: 1_000,
        };
        assert_eq!(a.complete_response(foreign, 0).err(), Some(SessionRejected));
    }

    #[test]
    fn an_unbacked_queue_reservation_cannot_be_dequeued() {
        let mut a = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = a.admit_state(b"s", 1, 0).unwrap();
        // A forged permit for a state that reserved nothing must be refused
        // rather than decrementing past zero.
        let forged = PreauthQueuePermit { state_id: id };
        assert_eq!(a.dequeue(forged).err(), Some(SessionRejected));
        assert_eq!(a.queued(), 0);
        // The real reservation still works and is released exactly once.
        let real = a.enqueue(id, 0).unwrap();
        assert_eq!(a.queued(), 1);
        a.dequeue(real).unwrap();
        assert_eq!(a.queued(), 0);
    }

    #[test]
    fn abandoning_or_completing_releases_the_pending_response_slot() {
        // The pending slot is private, so this asserts it directly: a slot left
        // set would keep the state from ever sending another response.
        let mut a = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = a.admit_state(b"s", 1, 0).unwrap();
        a.charge_input(id, 1, 1, 0).unwrap();
        assert!(a.states.get(&id).unwrap().pending_response.is_none());
        let p = a.charge_response(id, 1, 0).unwrap();
        assert!(a.states.get(&id).unwrap().pending_response.is_some());
        a.abandon_response(p).unwrap();
        assert!(
            a.states.get(&id).unwrap().pending_response.is_none(),
            "abandon must release the pending slot"
        );

        let mut b = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = b.admit_state(b"s", 1, 0).unwrap();
        b.charge_input(id, 1, 1, 0).unwrap();
        let p = b.charge_response(id, 1, 0).unwrap();
        b.complete_response(p, 0).unwrap();
        assert!(
            b.states.get(&id).unwrap().pending_response.is_none(),
            "complete must release the pending slot"
        );
    }

    #[test]
    fn process_admission_limits_are_atomic_and_source_scoped() {
        let mut admission = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let a = admission.admit_state(b"source-a", 4, 0).unwrap();
        assert_eq!(
            admission.admit_state(b"source-a", 1, 0),
            Err(SessionRejected)
        );
        let b = admission.admit_state(b"source-b", 2, 0).unwrap();
        assert_eq!(admission.live_states(), 2);
        assert_eq!(admission.memory_bytes(), 6);
        assert_eq!(
            admission.admit_state(b"source-c", 1, 0),
            Err(SessionRejected)
        );
        admission.release(b).unwrap();
        assert_eq!(admission.memory_bytes(), 4);
        assert_eq!(admission.live_states(), 1);
        admission.release(a).unwrap();
    }

    #[test]
    fn expiry_atomically_consumes_state_and_pending_queue() {
        let mut admission = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = admission.admit_state(b"source", 2, 0).unwrap();
        let queue = admission.enqueue(id, 0).unwrap();
        assert_eq!((admission.live_states(), admission.queued()), (1, 1));
        assert_eq!(admission.expire_states(200).unwrap(), vec![id]);
        assert_eq!((admission.live_states(), admission.queued()), (0, 0));
        assert_eq!(admission.dequeue(queue), Err(SessionRejected));
        assert_eq!(admission.release(id), Err(SessionRejected));
    }

    #[test]
    fn queue_expiry_boundaries_release_state_memory_and_ownership_once() {
        let mut limits = process_limits();
        limits.max_states_per_source = 2;
        limits.max_states_global = 4;
        limits.max_memory_global = 16;
        limits.max_queue_per_source = 2;
        limits.max_queue_global = 4;
        limits.idle_timeout_ms = 1_000;
        limits.max_lifetime_ms = 5_000;
        let mut admission = ProcessPreauthAdmission::new(limits, 0).unwrap();

        let idle = admission.admit_state(b"idle", 2, 0).unwrap();
        let idle_queue = admission.enqueue(idle, 0).unwrap();
        assert!(admission.expire_states(999).unwrap().is_empty());
        assert_eq!(admission.expire_states(1_000).unwrap(), vec![idle]);
        assert_eq!(admission.dequeue(idle_queue), Err(SessionRejected));
        assert_eq!(
            (
                admission.live_states(),
                admission.memory_bytes(),
                admission.queued()
            ),
            (0, 0, 0)
        );

        let lifetime = admission.admit_state(b"lifetime", 2, 0).unwrap();
        let lifetime_queue = admission.enqueue(lifetime, 0).unwrap();
        admission
            .states
            .get_mut(&lifetime)
            .unwrap()
            .last_progress_ms = 4_999;
        assert!(admission.expire_states(4_999).unwrap().is_empty());
        assert_eq!(admission.expire_states(5_000).unwrap(), vec![lifetime]);
        assert_eq!(admission.dequeue(lifetime_queue), Err(SessionRejected));
        assert_eq!(admission.release(lifetime), Err(SessionRejected));
        assert_eq!(
            (
                admission.live_states(),
                admission.memory_bytes(),
                admission.queued()
            ),
            (0, 0, 0)
        );
    }

    #[test]
    fn queue_promotion_and_cancellation_release_exactly_once() {
        let mut limits = process_limits();
        limits.max_states_global = 4;
        limits.max_memory_global = 16;
        limits.max_queue_global = 4;
        let mut admission = ProcessPreauthAdmission::new(limits, 0).unwrap();
        for source in [b"promote".as_slice(), b"cancel".as_slice()] {
            let id = admission.admit_state(source, 2, 0).unwrap();
            let queue = admission.enqueue(id, 0).unwrap();
            admission.dequeue(queue).unwrap();
            admission.release(id).unwrap();
        }
        assert_eq!(
            (
                admission.live_states(),
                admission.memory_bytes(),
                admission.queued()
            ),
            (0, 0, 0)
        );
    }

    #[test]
    fn queue_source_and_global_max_plus_one_fail_closed() {
        let mut source_limits = process_limits();
        source_limits.max_states_per_source = 2;
        source_limits.max_states_global = 3;
        source_limits.max_memory_global = 12;
        source_limits.max_queue_per_source = 1;
        source_limits.max_queue_global = 2;
        let mut admission = ProcessPreauthAdmission::new(source_limits, 0).unwrap();
        let first = admission.admit_state(b"same", 2, 0).unwrap();
        let first_queue = admission.enqueue(first, 0).unwrap();
        let second = admission.admit_state(b"same", 2, 0).unwrap();
        assert_eq!(admission.enqueue(second, 0), Err(SessionRejected));
        assert_eq!(admission.queued(), 1);
        admission.dequeue(first_queue).unwrap();
        admission.release(first).unwrap();
        admission.release(second).unwrap();

        let mut global_limits = process_limits();
        global_limits.max_states_global = 3;
        global_limits.max_memory_global = 12;
        global_limits.max_queue_global = 2;
        let mut admission = ProcessPreauthAdmission::new(global_limits, 0).unwrap();
        let a = admission.admit_state(b"a", 2, 0).unwrap();
        let b = admission.admit_state(b"b", 2, 0).unwrap();
        let c = admission.admit_state(b"c", 2, 0).unwrap();
        let qa = admission.enqueue(a, 0).unwrap();
        let qb = admission.enqueue(b, 0).unwrap();
        assert_eq!(admission.enqueue(c, 0), Err(SessionRejected));
        assert_eq!(admission.queued(), 2);
        admission.dequeue(qa).unwrap();
        admission.dequeue(qb).unwrap();
        admission.release(a).unwrap();
        admission.release(b).unwrap();
        admission.release(c).unwrap();
        assert_eq!(
            (
                admission.live_states(),
                admission.memory_bytes(),
                admission.queued()
            ),
            (0, 0, 0)
        );
    }

    #[test]
    fn state_associated_clock_and_deadline_failures_are_terminal() {
        let mut admission = ProcessPreauthAdmission::new(process_limits(), 10).unwrap();
        let backwards = admission.admit_state(b"backwards", 2, 10).unwrap();
        assert_eq!(
            admission.charge_input(backwards, 1, 1, 9),
            Err(SessionRejected)
        );
        assert_eq!(
            admission.charge_input(backwards, 1, 1, 20),
            Err(SessionRejected)
        );

        let mut limits = process_limits();
        limits.idle_timeout_ms = u64::MAX;
        limits.max_lifetime_ms = u64::MAX;
        let mut admission = ProcessPreauthAdmission::new(limits, u64::MAX - 50).unwrap();
        let overflow = admission
            .admit_state(b"overflow", 2, u64::MAX - 50)
            .unwrap();
        admission
            .charge_input(overflow, 1, 1, u64::MAX - 50)
            .unwrap();
        assert!(matches!(
            admission.charge_response(overflow, 1, u64::MAX - 50),
            Err(SessionRejected)
        ));
        assert_eq!(
            admission.enqueue(overflow, u64::MAX - 40),
            Err(SessionRejected)
        );
    }

    #[test]
    fn response_permit_is_controller_bound_and_one_pending_per_state() {
        let mut first = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let mut second = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let first_id = first.admit_state(b"first", 2, 0).unwrap();
        let second_id = second.admit_state(b"second", 2, 0).unwrap();
        assert_eq!(first_id, second_id);
        first.charge_input(first_id, 1, 1, 0).unwrap();
        second.charge_input(second_id, 1, 1, 0).unwrap();
        let cross = first.charge_response(first_id, 1, 0).unwrap();
        assert_eq!(second.complete_response(cross, 0), Err(SessionRejected));
        assert!(second.charge_response(second_id, 1, 0).is_ok());

        let mut admission = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = admission.admit_state(b"pending", 2, 0).unwrap();
        admission.charge_input(id, 1, 1, 0).unwrap();
        let permit = admission.charge_response(id, 1, 0).unwrap();
        assert!(matches!(
            admission.charge_response(id, 1, 0),
            Err(SessionRejected)
        ));
        assert_eq!(admission.complete_response(permit, 0), Err(SessionRejected));
    }

    #[test]
    fn response_permit_deadline_is_capped_by_state_boundaries() {
        let mut limits = process_limits();
        limits.idle_timeout_ms = 50;
        limits.max_lifetime_ms = 100;
        limits.response_send_deadline_ms = 60;
        let mut admission = ProcessPreauthAdmission::new(limits, 0).unwrap();
        let id = admission.admit_state(b"source", 2, 0).unwrap();
        admission.charge_input(id, 1, 1, 0).unwrap();
        let permit = admission.charge_response(id, 1, 0).unwrap();
        assert_eq!(permit.deadline_ms(), 50);
        assert_eq!(
            admission.complete_response(permit, 50),
            Err(SessionRejected)
        );
    }

    #[test]
    fn response_send_permit_has_deterministic_inclusive_deadline() {
        for (elapsed, expected) in [(99, Ok(())), (100, Ok(())), (101, Err(SessionRejected))] {
            let mut admission = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
            let id = admission.admit_state(b"source", 2, 0).unwrap();
            admission.charge_input(id, 1, 1, 0).unwrap();
            let permit = admission.charge_response(id, 1, 0).unwrap();
            assert_eq!(permit.admitted_at_ms(), 0);
            assert_eq!(permit.deadline_ms(), 100);
            assert_eq!(admission.complete_response(permit, elapsed), expected);
            admission.release(id).unwrap();
        }
    }

    #[test]
    fn rejected_global_window_state_cannot_revive_after_rollover() {
        let mut limits = process_limits();
        limits.max_input_bytes_per_window = 1;
        limits.max_input_packets_per_window = 1;
        limits.max_work_per_window = 1;
        let mut admission = ProcessPreauthAdmission::new(limits, 0).unwrap();
        let id = admission.admit_state(b"source", 2, 0).unwrap();
        admission.charge_input(id, 1, 1, 0).unwrap();
        assert_eq!(admission.charge_input(id, 1, 1, 1), Err(SessionRejected));
        assert_eq!(admission.charge_input(id, 1, 1, 10), Err(SessionRejected));
        admission.release(id).unwrap();
    }

    #[test]
    fn default_candidate_state_queue_and_response_boundaries_reject_first_excess() {
        let limits = ProcessPreauthLimits::default();
        let mut admission = ProcessPreauthAdmission::new(limits, 0).unwrap();
        let mut states = Vec::new();
        for index in 0..limits.max_states_global {
            states.push(admission.admit_state(&index.to_be_bytes(), 1, 0).unwrap());
        }
        assert_eq!(admission.live_states(), limits.max_states_global);
        assert_eq!(
            admission.admit_state(b"global-excess", 1, 0),
            Err(SessionRejected)
        );
        for state in states {
            admission.release(state).unwrap();
        }

        let mut admission = ProcessPreauthAdmission::new(limits, 0).unwrap();
        let mut same_source = Vec::new();
        for _ in 0..limits.max_states_per_source {
            same_source.push(admission.admit_state(b"same-source", 1, 0).unwrap());
        }
        assert_eq!(
            admission.admit_state(b"same-source", 1, 0),
            Err(SessionRejected)
        );
        for state in same_source {
            admission.release(state).unwrap();
        }

        let mut admission = ProcessPreauthAdmission::new(limits, 0).unwrap();
        let mut queued = Vec::new();
        let mut queue_permits = Vec::new();
        for index in 0..=limits.max_queue_global {
            let source = (index as u64).to_be_bytes();
            let state = admission.admit_state(&source, 1, 0).unwrap();
            if index < limits.max_queue_global {
                queue_permits.push(admission.enqueue(state, 0).unwrap());
            } else {
                assert!(matches!(admission.enqueue(state, 0), Err(SessionRejected)));
            }
            queued.push(state);
        }
        assert_eq!(admission.queued(), limits.max_queue_global);
        for permit in queue_permits {
            admission.dequeue(permit).unwrap();
        }
        for state in queued {
            admission.release(state).unwrap();
        }

        let mut admission = ProcessPreauthAdmission::new(limits, 0).unwrap();
        let first = admission.admit_state(b"responses", 1, 0).unwrap();
        let excess = admission.admit_state(b"responses", 1, 0).unwrap();
        admission.charge_input(first, 2048, 1, 0).unwrap();
        for _ in 0..3 {
            let permit = admission.charge_response(first, 512, 0).unwrap();
            admission.complete_response(permit, 0).unwrap();
        }
        let abandoned = admission.charge_response(first, 512, 0).unwrap();
        admission.abandon_response(abandoned).unwrap();
        assert_eq!(admission.response_accounting(), (2048, 4));
        assert!(matches!(
            admission.charge_response(excess, 1, 0),
            Err(SessionRejected)
        ));
        assert_eq!(admission.response_accounting(), (2048, 4));
        admission.release(first).unwrap();
        admission.release(excess).unwrap();
    }

    #[test]
    fn bounded_response_attempts_never_exceed_configured_accounting() {
        let limits = process_limits();
        let mut admission = ProcessPreauthAdmission::new(limits, 0).unwrap();
        let first = admission.admit_state(b"first", 2, 0).unwrap();
        admission.charge_input(first, 1, 1, 0).unwrap();
        let permit = admission.charge_response(first, 3, 0).unwrap();
        assert_eq!(admission.response_accounting(), (3, 1));
        admission.abandon_response(permit).unwrap();
        assert_eq!(admission.response_accounting(), (3, 1));
        admission.release(first).unwrap();

        let second = admission.admit_state(b"second", 2, 0).unwrap();
        admission.charge_input(second, 1, 1, 0).unwrap();
        assert!(matches!(
            admission.charge_response(second, 1, 0),
            Err(SessionRejected)
        ));
        assert_eq!(admission.response_accounting(), (3, 1));
        assert!(admission.response_accounting().0 <= limits.max_response_bytes_per_window);
        assert!(admission.response_accounting().1 <= limits.max_response_packets_per_window);
        admission.release(second).unwrap();
    }

    #[test]
    fn response_deadline_rejection_makes_state_terminal() {
        let mut admission = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let id = admission.admit_state(b"source", 2, 0).unwrap();
        admission.charge_input(id, 1, 1, 0).unwrap();
        let permit = admission.charge_response(id, 1, 0).unwrap();
        assert_eq!(
            admission.complete_response(permit, 101),
            Err(SessionRejected)
        );
        assert_eq!(admission.charge_input(id, 1, 1, 10), Err(SessionRejected));
        admission.release(id).unwrap();
    }

    #[test]
    fn process_window_queue_and_lifetime_fail_closed() {
        let mut admission = ProcessPreauthAdmission::new(process_limits(), 0).unwrap();
        let rejected = admission.admit_state(b"source", 2, 0).unwrap();
        admission.charge_input(rejected, 4, 5, 0).unwrap();
        assert_eq!(
            admission.charge_input(rejected, 1, 0, 0),
            Err(SessionRejected)
        );
        assert_eq!(
            admission.charge_input(rejected, 1, 0, 10),
            Err(SessionRejected)
        );
        admission.release(rejected).unwrap();

        let id = admission.admit_state(b"source-b", 2, 10).unwrap();
        admission.charge_input(id, 4, 5, 10).unwrap();
        let response = admission.charge_response(id, 3, 10).unwrap();
        assert_eq!(admission.complete_response(response, 110), Ok(()));
        let queue = admission.enqueue(id, 10).unwrap();
        assert_eq!(admission.enqueue(id, 10), Err(SessionRejected));
        assert_eq!((admission.queued(), admission.memory_bytes()), (1, 2));
        admission.dequeue(queue).unwrap();
        assert!(matches!(
            admission.charge_response(id, 1, 0),
            Err(SessionRejected)
        ));
        // A new monotonic window resets global rate counters, never the
        // state-lifetime source counters. A distinct source can use the window.
        assert_eq!(admission.charge_input(id, 1, 0, 10), Err(SessionRejected));
        let other = admission.admit_state(b"other", 2, 20).unwrap();
        admission.charge_input(other, 4, 5, 100).unwrap();
        assert_eq!(admission.live_states(), 2);
        assert_eq!(admission.charge_input(id, 1, 0, 9), Err(SessionRejected));
        assert_eq!(admission.charge_input(id, 1, 0, 210), Err(SessionRejected));
        assert_eq!(admission.expire(210), Ok(1));
        assert_eq!(
            (
                admission.live_states(),
                admission.memory_bytes(),
                admission.queued()
            ),
            (1, 2, 0)
        );
        admission.release(other).unwrap();
        assert_eq!((admission.live_states(), admission.memory_bytes()), (0, 0));
    }

    #[test]
    fn synchronized_key_update_resets_nonce_and_rejects_old_phase() {
        let (mut a, mut b) = pair();
        let old = a.seal(b"old").unwrap();
        assert_eq!(b.open(&old).unwrap(), b"old");
        a.update_key_phase().unwrap();
        b.update_key_phase().unwrap();
        assert_eq!((a.key_phase(), b.key_phase()), (1, 1));
        let fresh = a.seal(b"new").unwrap();
        assert_eq!(u64::from_be_bytes(fresh[..8].try_into().unwrap()), 0);
        assert_eq!(b.open(&fresh).unwrap(), b"new");
        assert_eq!(b.open(&old), Err(SessionRejected));
        assert_eq!(a.update_key_phase(), Err(SessionRejected));
    }
    #[test]
    fn unsynchronized_update_fails_closed_without_peer_state_change() {
        let (mut a, mut b) = pair();
        a.update_key_phase().unwrap();
        let old = b.seal(b"old").unwrap();
        assert_eq!(a.open(&old), Err(SessionRejected));
        assert_eq!(b.key_phase(), 0);
    }
    #[test]
    fn unreliable_oversize_rejection_preserves_replay_state() {
        let (mut a, mut b) = super::session_tests::pair();
        let oversized = a.seal(&vec![0; MAX_UNRELIABLE_DATAGRAM + 1]).unwrap();
        assert_eq!(b.open_unreliable(&oversized), Err(SessionRejected));
        // The same sequence remains available to the generic bounded record API;
        // the unreliable policy rejection did not advance replay state.
        assert_eq!(
            b.open(&oversized).unwrap().len(),
            MAX_UNRELIABLE_DATAGRAM + 1
        );
    }

    #[test]
    fn unreliable_datagram_roundtrip_replay_and_size_are_bounded() {
        let (mut a, mut b) = super::session_tests::pair();
        let record = a.seal_unreliable(b"telemetry").unwrap();
        assert_eq!(b.open_unreliable(&record).unwrap(), b"telemetry");
        assert_eq!(b.open_unreliable(&record), Err(SessionRejected));
        assert_eq!(
            a.seal_unreliable(&vec![0; MAX_UNRELIABLE_DATAGRAM + 1]),
            Err(SessionRejected)
        );
    }
}

/// Authenticated carrier-attachment claim. This is carried inside a fresh
/// Noise handshake; the fresh transport keys avoid nonce reuse while these
/// fields bind the new carrier to one existing logical Session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeBinding {
    pub session_id: u64,
    pub delivery_epoch: u64,
    pub key_phase: u8,
    pub path_generation: u64,
    pub expires_at_ms: u64,
    pub token: [u8; 32],
}
impl ResumeBinding {
    pub fn encode(&self) -> [u8; 65] {
        let mut out = [0; 65];
        out[0..8].copy_from_slice(&self.session_id.to_be_bytes());
        out[8..16].copy_from_slice(&self.delivery_epoch.to_be_bytes());
        out[16] = self.key_phase;
        out[17..25].copy_from_slice(&self.path_generation.to_be_bytes());
        out[25..33].copy_from_slice(&self.expires_at_ms.to_be_bytes());
        out[33..65].copy_from_slice(&self.token);
        out
    }
    pub fn decode(input: &[u8]) -> Result<Self, SessionRejected> {
        if input.len() != 65 {
            return Err(SessionRejected);
        }
        Ok(Self {
            session_id: u64::from_be_bytes(input[0..8].try_into().map_err(|_| SessionRejected)?),
            delivery_epoch: u64::from_be_bytes(
                input[8..16].try_into().map_err(|_| SessionRejected)?,
            ),
            key_phase: input[16],
            path_generation: u64::from_be_bytes(
                input[17..25].try_into().map_err(|_| SessionRejected)?,
            ),
            expires_at_ms: u64::from_be_bytes(
                input[25..33].try_into().map_err(|_| SessionRejected)?,
            ),
            token: input[33..65].try_into().map_err(|_| SessionRejected)?,
        })
    }
}

/// Single-peer, monotonic attachment guard. Peer authentication is supplied by
/// the enclosing Noise IK handshake; this guard rejects cross-peer, replay,
/// expiry and stale path generation without deriving transport keys itself.
#[derive(Debug)]
pub struct ResumeGuard {
    peer_public: Vec<u8>,
    session_id: u64,
    delivery_epoch: u64,
    key_phase: u8,
    next_path_generation: u64,
    token: [u8; 32],
    negotiation_binding: Vec<u8>,
}
impl ResumeGuard {
    pub fn new(peer_public: &[u8], binding: &ResumeBinding) -> Result<Self, SessionRejected> {
        Self::new_with_negotiation(peer_public, binding, &[])
    }
    pub fn new_with_negotiation(
        peer_public: &[u8],
        binding: &ResumeBinding,
        negotiation_binding: &[u8],
    ) -> Result<Self, SessionRejected> {
        if negotiation_binding.len() > 256 {
            return Err(SessionRejected);
        }
        if peer_public.is_empty() || binding.path_generation == u64::MAX {
            return Err(SessionRejected);
        }
        Ok(Self {
            peer_public: peer_public.to_vec(),
            session_id: binding.session_id,
            delivery_epoch: binding.delivery_epoch,
            key_phase: binding.key_phase,
            next_path_generation: binding.path_generation + 1,
            token: binding.token,
            negotiation_binding: negotiation_binding.to_vec(),
        })
    }
    pub fn attach(
        &mut self,
        peer_public: &[u8],
        claim: &ResumeBinding,
        now_ms: u64,
    ) -> Result<(), SessionRejected> {
        self.attach_with_negotiation(peer_public, claim, &[], now_ms)
    }
    pub fn attach_with_negotiation(
        &mut self,
        peer_public: &[u8],
        claim: &ResumeBinding,
        negotiation_binding: &[u8],
        now_ms: u64,
    ) -> Result<(), SessionRejected> {
        if peer_public != self.peer_public
            || claim.session_id != self.session_id
            || claim.delivery_epoch != self.delivery_epoch
            || claim.key_phase != self.key_phase
            || claim.path_generation != self.next_path_generation
            || claim.token != self.token
            || self.negotiation_binding != negotiation_binding
            || now_ms > claim.expires_at_ms
        {
            return Err(SessionRejected);
        }
        self.next_path_generation = self
            .next_path_generation
            .checked_add(1)
            .ok_or(SessionRejected)?;
        Ok(())
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;
    fn claim(g: u64) -> ResumeBinding {
        ResumeBinding {
            session_id: 7,
            delivery_epoch: 3,
            key_phase: 1,
            path_generation: g,
            expires_at_ms: 100,
            token: [9; 32],
        }
    }
    #[test]
    fn attachment_is_peer_bound_monotonic_expiring_and_single_use() {
        let original = claim(4);
        let mut guard = ResumeGuard::new(b"peer", &original).unwrap();
        let next = claim(5);
        assert_eq!(ResumeBinding::decode(&next.encode()).unwrap(), next);
        assert_eq!(guard.attach(b"peer", &next, 99), Ok(()));
        assert_eq!(guard.attach(b"peer", &next, 99), Err(SessionRejected));
        let mut wrong = claim(6);
        wrong.token = [8; 32];
        assert_eq!(guard.attach(b"peer", &wrong, 99), Err(SessionRejected));
        assert_eq!(guard.attach(b"other", &claim(6), 99), Err(SessionRejected));
        assert_eq!(guard.attach(b"peer", &claim(6), 101), Err(SessionRejected));
    }

    #[test]
    fn resume_binding_decode_accepts_only_the_exact_encoded_length() {
        let good = claim(4);
        let encoded = good.encode();
        assert_eq!(encoded.len(), 65);
        assert_eq!(ResumeBinding::decode(&encoded).unwrap(), good);
        // Shorter and longer inputs are both refused rather than silently
        // decoded from a prefix.
        assert!(ResumeBinding::decode(&encoded[..64]).is_err());
        let mut longer = encoded.to_vec();
        longer.push(0);
        assert!(ResumeBinding::decode(&longer).is_err());
    }

    #[test]
    fn resume_guard_rejects_a_binding_that_cannot_advance() {
        // An empty peer identity, a saturated path generation (whose successor
        // is unrepresentable) and an over-long negotiation binding are all
        // refused at construction.
        assert!(ResumeGuard::new(b"", &claim(4)).is_err());
        let mut saturated = claim(4);
        saturated.path_generation = u64::MAX;
        assert!(ResumeGuard::new(b"peer", &saturated).is_err());
        // The negotiation binding bound is inclusive at 256.
        assert!(ResumeGuard::new_with_negotiation(b"peer", &claim(4), &vec![0u8; 256]).is_ok());
        assert!(ResumeGuard::new_with_negotiation(b"peer", &claim(4), &vec![0u8; 257]).is_err());
    }

    #[test]
    fn resume_guard_checks_every_claim_field() {
        let mut guard = ResumeGuard::new(b"peer", &claim(4)).unwrap();
        let ok = claim(5);
        assert_eq!(guard.attach(b"peer", &ok, 99), Ok(()));
        // The guard advances by exactly one generation, so the next claim is 6.
        assert_eq!(guard.attach(b"peer", &claim(6), 99), Ok(()));
        // Each field is compared, one at a time, against a fresh guard.
        let mut wrong_session = claim(5);
        wrong_session.session_id = 8;
        let mut wrong_epoch = claim(5);
        wrong_epoch.delivery_epoch = 4;
        let mut wrong_phase = claim(5);
        wrong_phase.key_phase = 0;
        let mut wrong_token = claim(5);
        wrong_token.token = [1; 32];
        for wrong in [wrong_session, wrong_epoch, wrong_phase, wrong_token] {
            let mut g = ResumeGuard::new(b"peer", &claim(4)).unwrap();
            assert_eq!(
                g.attach(b"peer", &wrong, 99),
                Err(SessionRejected),
                "{wrong:?}"
            );
            // The rejected claim must not have advanced the guard.
            assert_eq!(g.attach(b"peer", &claim(5), 99), Ok(()));
        }
        // A generation that skips ahead is refused.
        let mut g = ResumeGuard::new(b"peer", &claim(4)).unwrap();
        assert_eq!(g.attach(b"peer", &claim(6), 99), Err(SessionRejected));
    }

    #[test]
    fn resume_guard_expiry_includes_the_deadline_instant() {
        // claim() expires at 100 ms; the deadline instant itself is still valid.
        let mut guard = ResumeGuard::new(b"peer", &claim(4)).unwrap();
        assert_eq!(guard.attach(b"peer", &claim(5), 100), Ok(()));
        let mut guard = ResumeGuard::new(b"peer", &claim(4)).unwrap();
        assert_eq!(guard.attach(b"peer", &claim(5), 101), Err(SessionRejected));
    }

    #[test]
    fn resume_guard_binds_exact_negotiation_and_preserves_legacy_mode() {
        let original = claim(4);
        let next = claim(5);
        let mut bound =
            ResumeGuard::new_with_negotiation(b"peer", &original, b"version-0").unwrap();
        assert_eq!(
            bound.attach_with_negotiation(b"peer", &next, b"version-1", 99),
            Err(SessionRejected)
        );
        assert_eq!(
            bound.attach_with_negotiation(b"peer", &next, b"version-0", 99),
            Ok(())
        );
        let mut legacy = ResumeGuard::new(b"peer", &original).unwrap();
        assert_eq!(legacy.attach(b"peer", &next, 99), Ok(()));
    }

    #[test]
    fn fresh_noise_transport_is_bound_to_existing_logical_session() {
        let client = LocalIdentity::generate().unwrap();
        let server = LocalIdentity::generate().unwrap();
        let policy = TrustPolicy::new(vec![TrustRecord {
            version: 1,
            public_key: client.public_key().to_vec(),
            scope: b"resume".to_vec(),
            status: TrustStatus::Active,
        }]);
        let original = claim(4);
        let next = claim(5);
        let mut guard = ResumeGuard::new(client.public_key(), &original).unwrap();
        let mut initiator = InitiatorHandshake::with_resume_binding(
            &client,
            server.public_key(),
            b"resume",
            b"resume-test",
            &next,
        )
        .unwrap();
        let first = initiator.first_message().unwrap();
        let (response, mut responder_session, peer, received) =
            ResponderHandshake::new(&server, policy, b"resume-test")
                .unwrap()
                .receive_first_with_resume(&first, session_tests::ctx(0))
                .unwrap();
        guard.attach(&peer, &received, 99).unwrap();
        let mut initiator_session = initiator.finish(&response, session_tests::ctx(0)).unwrap();
        let record = initiator_session.seal_unreliable(b"continued").unwrap();
        assert_eq!(
            responder_session.open_unreliable(&record).unwrap(),
            b"continued"
        );
    }
}

/// Boundary pins for the pure-logic crypto/session primitives: nonce and
/// replay windows, trust authorization, record context binding, prologue
/// bounds and the pre-auth byte/packet budgets. These are security-relevant
/// fail-closed edges, so each one is asserted exactly rather than sampled.
#[cfg(test)]
mod boundary_tests {
    use super::*;

    fn rc(
        epoch: u64,
        key_phase: u8,
        path_generation: u64,
        stream_id: u64,
        direction: u8,
    ) -> RecordContext {
        RecordContext {
            delivery_epoch: epoch,
            key_phase,
            path_generation,
            stream_id,
            direction,
        }
    }
    fn identities() -> (LocalIdentity, LocalIdentity, TrustPolicy) {
        let initiator = LocalIdentity::generate().unwrap();
        let responder = LocalIdentity::generate().unwrap();
        let policy = TrustPolicy::new(vec![TrustRecord {
            version: 1,
            public_key: initiator.public_key().to_vec(),
            scope: b"echo".to_vec(),
            status: TrustStatus::Active,
        }]);
        (initiator, responder, policy)
    }
    /// A handshake pair whose two sides commit to the given contexts.
    fn session_pair(
        initiator_ctx: RecordContext,
        responder_ctx: RecordContext,
    ) -> (SecureSession, SecureSession) {
        let (initiator, responder, policy) = identities();
        let mut init =
            InitiatorHandshake::new(&initiator, responder.public_key(), b"echo", b"dom").unwrap();
        let first = init.first_message().unwrap();
        let resp = ResponderHandshake::new(&responder, policy, b"dom").unwrap();
        let (response, rs) = resp.receive_first(&first, responder_ctx).unwrap();
        let is = init.finish(&response, initiator_ctx).unwrap();
        (is, rs)
    }
    fn limits(
        input_bytes: usize,
        input_packets: u8,
        response_bytes: usize,
        response_packets: u8,
    ) -> PreauthLimits {
        PreauthLimits {
            max_input_bytes: input_bytes,
            max_input_packets: input_packets,
            max_response_bytes: response_bytes,
            max_response_packets: response_packets,
        }
    }

    #[test]
    fn nonce_manager_accessors_and_terminal_exhaustion_are_exact() {
        let mut n = NonceManager::new(5);
        assert_eq!(n.next_value(), 5);
        assert!(!n.is_exhausted());
        assert_eq!(n.next_nonce(), Ok(5));
        assert_eq!(n.next_value(), 6);
        assert!(!n.is_exhausted());

        // Exhaustion is terminal: the last value is emitted, then every
        // further request fails without reusing or wrapping the counter.
        let mut last = NonceManager::new(u64::MAX);
        assert_eq!(last.next_nonce(), Ok(u64::MAX));
        assert!(last.is_exhausted());
        assert_eq!(last.next_nonce(), Err(CryptoError::NonceExhausted));
        assert_eq!(last.next_value(), u64::MAX);
    }

    #[test]
    fn replay_window_shift_edges_and_accessors_are_exact() {
        assert!(ReplayWindow::new(0).is_err());
        assert!(ReplayWindow::new(MAX_REPLAY_WINDOW + 1).is_err());
        assert!(ReplayWindow::new(MAX_REPLAY_WINDOW).is_ok());
        assert_eq!(ReplayWindow::new(4).unwrap().highest(), None);

        // A shift of exactly the full width starts a fresh window: only the
        // newest sequence is marked seen, so a repeat is a replay, not a
        // silently accepted duplicate.
        let mut w = ReplayWindow::new(4).unwrap();
        assert_eq!(w.accept(10), Ok(()));
        assert_eq!(w.accept(14), Ok(()));
        assert_eq!(w.accept(14), Err(CryptoError::Replay));

        // A partial shift keeps the previous marks and sets the newest bit.
        let mut p = ReplayWindow::new(4).unwrap();
        assert_eq!(p.accept(10), Ok(()));
        assert_eq!(p.accept(11), Ok(()));
        assert_eq!(p.accept(11), Err(CryptoError::Replay));
        assert_eq!(p.highest(), Some(11));

        // The maximum width is usable, including a shift of exactly 64.
        let mut full = ReplayWindow::new(MAX_REPLAY_WINDOW).unwrap();
        assert_eq!(full.accept(0), Ok(()));
        assert_eq!(full.accept(MAX_REPLAY_WINDOW), Ok(()));
        assert_eq!(full.accept(MAX_REPLAY_WINDOW), Err(CryptoError::Replay));
        assert_eq!(full.highest(), Some(MAX_REPLAY_WINDOW));
    }

    #[test]
    fn trust_policy_requires_version_one_active_status_exact_key_and_scope() {
        let (initiator, _, _) = identities();
        let key = initiator.public_key().to_vec();
        let record =
            |version: u16, status: TrustStatus, public_key: Vec<u8>, scope: &[u8]| TrustRecord {
                version,
                public_key,
                scope: scope.to_vec(),
                status,
            };

        // An empty policy authorizes nothing.
        assert!(TrustPolicy::new(vec![]).authorize(&key, b"echo").is_err());
        // Only version 1 is accepted.
        for version in [0u16, 2] {
            assert!(
                TrustPolicy::new(vec![record(
                    version,
                    TrustStatus::Active,
                    key.clone(),
                    b"echo"
                )])
                .authorize(&key, b"echo")
                .is_err(),
                "version {version} must not authorize"
            );
        }
        // A matching key and scope is not enough while the record is revoked.
        assert!(
            TrustPolicy::new(vec![record(1, TrustStatus::Revoked, key.clone(), b"echo")])
                .authorize(&key, b"echo")
                .is_err()
        );
        // A different identity of the same length is not a match.
        let other = LocalIdentity::generate().unwrap().public_key().to_vec();
        assert_eq!(other.len(), key.len());
        assert!(
            TrustPolicy::new(vec![record(1, TrustStatus::Active, other.clone(), b"echo")])
                .authorize(&key, b"echo")
                .is_err()
        );
        // One exact match anywhere in the policy is sufficient.
        assert!(
            TrustPolicy::new(vec![
                record(1, TrustStatus::Active, other, b"echo"),
                record(1, TrustStatus::Active, key.clone(), b"echo"),
            ])
            .authorize(&key, b"echo")
            .is_ok()
        );
        assert!(
            TrustPolicy::new(vec![record(1, TrustStatus::Active, key.clone(), b"nope")])
                .authorize(&key, b"echo")
                .is_err()
        );
    }

    #[test]
    fn every_record_context_field_is_bound_into_the_record() {
        let base = || rc(7, 0, 3, 11, 0);
        let variants = [
            ("delivery_epoch", rc(8, 0, 3, 11, 0)),
            ("key_phase", rc(7, 1, 3, 11, 0)),
            ("path_generation", rc(7, 0, 4, 11, 0)),
            ("stream_id", rc(7, 0, 3, 12, 0)),
            ("direction", rc(7, 0, 3, 11, 1)),
        ];
        for (field, other) in variants {
            let (mut sender, mut receiver) = session_pair(base(), other);
            let record = sender.seal(b"bound").unwrap();
            assert_eq!(
                receiver.open(&record),
                Err(SessionRejected),
                "a {field} mismatch must be rejected"
            );
        }
        // The identical context still round-trips.
        let (mut sender, mut receiver) = session_pair(base(), base());
        let record = sender.seal(b"same").unwrap();
        assert_eq!(receiver.open(&record).unwrap(), b"same");
    }

    #[test]
    fn prologue_domain_and_binding_bounds_are_exact() {
        let (initiator, responder, _) = identities();

        // The application domain is required and bounded at 128 bytes.
        assert!(
            InitiatorHandshake::new(&initiator, responder.public_key(), b"echo", b"")
                .map(|_| ())
                .is_err()
        );
        let domain_at_limit = vec![b'z'; 128];
        let domain_over_limit = vec![b'z'; 129];
        assert!(
            InitiatorHandshake::new_with_prologue_binding(
                &initiator,
                responder.public_key(),
                b"echo",
                &domain_at_limit,
                b"x",
            )
            .is_ok()
        );
        assert!(
            InitiatorHandshake::new_with_prologue_binding(
                &initiator,
                responder.public_key(),
                b"echo",
                &domain_over_limit,
                b"x",
            )
            .is_err()
        );

        // The transcript binding is bounded at 256 bytes.
        let binding_at_limit = vec![b'b'; 256];
        let binding_over_limit = vec![b'b'; 257];
        assert!(
            InitiatorHandshake::new_with_prologue_binding(
                &initiator,
                responder.public_key(),
                b"echo",
                b"dom",
                &binding_at_limit,
            )
            .is_ok()
        );
        assert!(
            InitiatorHandshake::new_with_prologue_binding(
                &initiator,
                responder.public_key(),
                b"echo",
                b"dom",
                &binding_over_limit,
            )
            .is_err()
        );

        // An empty binding must fall back to the plain prologue so that a
        // plain initiator interoperates with a binding-aware responder.
        let (initiator, responder, policy) = identities();
        let mut plain =
            InitiatorHandshake::new(&initiator, responder.public_key(), b"echo", b"dom").unwrap();
        let first = plain.first_message().unwrap();
        let aware =
            ResponderHandshake::new_with_prologue_binding(&responder, policy, b"dom", b"").unwrap();
        assert!(aware.receive_first(&first, rc(7, 0, 3, 11, 0)).is_ok());
    }

    #[test]
    fn preauth_input_and_response_budget_edges_are_exact() {
        // Zero is refused in every limit.
        for bad in [
            limits(0, 4, 2048, 4),
            limits(8192, 0, 2048, 4),
            limits(8192, 4, 0, 4),
            limits(8192, 4, 2048, 0),
        ] {
            assert_eq!(PreauthBudget::new(bad).map(|_| ()), Err(SessionRejected));
        }

        // The input packet allowance is enforced independently of bytes.
        let mut packets = PreauthBudget::new(limits(8192, 4, 2048, 4)).unwrap();
        for _ in 0..4 {
            packets.begin_input_record(1).unwrap();
        }
        assert_eq!(
            packets.begin_input_record(1).map(|_| ()),
            Err(SessionRejected)
        );

        // Response bytes are capped by max_response_bytes even when the
        // amplification allowance (three times the charged input) would be
        // larger, and several input packets keep the packet allowance from
        // masking that byte cap.
        let mut amp = PreauthBudget::new(limits(8192, 8, 2048, 8)).unwrap();
        for _ in 0..4 {
            amp.charge_input(700).unwrap();
        }
        assert_eq!(amp.charge_response(2048), Ok(()));
        assert_eq!(amp.charge_response(1), Err(SessionRejected));

        // The response packet allowance is the smaller of the charged input
        // packets and max_response_packets.
        let mut allowance = PreauthBudget::new(limits(8192, 8, 100_000, 2)).unwrap();
        for _ in 0..3 {
            allowance.charge_input(10).unwrap();
        }
        assert_eq!(allowance.charge_response(1), Ok(()));
        assert_eq!(allowance.charge_response(1), Ok(()));
        assert_eq!(allowance.charge_response(1), Err(SessionRejected));

        // An unbacked rollback fails closed rather than saturating: a charged
        // packet is present, but the byte amount is not.
        let mut rollback = PreauthBudget::new(limits(8192, 4, 2048, 4)).unwrap();
        rollback.begin_input_record(1).unwrap();
        rollback.charge_response(1).unwrap();
        assert_eq!(rollback.rollback_input(5), Err(SessionRejected));
        assert_eq!(rollback.rollback_response(5), Err(SessionRejected));

        // A completed permit is closed: neither extend nor complete again.
        let mut record = PreauthBudget::new(limits(8192, 4, 2048, 4)).unwrap();
        let mut permit = record.begin_input_record(1).unwrap();
        assert_eq!(record.complete_input_record(&mut permit), Ok(()));
        assert_eq!(
            record.extend_input_record(&mut permit, 1),
            Err(SessionRejected)
        );
        assert_eq!(
            record.complete_input_record(&mut permit),
            Err(SessionRejected)
        );
        // Abandoning is likewise one-shot.
        let mut abandon = PreauthBudget::new(limits(8192, 4, 2048, 4)).unwrap();
        let mut permit = abandon.begin_input_record(1).unwrap();
        assert_eq!(abandon.abandon_input_record(&mut permit), Ok(()));
        assert_eq!(
            abandon.abandon_input_record(&mut permit),
            Err(SessionRejected)
        );
    }

    /// D082: the UDP retry profile allows 12 input + 12 response packets and
    /// rejects the 13th of either; the default TCP profile stays 4 / 4; the
    /// byte and amplification invariants are unchanged.
    #[test]
    fn udp_retry_profile_packet_ceilings_and_unchanged_defaults() {
        let default = PreauthLimits::default();
        assert_eq!(
            (default.max_input_packets, default.max_response_packets),
            (4, 4)
        );
        assert_eq!(default.max_input_bytes, 8192);
        assert_eq!(default.max_response_bytes, 2048);
        let udp = PreauthLimits::UDP_RETRY;
        assert_eq!((udp.max_input_packets, udp.max_response_packets), (12, 12));
        assert_eq!((udp.max_input_bytes, udp.max_response_bytes), (8192, 2048));

        let mut budget = PreauthBudget::new(udp).unwrap();
        for _ in 0..12 {
            budget.charge_input(6).unwrap();
            budget.charge_response(6).unwrap();
        }
        // 13th input and 13th response are both refused.
        assert_eq!(budget.charge_input(6), Err(SessionRejected));
        assert_eq!(budget.charge_response(6), Err(SessionRejected));

        // Per-ticket response packets never exceed charged input packets
        // (default invariant preserved on the UDP profile).
        let mut invariant = PreauthBudget::new(udp).unwrap();
        invariant.charge_input(6).unwrap();
        assert_eq!(invariant.charge_response(6), Ok(()));
        assert_eq!(invariant.charge_response(6), Err(SessionRejected));

        // The 3x input-byte amplification bound still applies to UDP.
        let mut amp = PreauthBudget::new(udp).unwrap();
        for _ in 0..4 {
            amp.charge_input(6).unwrap();
        }
        for _ in 0..4 {
            amp.charge_response(18).unwrap();
        }
        assert_eq!(amp.charge_response(1), Err(SessionRejected));
    }

    /// D082: the UDP carrier profile widens the state idle window from 1000
    /// to 2000 ms (both pending and retained secure tickets are the same
    /// state) and the per-source response-packet ceiling from 4 to 12, while
    /// the lifetime stays 5000 ms and process window limits stay unchanged;
    /// out-of-ceiling profiles are refused.
    #[test]
    fn udp_carrier_profile_idle_source_ceiling_and_ceiling_validation() {
        let limits = ProcessPreauthLimits::default();
        assert_eq!(limits.idle_timeout_ms, 1000);
        assert_eq!(limits.max_lifetime_ms, 5000);
        assert_eq!(limits.max_response_packets_per_source, 4);
        let mut admission = ProcessPreauthAdmission::new(limits, 0).unwrap();
        let id = admission
            .admit_state_with_profile(b"udp-peer", 64, 0, PreauthCarrierProfile::UDP)
            .unwrap();
        // The ticket is still alive after the default 1000 ms idle window...
        admission.charge_input(id, 6, 64, 1_500).unwrap();
        // ...and expires at the 2000 ms UDP idle boundary.
        assert_eq!(
            admission.charge_input(id, 6, 64, 3_500),
            Err(SessionRejected)
        );
        let _ = admission.release(id);

        // Per-source response ceiling is 12 for the UDP profile: N/N+1.
        let mut admission =
            ProcessPreauthAdmission::new(ProcessPreauthLimits::default(), 0).unwrap();
        let id = admission
            .admit_state_with_profile(b"udp-peer", 64, 0, PreauthCarrierProfile::UDP)
            .unwrap();
        for i in 0..12u64 {
            let now = i * 10;
            admission.charge_input(id, 6, 64, now).unwrap();
            let permit = admission.charge_response(id, 6, now).unwrap();
            admission.complete_response(permit, now).unwrap();
        }
        // 13th input is inside the ticket input cap only until 12; the 13th
        // response is refused by the per-source response-packet ceiling.
        let now = 200;
        let permit_input = admission.begin_input_record(id, 6, 64, now);
        assert!(permit_input.is_ok());
        assert!(admission.charge_response(id, 6, now).is_err());
        let _ = admission.release(id);

        // Lifetime remains the process 5000 ms ceiling for the UDP profile.
        let mut admission =
            ProcessPreauthAdmission::new(ProcessPreauthLimits::default(), 0).unwrap();
        let id = admission
            .admit_state_with_profile(b"udp-peer", 64, 0, PreauthCarrierProfile::UDP)
            .unwrap();
        for i in 0..4u64 {
            // keep the idle window refreshed every 1500 ms
            admission.charge_input(id, 6, 64, 1_500 * i + 1).unwrap();
        }
        assert!(admission.charge_input(id, 6, 64, 4_501).is_ok());
        assert_eq!(
            admission.charge_input(id, 6, 64, 5_001),
            Err(SessionRejected)
        );
        let _ = admission.release(id);

        // A profile above any process ceiling fails closed at admission.
        let mut admission =
            ProcessPreauthAdmission::new(ProcessPreauthLimits::default(), 0).unwrap();
        for bad in [
            PreauthCarrierProfile {
                idle_timeout_ms: 0,
                ..PreauthCarrierProfile::UDP
            },
            PreauthCarrierProfile {
                idle_timeout_ms: 3000,
                max_lifetime_ms: 2000,
                ..PreauthCarrierProfile::UDP
            },
            PreauthCarrierProfile {
                max_lifetime_ms: 5001,
                ..PreauthCarrierProfile::UDP
            },
            PreauthCarrierProfile {
                response_packets_per_source: 0,
                ..PreauthCarrierProfile::UDP
            },
            PreauthCarrierProfile {
                response_packets_per_source: ProcessPreauthLimits::default()
                    .max_response_packets_per_window
                    + 1,
                ..PreauthCarrierProfile::UDP
            },
        ] {
            assert_eq!(
                admission.admit_state_with_profile(b"udp-peer", 64, 0, bad),
                Err(SessionRejected)
            );
        }
        // The default (TCP) admission is unchanged: idle 1000 / source 4.
        let id = admission.admit_state(b"tcp-peer", 64, 0).unwrap();
        admission.charge_input(id, 6, 64, 999).unwrap();
        assert_eq!(
            admission.charge_input(id, 6, 64, 1_999),
            Err(SessionRejected)
        );
    }
}
