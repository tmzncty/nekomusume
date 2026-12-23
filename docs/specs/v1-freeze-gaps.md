# v1 specification — document/code difference ledger and vector gap proposal

**Status: review input for D080 (v1 freeze candidate). Not normative.**

This ledger is the section-by-section comparison behind
[`nekomusume-v1.md`](nekomusume-v1.md). It pairs the earlier candidate spec
texts with the code at the D080 freeze point (`a52986c`) and records, for each
difference, which side is authoritative for v1.

Nothing in this file changes code. Old spec files
(`docs/spec/m0-wire-format.md`, `docs/spec/m2-*.md`, `docs/spec/m3-*.md`,
`docs/spec/m4-*.md`, `docs/spec/m5-release-readiness-gate.md`,
`docs/specs/nekomusume-session-v0.md`) are historical evidence and are not
edited by D080; the v1 document carries the corrections in its §14.

## Classes

| class | meaning | action in D080 |
|---|---|---|
| **D1 — stale spec text** | the spec text says X, the code does Y and Y is the intended behaviour | v1 §14 records the correction; the old text stays as history |
| **D2 — code has, spec had not written it down** | a live byte grammar / limit exists only in code | written into v1 as **[N]** |
| **D3 — implementation gap or candidate-only** | spec or code implies something that is not implemented, or exists only as a model with no live path | recorded as **[NC]** or as an open gap in v1 §12 |
| **D4 — not a normative difference** | naming, diagnostic text, timing, harness detail | left informative |

## 1. Wire / negotiation (`neko-wire`, `docs/spec/m0-wire-format.md`)

| # | earlier text | code at `a52986c` | class | v1 clause |
|---:|---|---|---|---|
| 1 | frame known types: Data 0x00, DeliveryAck 0x02, Close 0x04, PathChallenge 0x06, PathResponse 0x08 | also `FRAME_DATAGRAM = 0x0c`, covered by corpus rows `frame.datagram-small`, `frame.datagram-max-1024` | D1 | V1-7.1 |
| 2 | `encode_varint` "not yet assigned to a protocol field" | `encode_ack`/`decode_ack` use canonical LEB128 for `largest_observed`, `ack_delay_us`, every range `start`/`end` | D1 | V1-9.2.3 |
| 3 | no packet header documented | `PACKET_HEADER_LEN = 8`, `encode_packet`/`decode_packet` (`u64be` packet number + NK record) exist in `neko-wire` | D2 (grammar) — see #4 for use | V1-7.3, V1-9.2.1 |
| 4 | — | `encode_packet`/`decode_packet` have **no live user**; the live reliable-UDP path uses the sealed record's own 8-byte sequence as the packet number | D3 (defined grammar without a live path) | V1-9.2.1, V1-7.2 |
| 5 | frame list documented as "candidate authenticated SessionRecord" | `encode_frames`/`decode_frames` only used by `neko-bench`; no live CLI datagram carries a frame list — the live application grammar is `ProcessMessage` | D2/D3 | V1-6.1, V1-7.2 |
| 6 | `MAX_ACK_RANGES` not documented in any spec text | `MAX_ACK_RANGES = 32` in `neko-wire` | D2 | V1-9.2.3 |
| 7 | negotiation binding mentioned without bytes | `authenticated_binding` bytes = domain `"nekomusume/version-negotiation/v1\0"` + `u16be`-prefixed hello, response + `u16be` selected | D2 | V1-4.4 |
| 8 | `NEGOTIATION_VERSION` value not stated in `m0-wire-format.md` | `NEGOTIATION_VERSION = 0`, `MAX_NEGOTIATION_VERSIONS = 16` | D2 | V1-4.1, V1-4.5 |

## 2. Record protection (`neko-crypto`)

| # | earlier text | code at `a52986c` | class | v1 clause |
|---:|---|---|---|---|
| 9 | Noise pattern named in ADR only (`Noise_IK_25519_ChaChaPoly_SHA256`) | `noise_ik_params()` returns exactly that name; implemented | D2 (now normative) | V1-5.1 |
| 10 | prologue composition not specified in a spec document | `"nekomusume/noise-ik/v0\0"` + unbound `domain`, or bound form with `u16be` lengths; domain `1..=128`, binding `1..=256` | D2 | V1-5.2 |
| 11 | record context layout not specified | 26 bytes: `delivery_epoch:u64be`, `key_phase:u8`, `path_generation:u64be`, `stream_id:u64be`, `direction:u8` (initiator 1, responder 0) | D2 | V1-5.3 |
| 12 | record layout not specified | `sequence:u64be || AEAD(context || plaintext)`, overhead 44 = 8 + 26 + 16; min record 24 bytes | D2 | V1-5.4, V1-5.5 |
| 13 | replay window size not specified in a spec text | `MAX_REPLAY_WINDOW = 64`; window 0 and >64 rejected | D2 | V1-5.6 |
| 14 | "bounded synchronized key-phase update" (D029) | `MAX_KEY_PHASE = 1`; one 0→1 update, resets nonce and replay window | D2 | V1-5.7 |
| 15 | `m2-unreliable-datagram.md` 1200-byte payload cap | matches code: `MAX_UNRELIABLE_DATAGRAM = 1200`, sealed datagram ≤ 1250, oversize rejected before open/replay | — (consistent) | V1-5.8 |
| 16 | batch/large packing documented in D069 only | `MAX_BATCH_PLAINTEXT = 65535 - 26`, batch ≤ 64 records, `seal_large` ≤ 28672 | D2 | V1-5.9 |
| 17 | `MAX_HANDSHAKE_MESSAGE` not specified | 1024 bytes (informative) | D2 | V1-5.10 |

## 3. Session (`neko-session`)

| # | earlier text | code at `a52986c` | class | v1 clause |
|---:|---|---|---|---|
| 18 | `ProcessMessage` byte grammar is in **no** spec document | 7 kinds with exact lengths (30+n / 36 / 69 / 44 / 45 / 24+n / 22), `NK || 0x01 || kind` | D2 | V1-6.1 |
| 19 | default and hard `RuntimeLimits` not tabulated in a spec text | `RuntimeLimits::default()` and `HARD_MAX_*` values | D2 | V1-8.3, V1-8.4 |
| 20 | `m0-session-state.md` gives qualitative ledger bounds | `DEFAULT_MAX_REORDER 64`, `DEFAULT_MAX_STREAMS 64`, `DEFAULT_MAX_CONNECTION_BYTES 1 MiB`, `DEFAULT_MAX_OFFSET_JUMP 1 MiB` | D2 | V1-8.6 |
| 21 | D078 retention documented in the decision only | `release_confirmed_prefix` / `release_confirmed_send`, `EVENT_HISTORY_CAP = 4096`, `events_dropped()` | D2 | V1-8.5 |
| 22 | `ProcessMessage::Data` header includes a `u16` length | payload bound is really `4096 - 30` in the record domain, `1200 - 30 = 1170` in the datagram domain | D2 | V1-6.3 |

## 4. Carrier (`neko-reliable`, `neko-carrier`, `neko-cli`)

| # | earlier text | code at `a52986c` | class | v1 clause |
|---:|---|---|---|---|
| 23 | `m2-udp-recovery.md`: "bounded by a configured range count" | wire 32 (`MAX_ACK_RANGES`), engine hard 4096 (`HARD_MAX_ACK_RANGES`) | D2 | V1-9.2.3, V1-9.2.5 |
| 24 | `m2-udp-recovery.md`: "at most 4096 packets and 64 frame references" | defaults match; hard ceilings 65536 / 1024 not stated in the text | D2 | V1-9.2.5 |
| 25 | `m2-udp-recovery.md`: threshold 3 / 9/8; PTO formula; Reno 10 MSS, floor 2 MSS | matches; `PERSISTENT_CONGESTION_PTO_THRESHOLD = 3` (collapse to 2 MSS) not stated in the text | D2 | V1-9.2.4, V1-9.2.6 |
| 26 | D079 initial-phase PTO and typed rejection in the decision only | matches the decision text; event names stay informative | D4 | V1-9.2.7, V1-11.3 |
| 27 | `m3-tcp-failover.md`: "four-byte big-endian length followed by one bounded frame" | matches `framed.rs` (`u32be || record`) | — (consistent) | V1-9.3.1 |
| 28 | readiness `3` probes / 1 s / 3 s in D064 only | `READINESS_PROBES = 3`, 1 s probe bound, 3 s sequence bound | D2 | V1-9.4.2 |
| 29 | `m2-plpmtud.md` has no numeric MTU bounds | `PLPMTUD_MAX_MTU = 1500`, probe plaintext 1422 (v4) / 1402 (v6) | D2 | V1-9.8.1 |
| 30 | `m2-fec.md`, `m4-0rtt-gate.md`, `m4-concurrent-multipath-gate.md`: candidate / disabled | matches code (disabled) | D3 → **[NC]** | V1-9.9–V1-9.11 |
| 31 | SOCKS5 research entry documented only in D071/D072 and `socks.rs` | implemented behind `NEKO_MEASUREMENT=1`; tags 0x00–0x03, `PUMP_WINDOW 6`, `MAX_CONNS 16` | D3 → **[NC]** | V1-9.12 |
| 32 | pre-auth budget values in ADR/decisions only | `PreauthLimits::default()` 8192 B / 4 packets / 2048 B / 4 response packets; `ProcessPreauthLimits::default()` table | D2 | V1-9.2.8, V1-9.2.9 |

## 5. CLI limits (`crates/neko-cli/src/main.rs`, `measurement.rs`)

| # | earlier text | code at `a52986c` | class | v1 clause |
|---:|---|---|---|---|
| 33 | `m5-release-readiness-gate.md`: "1–1200-byte payloads" | plain echo 1–1200; frame-wrapped commands (`failover`, `endpoint-rebind`) and periodic/bulk records 1–**1170** (`MAX_DATA_FRAME_BYTES = 1200 - 30`) | D1 | V1-10.1 |
| 34 | `m5-release-readiness-gate.md`: "1–30-second duration" | exchange 1–30 s; workload/periodic 1–600 s (`MAX_WORKLOAD_DURATION`); measurement mode 86 400 s | D1 | V1-10.1 |
| 35 | `m5-release-readiness-gate.md`: "one server-side exchange" | still one bounded exchange per run for the probe/failover commands | — (consistent) | V1-10.1 |
| 36 | ports 40080–40100 in `m5` and `status.md` | hard-coded at `main.rs:553-554` (`MAX_PORT`, `!(40080..=MAX_PORT)`), `1965` (failover), `3615` (client), `5509` (probe), plus the capabilities report `123`/`169`/`178`; defaults `--udp-port 40081`, `--tcp-port 40080` | D1 (research restriction; opened by the D081 follow-up — 1024..=65535, defaults unchanged) | V1-2.3, V1-10.1 |
| 37 | count/duration ceilings in `capabilities` text only | `--count` 1–64 (periodic 1–600), measurement 13 980 / 65 530 / 32 MiB / streams 256 | D2 | V1-10.1, V1-10.2 |
| 38 | `status.md` cli row says "1-1200 bytes, 1-30s duration" | same 1170/600 distinction as #33/#34 | D1 (no edit now — proposal in status.md) | V1-14 |

### 5.1 Clauses present in v1 with experimental-only or test-only support

| # | earlier text | code at `a52986c` | class | v1 clause |
|---:|---|---|---|---|
| 39 | §9.5 resume binding had no spec text | `ResumeWireBinding` (69-byte `ProcessMessage::Resume`, kind 3) is validated at admission in `neko-session`; no dedicated resume CLI command — exercised by unit tests only | D2 | V1-9.5.1 |
| 40 | §9.6 endpoint rebind: the failover text implies endpoint change is a carrier concern | only the experimental `endpoint-rebind-server` / `endpoint-rebind-client` command implements and evidences it; the failover path does **not** promote a changed endpoint — a datagram from a changed source is dropped (`if datagram_peer != peer { continue; }`, `main.rs:2258-2260`); V1-9.6.2 states this explicitly | D3 (experimental command only; failover path is a recorded gap) | V1-9.6.1, V1-9.6.2 |
| 41 | §9.7 multistream | `multistream` command (experimental); 1..=16 streams, 256 in measurement mode | D2/D3 (experimental command only) | V1-9.7.1 |

## 6. Implementation gaps recorded, not fixed (no code change in D080)

| gap | detail | v1 treatment | suggested follow-up |
|---|---|---|---|
| G-1 | `encode_packet`/`decode_packet` exists but no live path uses it | [N] grammar, [I] usage | either use it or mark it reserved in a later revision |
| G-2 | frame list (`neko_wire::Frame`) has no live user other than `neko-bench` | §7 [N] grammar, [I] no live user | keep reserved or retire |
| G-3 | `ProcessMessage` kinds 4–7 (readiness, PMTU probe/ack) are exercised by dedicated tests, not by a byte-level canonical vector | [N] grammar, unit-tested | vector set proposal §7 |
| G-4 | SOCKS5 entry is `NEKO_MEASUREMENT=1`-gated research scope | in v1 as a **research-scope entry** (scope decision 2026-12-23, V1-9.12); label retained | separate decision if it should leave research scope |
| G-5 | ICMP / raw-IP / SCTP / DCCP carriers exist only as research entries in `carrier-architecture.md` | [NC] | ICMP memo; others not scheduled |
| G-6 | `neko-session` ledger limits (`max_reorder` etc.) are defaults with no CLI flag | [N] defaults | none required |
| G-7 | `docs/spec/m0-wire-format.md` item 2/3 statements are stale | corrected in §14; old text retained | do not edit old spec file |

## 6.1 Scope decision (maintainer 2026-12-23)

`docs/specs/nekomusume-v1.md` §1.7–§1.9 record the v1 scope decision
(maintainer 2026-12-23, decided by the coordinating session): failover core,
periodic, IPv4+IPv6, endpoint-rebind (experimental label retained),
multistream (experimental label retained), socks entry (research-scope entry)
and the current candidate limits (1170 / 30 s / 600 s) are in the v1 formal
surface; `lab`, `bulk-*`, `NEKO_MEASUREMENT=1` relaxations,
`scheduler-fairness`, `workload`, `key-update`, PLPMTUD (opt-in) stay
research; concurrent multipath and ICMP stay out. The single differentiation is
session-level survival across carrier change (UDP↔TCP); **NAT mapping change
is not wired into the failover path** — only the experimental `endpoint-rebind`
command has it, and failover-path endpoint promotion is a post-v1 roadmap item
(V1-9.6.2, V1-1.8). `docs/spec/m5-release-readiness-gate.md` is unchanged
(`Status: blocked`).

## 7. Canonical vector corpus coverage and follow-up vector proposal

The frozen corpus v1 (`fixtures/canonical-vectors.v1.json`) has 42 rows in 10
required domains and is content-addressed
(`corpus_sha256 = f12030c543e37933d44246fbe3c3040d7dc570e559beb38d263fca21f2651339`).
Editing one row changes the identity, so v1 **references** the corpus and this
proposal is a separate set (a v2 candidate), never an edit of v1.

Covered byte-exactly by v1 rows: negotiation (hello, response, no-overlap,
duplicate, malformed response, unsupported selection), outer NK records (Data,
Ack, PathChallenge, bad version, truncated, trailing), frame list (all six
known variants, unknown ignorable, unknown critical, reserved, truncation,
oversize, 64-frame max, 65-frame overflow, `close.empty`), canonical varint
(0, 1, 127, 128, 16384, `u64::MAX`, non-canonical, truncated, overflow).

### 7.1 Byte grammars with no byte-level vector in v1

| v1 clause | grammar | current coverage | proposed vectors (v2 candidate) |
|---|---|---|---|
| V1-9.2.3 | Ack payload encode/decode | unit tests only (`ack.range-max` is `state_only`) | minimal ACK (0 ranges, largest 0, delay 0); one range; two ranges; 32 ranges (max); 33 ranges (reject); inversion (reject); adjacent/overlapping (reject); `largest_observed` below range end (reject); non-canonical varint inside ACK (reject); trailing byte (reject); round trip of each accepted form |
| V1-9.2.1 / V1-7.3 | 8-byte packet header (`encode_packet`/`decode_packet`) | unit tests only (`reliable.packet-overflow` is `state_only`) | packet number 0; `u64::MAX`; short (<8 bytes) reject; header-only (empty record bytes) round trip |
| V1-6.1 | `ProcessMessage` kinds 1–7 | unit tests only; no corpus rows | one minimal accepted vector per kind (Data 1-byte, DeliveryAck, Resume 69 B, ReadinessRequest 44 B, ReadinessResponse admitted true/false, PmtuProbe padding 0 and padding 16, PmtuProbeAck 22 B); reject vectors for wrong version, wrong magic, wrong exact length per kind, empty Data, non-zero probe padding; round trips |
| V1-4.4 | negotiation binding transcript | not in corpus | hello `v0` + response selected 0 → exact binding bytes; a second hello with two versions |
| V1-5.4 | record layout / context | not in corpus (ciphertext is key-dependent) | cannot be a static ciphertext vector; keep as an implementation oracle note (context bytes 26 can be a pure byte vector: fixed fields → 26 bytes) |
| V1-7.1 | Datagram frame | present (`frame.datagram-small`, `frame.datagram-max-1024`) | already covered |

### 7.2 Constraints a v2 vector set would need

- A new fixture file (for example `fixtures/canonical-vectors.v2.json`) with
  its own `schema_revision` / `corpus_sha256` and its own validator entry;
  v1 stays byte-identical.
- Same three oracle assertions per row; `state_only` rows may stay state-only
  where no bytes exist.
- Every added grammar must first be **[N]** in this specification, otherwise
  the vector would freeze something v1 does not commit to.
