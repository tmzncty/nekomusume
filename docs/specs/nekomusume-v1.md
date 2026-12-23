# Nekomusume v1 — normative specification (freeze candidate)

**Status: v1 freeze candidate (normative). Decision: D080.**

**Freeze point:** the source tree at `a52986c` (merged `fix/reliable-udp-initial-reorder`,
which contains D079) together with the commit that adds this file. Every byte
grammar and semantic rule marked **[N]** below is the v1 frozen surface; it
changes only through a new numbered decision in `docs/decisions.md` and a new
specification revision.

**What this is not.** This document is an internal freeze of the implemented
byte grammars and semantics. It is not an external security audit, not a
security approval, not a release, not a reachability or performance claim, and
not a statement of production readiness. There is no previous frozen release,
so it also does not claim previous/current interoperability. The N0 governance
flags in `docs/status.md` (`RELEASE_CANDIDATE=false`, `PRODUCTION_READY=false`,
`FREEZE=false`, `RELEASED=false`) are unchanged by this document; the only
corpus-level freeze remains the 42-row canonical vector corpus of §13.

**Authorization.** Maintainer authorization 2026-12-22: "我全部给你授权 …
下一个目标就是发布" — used here for the v1 specification freeze candidate and
the port/encapsulation decision (D081). Review is internal reviewer review,
not an external audit.

---

## 0. How to read this document

| Marker | Meaning |
|---|---|
| **[N]** | Normative and frozen. A change is a v1 specification change. |
| **[I]** | Informative. Recorded for implementers; not frozen; may change without a version bump. |
| **[NC]** | v1 does not commit. Named only to prevent read-across; no conformance requirement exists. |

Clause identifiers (`V1-4.2`) are stable for referencing from gaps, tests, and
review records.

Values are written as `name = value`. Where a value is a compile-time constant
in the implementation, the constant name is given in `code` font.

---

## 1. Scope and freeze boundary

**V1-1.1 [N] Normative surface.** The frozen surface is: field names, their
byte order and widths, encoding rules, maximum lengths, type codes, and the
field and state semantics marked **[N]** in §4–§11.

**V1-1.2 [N] Change control.** Any change to a **[N]** clause requires a new
numbered decision in `docs/decisions.md` and a new explicit revision of this
document (v1.1, v1.2, ...). Silent edits to a **[N]** clause are a defect.

**V1-1.3 [I] Not frozen.** Noise handshake transcripts, AEAD ciphertext bytes,
carrier packetization and timing, wall-clock failover decisions, harness and
loopback-fault internals, diagnostic event names and their exact JSON shape,
log text, and every item in §12 are informative and may change.

**V1-1.4 [N] Conformance.** An implementation conforms to v1 when it emits and
accepts the **[N]** grammars and enforces the **[N]** semantics and limits.
Conformance is not security approval and not a performance claim.

**V1-1.5 [N] Fail-closed convention.** Where this document says a value is
rejected, the receiver MUST reject the whole unit (datagram, record, frame,
message, or packet), MUST NOT partially apply it, and MUST NOT advance
per-direction cryptographic sequence, replay, or delivery state for a unit
rejected before those checks (`V1-5.6`, `V1-6.2`).

**V1-1.6 [I] Supersession.** §14 lists where this document corrects or
supersedes earlier candidate specification texts. Those texts remain in the
repository as historical evidence and are not edited by D080.

**V1-1.7 [N] v1 scope decision (maintainer, 2026-12-23).** The maintainer
delegated the v1 scope on 2026-12-23; the decision was made by the coordinating
session, recorded here and referenced from D080.

**In the v1 formal surface** (the areas whose **[N]** grammars and semantics in
§4–§11 are v1-bound):

| area | v1 surface | note |
|---|---|---|
| failover transport core | UDP primary / TCP fallback, warm and cold switch, Session resume, `--reliable-udp` explicit opt-in | the single differentiation (`V1-1.8`) |
| periodic | one TCP Session, duration 1–600 s, interval 100–5000 ms (§10) | |
| address families | IPv4 and IPv6 | both in v1 scope (`V1-2.5`); per-family reachability evidence is tracked in `docs/status.md`, not claimed by this spec |
| endpoint-rebind | `endpoint-rebind-server` / `endpoint-rebind-client` | experimental label retained; in v1 (`V1-9.6`) |
| multistream | `multistream` | experimental label retained; in v1 (`V1-9.7`) |
| socks entry | `socks-server` / `socks-client` | research-scope entry; in v1 as a research-scope entry (`V1-9.12`) |
| default limits | 1170 / 30 s / 600 s and the other §10 values | the current candidate values are the v1 defaults |

**Research only — not in the v1 binding surface:** `lab`, `bulk-*`,
`NEKO_MEASUREMENT=1` relaxations (§10.2 stays research-only),
`scheduler-fairness`, `workload`, `key-update` fixtures; PLPMTUD (D067) —
opt-in may remain, it is not a v1 binding surface (`V1-9.8`); concurrent
multipath (explicitly disabled, `V1-9.10`); ICMP carrier — post-v1 roadmap as
a Tier-1 last-resort opt-in carrier (`V1-1.11`, `V1-1.11.1`,
`docs/notes/icmp-carrier-feasibility-20261223.md`, D081).

**V1-1.8 [I] Single differentiating claim.** The single differentiating claim
of v1 is Session-level survival across carrier change (UDP ↔ TCP). It is a
positioning claim, not a conformance requirement.

**V1-1.8.1 [N] Scope boundary for NAT mapping change.** v1 does **not** claim
NAT mapping change inside the failover path: NAT/endpoint change is implemented
and evidenced only by the experimental `endpoint-rebind` command, and
failover-path endpoint promotion is a post-v1 roadmap item (`V1-9.6.2`).
Evidence from the endpoint-rebind command is not failover NAT-capability
evidence.

**V1-1.9 [N] Labels.** Maturity labels reported by `capabilities` are retained
in v1: being in the v1 scope does not remove a label, and a label does not
remove the grammar and semantics from the v1 scope. `failover`,
`endpoint-rebind`, `multistream` (and `health-observe`) remain `experimental`;
`periodic-server` / `periodic-client` remain `research`; `socks-server` /
`socks-client` remain `research` with the `research-scope entry` label
(`V1-9.12.1`).

**V1-1.10 [N] No host network reconfiguration.** Nekomusume does not take over
the host's networking. A run does nothing beyond binding its own socket(s) for
its own listener/connection: the user connects out and opens one listener by an
explicit inbound allow/port-forward. v1 does **not** modify the user's
production network configuration — no route, DNS, DHCP, NAT-rule, firewall or
qdisc changes, no transparent proxy, no global traffic hijack. This is a v1
safety commitment and a non-behaviour (maintainer, 2026-12-23; the quoted
words and provenance are in D081). An experiment that needs anything more is
outside the v1 scope.

**V1-1.11 [I] Survival scope.** v1's "survival" is: one Session survives a
carrier change within UDP ↔ TCP (`V1-9.4`, implemented and measured). Survival
is the design goal that makes multi-carrier the road; an ICMP last-resort
carrier (Tier-1, opt-in, experimental, default off) is the next step considered
for that road, but ICMP as a v1 default is not recommended
(`docs/notes/icmp-carrier-feasibility-20261223.md`).

**V1-1.11.1 [N] Post-v1 roadmap non-commitments.** Two items are explicitly
**post-v1 roadmap**, not v1 commitments: (a) an ICMP last-resort carrier
(`docs/notes/icmp-carrier-feasibility-20261223.md`); (b) endpoint promotion
inside the failover path (NAT mapping change is only the experimental
`endpoint-rebind` command today — `V1-9.6.2`, `V1-1.8.1`).

---

## 2. Layer model and encapsulation

**V1-2.1 [N] Native ports, no protocol-in-protocol.** Nekomusume v1 runs
directly on its own UDP and TCP ports. Its encrypted record (§5) is the UDP
datagram payload, or the payload of a length-prefixed TCP frame (§9.3). v1 does
not place its traffic inside TLS, QUIC, HTTP/1.1, HTTP/2, HTTP/3, or WebSocket,
and does not encapsulate it inside another protocol (GRE, ESP, IP-in-IP, or a
third-party tunnel). This is a specification requirement on an interoperable
implementation, not a description of a future plan.

**V1-2.2 [N] Stack.**

```text
optional application payload (echo bytes, tunnel bytes, SOCKS5 pump bytes)
        |
        v   ProcessMessage grammar (§6)            [live path]
        |   Frame list grammar (§7)                [defined, no live path]
        v
SecureSession record (§5.4): sequence(8 BE) || AEAD(RecordContext || plaintext)
        |
        v
Carrier
  UDP:  one datagram = one sealed record (§9.1, §9.2)
  TCP:  u32 BE length || one record (§9.3)
        |
        v
IP
```

**V1-2.3 [I] Port plan (D081).** Defaults are `--udp-port 40081` and
`--tcp-port 40080` (unchanged). D081 opens the port flags to any non-privileged
port: the CLI accepts `1024..=65535` on every port flag (`--port`,
`--udp-port`, `--tcp-port`) and refuses privileged ports (<1024) by default
(`V1-2.4`). The D081 follow-up implementation is in this revision. The v1
specification places no normative constraint on port numbers other than "the
two peers agree on them out of band".

**V1-2.4 [NC]** Privileged ports (<1024), port hopping, multi-port
parallelism, and running inside another protocol's encapsulation are v1
non-commitments (§12).

**V1-2.5 [N] Address families.** v1 covers IPv4 and IPv6. Both address
families are in scope (the path-level conventions — MTU and probe bounds — are
given in `V1-9.8`); whether a given pair of endpoints has working IPv6
reachability is evidence tracked in `docs/status.md`, not a claim of this
specification.

---

## 3. Conventions

**V1-3.1 [N] Integer byte order.**

- Fixed-width unsigned integers are big-endian (`u16`, `u32`, `u64`).
- `varint` is a canonical unsigned little-endian base-128 integer: seven value
  bits per byte, most significant group last, high bit set on every byte except
  the last; at most 10 bytes; the encoding is minimal (a multi-byte encoding
  whose final byte is `0x00` is rejected); overflow past `u64::MAX` is rejected
  (`MAX_VARINT_BYTES = 10`). `varint` is used only in the ACK payload (§9.2.3).
  Every other field is fixed width.
- A boolean byte is `0x00` (false) or `0x01` (true); any other value is
  rejected (`V1-6.1`, kind 5).

**V1-3.2 [N] No padding.** No grammar in this document has alignment padding.
The only padding that exists is `ProcessMessage::PmtuProbe` zero padding
(`V1-6.1`, kind 6).

**V1-3.3 [N] Length fields.** Every variable-length field is length-prefixed
with an explicit width given below; a declared length that disagrees with the
available bytes is a rejection.

---

## 4. Version negotiation (N1)

N1 runs before any Session data is admitted. It is transport-independent and
is carried as opaque bytes by the handshake exchange of the chosen carrier.

**V1-4.1 [N] Client hello.** `N1 || 0x01 || count:u8 || versions[count]:u16be`

- `N1` = `0x4e 0x31`.
- `count` is `1..=16` (`MAX_NEGOTIATION_VERSIONS = 16`).
- Versions are strictly increasing and unique; duplicates and unsorted offers
  are rejected.
- Total length is exactly `4 + 2*count`.

**V1-4.2 [N] Server response.** `N1 || 0x02 || 0x00 || selected:u16be` (6
bytes). The server selects the highest common version. No common version is a
rejection.

**V1-4.3 [N] State machine.** Awaiting → Established(selected) or Rejected.
A malformed hello or response, a duplicate/unsorted/oversized offer, a
no-compatible-version selection, or an unsupported-selection response makes
the negotiator permanently Rejected. A message for the wrong role
(`UnexpectedMessage`) or any other message outside Awaiting (`LateMessage`)
returns an error without changing state. After establishment, an exact
byte-for-byte duplicate of the accepted hello replays the exact prior
response; every other late message is rejected without changing state.
`admit_data` cannot succeed before Established.

**V1-4.4 [N] Authenticated binding.** The transcript committed into the
handshake prologue (`V1-5.2`) is:

```text
"nekomusume/version-negotiation/v1\0"      (NEGOTIATION_BINDING_DOMAIN, 34 bytes)
|| u16be(len(hello))  || hello
|| u16be(len(response)) || response
|| selected:u16be
```

(`hello` and `response` are the exact accepted bytes.)

**V1-4.5 [N] Negotiated version value.** `NEGOTIATION_VERSION = 0` is the only
version offered by the current implementation. The value is carried as a
`u16`; v1 defines no other version value.

---

## 5. Handshake and record protection

**V1-5.1 [N] Handshake pattern.** `Noise_IK_25519_ChaChaPoly_SHA256`
(`noise_ik_params()`). Identity keys are X25519. The responder's static public
key is the peer identity the initiator pins; the trust/authorization policy and
trust-store format are implementation policy, not part of this byte grammar
**[I]**.

**V1-5.2 [N] Prologue.**

- Without binding: `"nekomusume/noise-ik/v0\0" || application_domain`
  (`PROLOGUE_PREFIX`, 23 bytes).
- With binding: `"nekomusume/noise-ik/v0\0" || u16be(len(application_domain))
  || application_domain || u16be(len(binding)) || binding`.
- `len(application_domain)` is `1..=128`; `len(binding)` is `1..=256` (empty
  binding means the unbound form). Out-of-range lengths are rejected.

`application_domain` is per-command **[I]** (for example `failover`, `echo`,
`lab`, `nekomusume-vps-probe`, `nekomusume/neko-cli/multistream/v1`,
`nekomusume/neko-cli/socks/v1`).

**V1-5.3 [N] Record context.** 26 bytes (`RECORD_CONTEXT_LEN = 26`), present
inside the authenticated plaintext:

| Offset | Size | Field |
|---:|---:|---|
| 0 | 8 | `delivery_epoch` (BE) |
| 8 | 1 | `key_phase` |
| 9 | 8 | `path_generation` (BE) |
| 17 | 8 | `stream_id` (BE) |
| 25 | 1 | `direction` |

`direction` is the initiator's value when `1` and the responder's when `0`; a
record whose context does not equal the receiver's expected context is
rejected after authentication and before release.

**V1-5.4 [N] Record layout (single record).**

```text
sequence: u64be (8) || AEAD-encrypted( RecordContext (26) || plaintext )
```

- Ciphertext overhead is one 16-byte tag; the sealed record is
  `8 + 26 + len(plaintext) + 16` bytes (`RECORD_SEAL_OVERHEAD = 44`).
- `sequence` is the per-direction nonce, monotonic from 0, never reused.
- A record is accepted only after AEAD authentication **and** exact context
  comparison; replay state advances only then.

**V1-5.5 [N] Single-record payload limit.** `len(plaintext) <= 4096`
(`MAX_RECORD_PLAINTEXT`). A sealed single record is therefore at most 4146
bytes, and a receive shorter than 24 bytes is rejected.

**V1-5.6 [N] Replay window.** `MAX_REPLAY_WINDOW = 64`: every direction
accepts a sequence at a distance of at most 63 below the highest accepted
sequence, once. Duplicates, a sequence 64 or more below the highest accepted
one, and a window width of 0 or above 64 are rejected.

**V1-5.7 [N] Key phase.** `key_phase` starts at 0 and may advance once to 1
(`MAX_KEY_PHASE = 1`). The update is symmetric: both peers call
`update_key_phase`, which rotates both directions, increments `key_phase`,
resets the send nonce to 0 and resets the replay window. No old-phase record is
accepted after the update. A further update is rejected.

**V1-5.8 [N] Unreliable datagram record.** A datagram record is a single
record whose plaintext is at most `MAX_UNRELIABLE_DATAGRAM = 1200` bytes; a
sealed datagram record is at most `8 + 26 + 1200 + 16 = 1250` bytes. An
oversize rejection happens before open/replay mutation. Opening a datagram
record is not a Session delivery receipt.

**V1-5.9 [N] Batch and large packing domains** (D069 R1/R2).

- `seal_batch`: body = `u32be(count) || (u32be(len) || payload)*count`,
  `1 <= count <= 64`, each payload `<= 1200` bytes, body `<= 65535 - 26 =
  65509` bytes (`MAX_BATCH_PLAINTEXT`). One AEAD pass, one replay step.
  `open_batch` validates the exact framing before advancing replay; truncation,
  overlap, count mismatch, and trailing bytes reject without partial delivery.
- `seal_large`: one payload of at most `28672` bytes carried as an `N = 1`
  batch frame; the `MAX_BATCH_PLAINTEXT` body bound still applies.

**V1-5.10 [I] Handshake message limit.** `MAX_HANDSHAKE_MESSAGE = 1024` bytes
is the largest handshake message the implementation accepts **[I]**.

---

## 6. Session message grammar (`ProcessMessage`)

This is the live application grammar carried inside record plaintext in every
CLI path: `Data`, `DeliveryAck`, `Resume`, `ReadinessRequest`,
`ReadinessResponse`, `PmtuProbe`, `PmtuProbeAck`.

**V1-6.1 [N] Frame header.** `NK` (`0x4e 0x4b`) `|| 0x01` (process-message
version) `|| kind:u8`; total message length `<= 4096`
(`PROCESS_FRAME_MAX`). A shorter-than-4-byte input, wrong magic, wrong version,
or a length outside the exact per-kind length is rejected.

| kind | name | exact length | fields after the 4-byte header |
|---:|---|---:|---|
| 1 | `Data` | `30 + len` | `session:u64be`, `stream:u64be`, `offset:u64be`, `len:u16be`, `data[len]`; `len >= 1` |
| 2 | `DeliveryAck` | 36 | `session:u64be`, `stream:u64be`, `offset:u64be`, `len:u64be` |
| 3 | `Resume` | 69 | `session:u64be`, `delivery_epoch:u64be`, `key_phase:u8`, `path_generation:u64be`, `expires_at_ms:u64be`, `token[32]` |
| 4 | `ReadinessRequest` | 44 | `session:u64be`, `target_path:u64be`, `path_generation:u64be`, `delivery_epoch:u64be`, `challenge_id:u64be` |
| 5 | `ReadinessResponse` | 45 | the five kind-4 fields, then `admitted:u8` (`0`/`1` only) |
| 6 | `PmtuProbe` | `24 + padding_len` | `path_generation:u64be`, `probe_id:u64be`, `probe_size:u16be`, `padding_len:u16be`, `padding_len` zero bytes |
| 7 | `PmtuProbeAck` | 22 | `path_generation:u64be`, `probe_id:u64be`, `probe_size:u16be` |

`PROCESS_DATA_HEADER_LEN = 30`, `PROCESS_PMTU_PROBE_HEADER_LEN = 24`,
`PROCESS_PMTU_PROBE_ACK_LEN = 22`.

Kinds 6 and 7 (`PmtuProbe`, `PmtuProbeAck`) are **[N] message grammar** — the
bytes and exact lengths above are frozen — while the PLPMTUD **feature** that
uses them is opt-in research and **[I]** (`V1-9.8.1`). Freezing the grammar
does not make PLPMTUD a v1 binding capability.

**V1-6.2 [N] Semantics.**

- `Data` carries one Session stream record; an empty `data` is rejected.
- `DeliveryAck` carries a logical Session confirmation for
  `(session, stream, offset, len)`; it is the only message that can confirm
  Session delivery (`V1-8.1`).
- `PmtuProbe` padding must be all zero and its length must equal `padding_len`
  exactly; a probe never carries application bytes, is never delivered, and is
  never reflected.
- `PmtuProbeAck` is bound to the exact `(path_generation, probe_id,
  probe_size)` triple.
- `Resume` and `ReadinessRequest`/`ReadinessResponse` are control traffic;
  they never carry application data.

**V1-6.3 [N] Max Data payload.** A `Data` payload is bounded by the enclosing
record's plaintext budget: `30 + len(data) <= 4096` in the authenticated record
domain and `30 + len(data) <= 1200` when the record is an unreliable datagram
(`V1-5.8`). The latter gives the 1170-byte application-datagram maximum
(`PERIODIC_BYTES_MAX`, `MAX_DATA_FRAME_BYTES` derive from it).

---

## 7. Frame list grammar (defined; no live path in v1)

**V1-7.1 [N] Syntax.** A SessionRecord payload may be a list of frames:
`type:u8 || length:u16be || payload[length]`, `1..=64` frames, frame payload
`<= 1024` bytes, whole list `<= 4096` bytes. Type bit `0x01` is the ignorable
bit; `0xf0..=0xff` are reserved and rejected. Known types: `Data` 0x00,
`DeliveryAck` 0x02, `Close` 0x04, `PathChallenge` 0x06, `PathResponse` 0x08,
`Datagram` 0x0c (`PathChallenge`/`PathResponse` payload is exactly 8 bytes;
`Close` is a payload-carrying frame whose empty payload is valid). Unknown
critical types reject; unknown ignorable types are retained and skipped.

**V1-7.2 [I] No live user.** In the v1 tree this grammar is implemented and
vector-tested (`neko-wire`) but no live CLI datagram or TCP path carries a
frame list; the live path is `ProcessMessage` (§6). The frame grammar is
reserved for future use and is not the v1 wire grammar of any command.

**V1-7.3 [N] Outer NK record.** `NK || version(0x00) || type || flags(0x00) ||
length:u32be || payload[length]`, `length <= 4096`. Types: `1 = Data`,
`2 = Ack`, `3 = PathChallenge`. Trailing bytes, unknown type/version, non-zero
flags, and mismatched length are rejected. In the live tree this outer record
is used to carry the `Ack` payload (§9.2.3) and is otherwise only codec-level.

---

## 8. Session semantics

**V1-8.1 [N] Delivery evidence.** A stream is an ordered byte sequence; a
record is `(stream, offset, data)`. Delivery evidence is per stream and
monotonic: a confirmed watermark never decreases; a `DeliveryAck` from an old
`delivery_epoch` is rejected; complete duplicate insertion with an admissible
context is idempotent; conflicting bytes at one offset, or a novel byte inside
an already-advanced range, are rejected. An overlap that would bridge an
uncovered gap is rejected; the ledger never synthesizes missing bytes.
`Unsent -> InFlight` is a local queue/send transition and carries no delivery
evidence.

**V1-8.2 [N] Evidence domains.** Carrier packet ACKs and path validation are
not Session delivery evidence. `confirm_received` means the peer accepted the
logical bytes for transport delivery; it does not claim application delivery or
an application side effect.

**V1-8.3 [N] Default runtime limits** (`RuntimeLimits::default()`):

| field | default |
|---|---:|
| `max_streams` | 1 |
| `max_queue_records` | 64 |
| `max_queue_bytes` | 65 536 (64 KiB) |
| `max_total_bytes` | 1 048 576 (1 MiB) |
| `max_record_bytes` | 1200 |
| `max_session_window` | 1 048 576 |
| `max_stream_window` | 262 144 |
| `idle_timeout_ms` | 30 000 |
| `close_timeout_ms` | 5 000 |

**V1-8.4 [N] Hard runtime ceilings** (`HARD_MAX_*`): streams 4 096, queue
records 65 536, queue bytes 16 MiB, total bytes 64 MiB, record bytes 1 MiB;
stream identifier `0..=u64::MAX-1`.

**V1-8.5 [N] Retention boundedness (D078).** Confirmed prefix and confirmed
send bytes are released through `release_confirmed_prefix` /
`release_confirmed_send`; `total_bytes` accounting is conservative. The event
history is a ring buffer of `EVENT_HISTORY_CAP = 4096` events; drops are
counted in `events_dropped()`. These guarantee bounded retained history for a
long-lived Session.

**V1-8.6 [N] Ledger defaults** (`neko-session` ledger model): `max_reorder =
64`, `max_streams = 64`, `max_connection_bytes = 1 MiB`, `max_offset_jump = 1
MiB`.

---

## 9. Carrier

### 9.1 UDP datagram carrier

**V1-9.1.1 [N]** One UDP datagram carries exactly one sealed record
(§5.4/§5.8). No length prefix, no padding, no concatenation. A datagram that is
not a valid sealed record is dropped. UDP provides no ordering or
retransmission by itself; the recovery layer (§9.2) is opt-in.

### 9.2 Reliable-UDP recovery (R9)

**V1-9.2.1 [N] Packet number.** In the live reliable-UDP path, the Carrier
packet number of a datagram **is** the `u64` sequence already present as the
first 8 bytes of the sealed record (`V1-5.4`); no extra header is added. The
separate `encode_packet`/`decode_packet` helper (8-byte BE packet number
followed by an NK record) is defined grammar but is **not** used by any live
path (`V1-7.3`, §14).

**V1-9.2.2 [N] Packet-number space.** Full `u64`, monotonic per direction,
exhaustion at `u64::MAX` fails closed (corpus error code
`PacketNumberExhausted`; the implementation variant is `Error::Exhausted` in
`neko-reliable`). Duplicate
packet numbers, empty ack-eliciting packets, and excess state are rejected
atomically.

**V1-9.2.3 [N] ACK payload** (`neko-wire`, carried as the payload of an outer
`RecordType::Ack` record, sealed like any other record):

```text
largest_observed: varint
ack_delay_us:     varint
range_count:      u8          (0..=32, MAX_ACK_RANGES)
range[range_count]: { start: varint, end: varint }
```

Ranges are inclusive, `start <= end`, strictly ascending, non-overlapping and
non-adjacent (they MUST already be merged); `largest_observed >= end` of every
range. Truncation, more than 32 ranges, range inversion, non-canonical ranges,
non-canonical varints, `u64` overflow, `largest_observed` below the ranges, and
trailing bytes are rejected. A decode/encode round trip is byte-identical.

**V1-9.2.4 [N] Loss and PTO constants.** Packet-threshold loss `3`
(`PACKET_THRESHOLD`); time-threshold loss `9/8` of `max(latest RTT, smoothed
RTT)`; RTT state in microseconds (latest / min / smoothed / variance); PTO =
smoothed RTT + `max(4*variance, granularity)` + max ACK delay with saturating
exponential backoff; `PERSISTENT_CONGESTION_PTO_THRESHOLD = 3` collapses the
Reno window to `2 * MSS`. Loss schedules frame identifiers; it never
retransmits an old packet image.

**V1-9.2.5 [N] State limits.** Defaults: at most `4096` sent packets
(`DEFAULT_MAX_SENT_PACKETS`) and `64` frame references per packet
(`DEFAULT_MAX_FRAMES_PER_PACKET`); hard ceilings `65536` and `1024`. Engine ACK
range hard ceiling `4096` (`HARD_MAX_ACK_RANGES`); the wire bound is 32
(`V1-9.2.3`).

**V1-9.2.6 [N] Congestion.** Reno baseline: initial window `10 * MSS`, loss
halves the window down to at least `2 * MSS`, with a pacing-interval model.
This is a baseline, not a performance commitment.

**V1-9.2.7 [N] Initial-phase PTO (D079).** The first two reliable records are
owned from first send. The client retransmits still-outstanding records when
the PTO deadline is earlier than the application deadline; a retransmission
re-seals the frame (fresh packet number), passes congestion admission on the
re-sealed length, and rolls back without positive evidence if the socket send
fails. A refused Session receive on the server is a typed rejection
(`udp_record_rejected`, `V1-11.3`) and produces no packet ACK and no
`DeliveryAck`. On `charge_input` failure of the retained pre-auth owner the
server rejects that one datagram, releases the retained owner once, clears the
cached first-Noise response, and continues (`V1-9.2.8`).

**V1-9.2.8 [N] Retained pre-auth input budget (D079).** A retained
pre-auth ticket admits `4` input packets and `8192` bytes
(`PreauthLimits::default()`), `2048` response bytes and `4` response packets;
an exhausted post-auth allowance does not terminate the responder
(`udp_preauth_input_budget_exhausted`, one dropped datagram). No budget is
refunded or reset.

*D082 note — amends V1-9.2.8 for the UDP carrier.* This note amends/supersedes
the `4` input / `4` response packet figures of V1-9.2.8 for the UDP carrier
(all UDP admission sites: `server --transport udp`, `failover-server`,
`endpoint-rebind-server`; TCP and every non-UDP admission keep
`PreauthLimits::default()` `4` / `4`). A UDP ticket admits `12` input packets
and `12` response packets (`PreauthLimits::UDP_RETRY`); the `8192` / `2048`
byte ceilings, the 3x amplification bound and the "no budget is refunded or
reset" rule are unchanged. The duplicate check for a byte-identical hello or
cached first-Noise retry stays after `charge_input`: every replay is still
charged one input (and one response when answered), and the 13th input of a
UDP ticket is refused with the ticket terminal.

**V1-9.2.9 [I] Process-level pre-auth admission defaults**
(`ProcessPreauthLimits::default()`): 8 states per source, 1 024 global, 16 KiB
per state, 16 MiB global, 4 queued per source, 256 global, 64 KiB input bytes
per source, 64 input packets per source, 8 MiB input bytes per 1 s window,
8 192 input packets per window, 4 096 work units per packet, 131 072 per
source, 1 048 576 per window, 2 048 response bytes per source, 4 response
packets per source, 256 KiB response bytes per window, 512 response packets
per window, `admission_window_ms = 1000`, `idle_timeout_ms = 1000`,
`max_lifetime_ms = 5000`, `response_send_deadline_ms = 100`.

*D082 note — amends V1-9.2.9 for the UDP carrier.* This note amends/supersedes
the `idle_timeout_ms = 1000` and `4 response packets per source` figures of
V1-9.2.9 for states admitted for the UDP carrier. A state admitted with a
carrier profile (`admit_state_with_profile`) replaces only that state's
`idle_timeout_ms`, `max_lifetime_ms` and per-source response-packet ceiling,
validated inside these process ceilings (`idle <= lifetime <= max_lifetime_ms`;
`1 <= response_packets_per_source <= max_response_packets_per_window`;
out-of-range is rejected at admission). `PreauthCarrierProfile::UDP` is
`idle 2000 ms / lifetime 5000 ms / 12 response packets per source`; a state
admitted without a profile (TCP and every non-UDP admission) keeps
`idle 1000 ms` and `4` per-source response packets. Every other value above,
including the shared window counters, is unchanged.

### 9.3 TCP carrier

**V1-9.3.1 [N]** A TCP carrier stream is a sequence of frames:
`length:u32be || record` where `record` is one sealed record (§5.4). TCP
supplies ordering and reliability; the TCP carrier carries **no** packet-ACK
layer, and Session `DeliveryAck` remains a separate logical confirmation.

### 9.4 Failover and readiness

**V1-9.4.1 [N] Shape.** Primary carrier UDP, fallback carrier TCP. A failover
switches the Session's carrier after a bounded failure decision; uncertain
records are retransmitted over TCP. The receiver accepts a record id once,
treats exact duplicate bytes as idempotent, and rejects conflicting reuse.

**V1-9.4.2 [N] Readiness handshake.** A TCP standby path is promoted only
after exactly `3` authenticated `ReadinessRequest`/`ReadinessResponse` probes
(`READINESS_PROBES = 3`, challenge ids `1..=3`); each probe read/write has a
`1 s` bound (`READINESS_PROBE_TIMEOUT`) and the whole sequence has a `3 s`
bound (`READINESS_SEQUENCE_TIMEOUT`). Wrong tuple, unadmitted, replay, tamper,
or incomplete proof is rejected before promotion.

**V1-9.4.3 [N] Migration back** to UDP is never automatic: it is an explicit
Carrier Manager transition with the same path generation, path-challenge
validation, a healthy sample, a score margin, and a minimum hold count.

**V1-9.4.4 [I]** Health-score weights (`SCORE_BASE 10 000`, RTT weight 1, loss
weight 5, PTO weight 1 000, healthy thresholds loss permille 500 / PTO 3) and
the number of consecutive PTO observations that triggers a hard failure (3) are
implementation policy, not frozen wire.

### 9.5 Resume binding

**V1-9.5.1 [N]** A resume binding is `ResumeWireBinding` carried by
`ProcessMessage::Resume` (kind 3, §6): `session_id:u64`, `delivery_epoch:u64`,
`key_phase:u8`, `path_generation:u64`, `expires_at_ms:u64`, `token[32]`. The
binding is validated before any resumed application data is admitted; a binding
with a mismatched tuple, expired timestamp, or wrong phase/generation is
rejected.

### 9.6 Endpoint rebind (experimental label retained; in v1)

**V1-9.6.1 [N]** A peer may change its source endpoint (NAT rebinding). A
rebound endpoint is accepted only after verification against the same peer
identity/tuple; old endpoint traffic is not silently mixed into the Session
after the rebind is accepted. The `endpoint-rebind-server` /
`endpoint-rebind-client` command is the v1 surface for this (`V1-1.7`); the
experimental label is retained (`V1-1.9`).

**V1-9.6.2 [N] Failover path does not wire endpoint promotion.** In v1 the
NAT/endpoint-change path is implemented and evidenced only by the experimental
`endpoint-rebind` command. The failover command does **not** promote a changed
endpoint; failover-path endpoint promotion is a post-v1 roadmap item and no v1
clause claims it. Endpoint-rebind script evidence must not be read as failover
NAT capability.

### 9.7 Multistream (experimental label retained; in v1)

**V1-9.7.1 [N]** A Session may carry multiple streams; the stream identifier is
the `stream_id` in the record context (`V1-5.3`) and the stream field of `Data`
/ `DeliveryAck`. Per-stream delivery evidence is independent; an ACK for one
stream never confirms another. Default CLI ceiling: `1..=16` streams
(`MULTISTREAM_STREAMS_MAX` in measurement mode `256`). The `multistream`
command is in the v1 scope with its experimental label retained (`V1-1.7`
`V1-1.9`).

### 9.8 PLPMTUD (D067) — opt-in research, not a v1 binding surface

**V1-9.8.1 [I] Opt-in research.** PLPMTUD is an opt-in research feature, not a
v1 binding surface (`V1-1.7`). When it is enabled, path MTU is raised only by
an explicitly opt-in, authenticated `PmtuProbe`/`PmtuProbeAck` exchange
(`V1-6.1` kind 6/7) bound to the exact `(path_generation, probe_id, probe_size)`.
One probe may be outstanding; retries are bounded; a new path generation
discards prior probe evidence. Probe plaintext bounds: `PLPMTUD_MAX_MTU = 1500`;
`max_probe_plaintext` = 1422 (IPv4) / 1402 (IPv6).

**V1-9.8.2 [N] No ICMP trust.** Unauthenticated ICMP is never a trust input
for MTU, path validation, or delivery evidence (D067).

### 9.9 FEC — v1 non-commitment

**V1-9.9.1 [NC]** A bounded systematic XOR FEC candidate exists in the tree
(2–32 data symbols + one parity symbol, one-loss recovery). v1 does not commit
to it and it is disabled by default.

### 9.10 Concurrent multipath — v1 non-commitment

**V1-9.10.1 [NC]** Concurrent UDP+TCP striping/aggregation is disabled and not
part of v1.

### 9.11 0-RTT — v1 non-commitment

**V1-9.11.1 [NC]** 0-RTT / early data is explicitly disabled and not part of
v1.

### 9.12 SOCKS5 entry — research-scope entry in v1

**V1-9.12.1 [N]** `socks-server` / `socks-client` (D071/D072) is in the v1
scope as a **research-scope entry** (`V1-1.7`, `V1-1.9`): a SOCKS5 CONNECT
subset over a neko TCP Session — TCP-only, one SOCKS connection = one Session
stream, explicit target allow-list (no entries, no start), no authentication
other than the neko Noise handshake, application record tags `0x00` data /
`0x01` FIN / `0x02` CONNECT request / `0x03` CONNECT reply,
`PUMP_WINDOW = 6` records, `MAX_CONNS = 16` concurrent connections. The
research-scope label is retained; being in the v1 scope does not claim a proxy
or tunnel service shape beyond this research-scope entry.

The entry's enablement condition is `NEKO_MEASUREMENT=1`: `socks-server` /
`socks-client` refuse to start without it (and the allow-list `no entries, no
start` stays, `socks.rs:316`). That enablement condition is **part of the v1
contract for the SOCKS5 entry**, not a measurement-only relaxation of
`V1-10.2`.

---

## 10. CLI surface and limits

**V1-10.1 [N] Bounded CLI.** The CLI remains a bounded probe, not a service
(no daemon, no listener beyond the bounded run); being in the v1 scope
(`V1-1.7`) does not turn it into a service. **[N]** limits below are the
ceilings a v1 conformance test may rely on and, for the v1-scope commands
(failover, periodic, endpoint-rebind, multistream, socks), the current
candidate values are the **v1 defaults**; **[I]** values are implementation
detail.

| item | value | marker |
|---|---|---|
| `--bytes` ceiling, plain echo (`MAX_BYTES`) | 1–1200 | [N] |
| `--bytes` ceiling, frame-wrapped commands (`MAX_DATA_FRAME_BYTES`, `PERIODIC_BYTES_MAX`) | 1–1170 | [N] |
| `--count` exchange ceiling | 1–64 | [N] |
| periodic `--count` | 1–600 | [I] |
| exchange duration | 1–30 s (`MAX_DURATION`) | [N] |
| workload / periodic duration | 1–600 s (`MAX_WORKLOAD_DURATION`) | [N] |
| ports (v1 range, D081 follow-up) | 1024–65535 (`MIN_PORT`..=`MAX_PORT`) | [N] — defaults unchanged |
| default UDP port / TCP port | 40081 / 40080 | [I] |
| periodic `--interval-ms` | 100–5000 | [N] |
| periodic `--setup-timeout-ms` | 1–10 000 (default 5 000) | [N] |
| periodic `--ack-timeout-ms` | 1–10 000 (default 1 000) | [N] |
| post-handshake malformed bound (client reliable-UDP delivery-ack receive owner, `V1-11.4`) | 3 (`MAX_POST_HANDSHAKE_MALFORMED`) | [N] |
| multistream streams | 1–16 | [N] |
| SOCKS5 connections | 16 (`MAX_CONNS`) | [I] |
| `NEKO_MEASUREMENT=1` duration | 86 400 s | [I] |
| `NEKO_MEASUREMENT=1` exchange count | 13 980 | [I] |
| `NEKO_MEASUREMENT=1` periodic count | 65 530 | [I] |
| `NEKO_MEASUREMENT=1` periodic bytes | 32 MiB | [I] |
| `NEKO_MEASUREMENT=1` multistream streams | 256 | [I] |
| address families | IPv4, IPv6 (`V1-2.5`) | [N] |
| v1-scope commands | failover, periodic, endpoint-rebind, multistream, socks | [N] (`V1-1.7`) |
| research-only commands | `lab`, `bulk-*`, `scheduler-fairness`, `workload`, `key-update`, `NEKO_MEASUREMENT=1` relaxations | [NC] not in the v1 binding surface |
| base commands (not v1-scope) | `client`, `server`, `probe` — `research` maturity; not in the v1-scope command list | [NC] classification only |
| diagnostic / utility (not v1-scope) | `health-observe` (experimental), `keygen`, `capabilities` (utility) — not in the v1-scope command list | [NC] classification only |

**V1-10.2 [N] Measurement mode is research-only.** `NEKO_MEASUREMENT=1` has
two distinct roles: (a) ceiling relaxations for limit measurement only — not
part of the v1 binding surface; (b) the enablement gate of the `bulk-*`
research commands and of the SOCKS5 entry (`V1-9.12.1`) — for the SOCKS5 entry
that gate is part of the v1 contract for the entry. With the variable absent or
different from `1`, the default ceilings above always apply and the SOCKS5
entry does not start.

**V1-10.3 [I] Capabilities report.** `capabilities --json` emits
`schema = nekomusume.capabilities.v1` with a secret-free limit report. The
exact field list is diagnostic, not wire.

---

## 11. Error and rejection semantics

**V1-11.1 [N] Uniform external failure.** All authenticated-record failures
collapse to one non-sensitive rejection class (`SessionRejected`); no oracle
distinguishes bad key, bad tag, bad context, replay, or oversize.

**V1-11.2 [N] Rejection is non-mutating.** A rejected unit does not change
delivery watermarks, does not confirm anything, and does not produce a
positive evidence event. An oversize datagram record is rejected before open
and before replay mutation.

**V1-11.3 [I] Diagnostic event names.** Typed diagnostics such as
`udp_record_rejected` (`stream`, `offset`, `len`, `expected`, `reason`),
`udp_preauth_input_budget_exhausted`, `malformed_or_unadmitted`,
`r9_udp_pto_fired`, `r9_udp_retransmit_sent` and the `failover_accounting`
counters are the evidence vocabulary of the current implementation. They are
informative: names and JSON shape may change without a v1 revision. Any
diagnostic MUST be secret-free (no keys, no payload bytes, no peer addresses).

**V1-11.4 [N] Bounded malformed handling (client reliable-UDP receive owner).**
The bound `MAX_POST_HANDSHAKE_MALFORMED = 3` is scoped to the client's
reliable-UDP delivery-acknowledgement receive owner (`recv_udp_delivery_ack`):
once that owner has classified a third post-handshake malformed or unadmitted
datagram within one bounded operation, the owner stops with an error. The
server has no such counter: an authenticated datagram whose plaintext is not an
admitted `ProcessMessage` is ignored and the server continues.

---

## 12. v1 non-commitments (explicit)

v1 does not commit to any of the following; none may be inferred from a
clause marked [N] or from code presence:

1. ICMP / ICMPv6 carrier as a v1 capability (post-v1 roadmap — item 13 and
   `V1-1.11.1`; `docs/notes/icmp-carrier-feasibility-20261223.md`, D081);
   raw-IP protocol 253/254, GRE, ESP, SCTP, DCCP.
2. Traffic appearance / protocol mimicry, padding to a fixed size, or
   decoy traffic.
3. FEC enablement, concurrent multipath/aggregation, 0-RTT/early data.
4. UDP carrier proxy entry (D073 deferred), or any proxy/tunnel service shape
   beyond the in-v1 research-scope socks entry (`V1-9.12`).
5. NAT traversal, hole punching, rendezvous, or automatic peer discovery;
   NAT mapping change inside the failover path (endpoint change is the
   experimental `endpoint-rebind` command only — `V1-9.6.2`; failover-path
   endpoint promotion is a post-v1 roadmap item).
6. Key rotation beyond one `key_phase` step (`V1-5.7`); post-quantum or
   alternate cipher suites; any trust-store or identity format.
7. Persistence, resumption across process restart, crash recovery of keys or
   replay state.
8. Platform coverage beyond Linux (v1 covers IPv4 and IPv6 on the Linux
   research platforms — `V1-2.5`); general IPv6 reachability evidence beyond
   what `docs/status.md` records.
9. Performance numbers, fairness guarantees, or any comparison with Hysteria2.
10. Privileged ports (<1024), port hopping, or multi-port parallelism.
11. Interoperability with any previous frozen release (none exists).
12. The research-only commands and features (`lab`, `bulk-*`,
    `scheduler-fairness`, `workload`, `key-update`, `NEKO_MEASUREMENT=1`
    relaxations, PLPMTUD opt-in) as part of the v1 binding surface (`V1-1.7`).
13. An ICMP last-resort carrier in v1, and failover-path endpoint promotion —
    both post-v1 roadmap (`V1-1.11.1`, `V1-9.6.2`).
14. Host network reconfiguration: route/DNS/DHCP/NAT-rule/firewall changes,
    transparent proxying, TUN takeover, or global traffic hijack (`V1-1.10`).
15. A security audit statement or production-readiness statement.

---

## 13. Canonical vector corpus and conformance evidence

**V1-13.1 [N]** `fixtures/canonical-vectors.v1.json` is the frozen canonical
conformance corpus v1: 42 vectors, 10 required domains
(`negotiation`, `wire`, `frame`, `ack`, `reliable_udp`, `datagram`,
`key_update`, `carrier_transition`, `close`, `error`), `schema_revision = 1`,
`freeze = true`, identity `corpus_sha256 =
f12030c543e37933d44246fbe3c3040d7dc570e559beb38d263fca21f2651339`
(content-addressed over the canonical JSON with the hash field omitted).
Every row executes each oracle it marks true: 20 rows run all three checks (encode
equals bytes, decode bytes equals expected, round trip equals bytes); 15
expected-failure rows are decode-only (`decode_bytes_equals_expected`); 7
`state_only` rows execute no oracle. Every non-`state_only` row marks at least
one oracle true (`scripts/validate-canonical-vectors.py`).

**V1-13.2 [N] Corpus immutability.** The corpus identity is content-addressed;
adding or changing one row produces a different identity. v1 **references** the
existing 42 rows and MUST NOT edit them. New byte grammars (for example the
ACK payload of `V1-9.2.3`) are covered by ordinary unit tests today and are
proposed as a separate follow-up vector set in
[`v1-freeze-gaps.md`](v1-freeze-gaps.md), never by editing the v1 corpus.

**V1-13.3 [N] Vector coverage of the frozen surface.**

| v1 clause | corpus rows | byte-level? |
|---|---|---|
| `V1-4.1`–`V1-4.3` negotiation | `negotiation.*` (6) | yes |
| `V1-7.3` outer NK record | `wire.record-*`, `wire.bad-version`, `wire.truncated`, `error.trailing` (6) | yes |
| `V1-7.1` frames | `frame.*`, `close.empty` (14) | yes |
| `V1-3.1` varint | `varint.*` (9) | yes |
| `V1-9.2.3` ACK payload | `ack.range-max` (1) | `state_only` — no bytes |
| `V1-9.2.1` packet number | `reliable.packet-overflow` (1) | `state_only` — no bytes |
| `V1-5.8` datagram bound | `datagram.oversized` (1) | `state_only` — no bytes |
| `V1-5.7` key phase | `key-update.*` (2) | `state_only` — no bytes |
| `V1-9.4.3` path transition | `carrier.transition-*` (2) | `state_only` — no bytes |
| `V1-6.1` `ProcessMessage` | — | no corpus rows; unit tests only |
| `V1-5.2`–`V1-5.4` prologue, binding, record layout | — | no corpus rows (ciphertext is key-dependent) |

`state_only` rows freeze the state-level expectation only; they are not
byte-level conformance evidence.

---

## 14. Corrections and supersession of earlier specification texts

Earlier candidate texts stay in the repository as historical evidence and are
**not** edited by D080. Where they disagree with this document on a **[N]**
clause, this document governs v1.

| earlier text | its statement | v1 position |
|---|---|---|
| `docs/spec/m0-wire-format.md` | frame known types end at `PathResponse` 0x08 | **V1-7.1** adds `Datagram` 0x0c (implemented and vector-covered in the v1 corpus) |
| `docs/spec/m0-wire-format.md` | `encode_varint` "not yet assigned to a protocol field" | **V1-9.2.3** assigns canonical LEB128 to the ACK payload fields |
| `docs/spec/m0-wire-format.md` | no packet header, no ACK payload grammar | **V1-9.2.1**, **V1-9.2.3** |
| `docs/spec/m0-wire-format.md` | record grammar only (outer NK) | **V1-6.1** `ProcessMessage` is the live application grammar; **V1-7.2** the frame list has no live user |
| `docs/spec/m2-udp-recovery.md` | qualitative limits ("configured range count", "at most 4096 packets") | **V1-9.2.4**, **V1-9.2.5** add the exact constants and hard ceilings |
| `docs/spec/m5-release-readiness-gate.md` | "1–1200-byte payloads, 1–30-second duration" | **V1-10.1** distinguishes 1200 (echo) from 1170 (frame-wrapped), and 30 s from 600 s workload duration |
| `docs/spec/m5-release-readiness-gate.md` | "protocol freeze … remain blocked" (status note) | D080 freezes a **v1 specification**, not the release gate; the gate's "protocol freeze" claim remains blocked — D080 is an internal candidate specification freeze, not an exception — and the gate's status is unchanged and release approvals remain blocked |
| `docs/spec/m5-release-readiness-gate.md` | "bounded probe runtime boundary" (1–1200 B / 1–30 s / one exchange); "no command in this repository should silently widen that boundary" | the v1 scope decision (`V1-1.7`, D080) puts periodic (1–600 s) and multistream in the v1 surface, with 1170 B frame-wrapped/periodic payloads and 600 s durations — an **explicit** scope decision, not a silent widening; the gate's `Status: blocked` is unchanged |
| `docs/spec/m5-release-readiness-gate.md` | "permits only TCP/UDP ports 40080–40100" | **V1-2.3**, **V1-10.1** (D081 follow-up): the CLI accepts `1024..=65535` on every port flag and refuses `<1024` by default; defaults 40080/40081 unchanged. An explicit decision (D081), not a silent widening; the m5 text stays as history and `Status: blocked` is unchanged |
| `docs/specs/nekomusume-session-v0.md` | provisional entry point, not frozen | **V1** replaces it as the normative entry point; v0 remains as history |
| `docs/spec/m2-plpmtud.md` | no numeric MTU bounds | **V1-9.8.1** — now **[I]**, not frozen: opt-in research — gives `PLPMTUD_MAX_MTU = 1500` and 1422/1402 probe plaintext; the kind 6/7 grammar stays [N] in **V1-6.1** |
| `docs/spec/m2-fec.md`, `m4-*.md` | candidate/disabled | **V1-9.9**–**V1-9.11**, **V1-12**: v1 non-commitments |
