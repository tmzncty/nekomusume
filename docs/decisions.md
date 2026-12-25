# 猫娘 Design Decision Log

这个文件记录讨论中已经形成的设计方向，避免后续 Agent 把“曾经讨论过”误认为“已经定稿”，也避免真正做出的决定只存在于聊天记录里。

状态定义：

- **Accepted**：当前按此推进，除非新实验推翻。
- **Provisional**：暂时采用，仍需要实现/测试确认。
- **Research**：只进入研究列表，不承诺实现。
- **Superseded**：被后续决定替代，但保留历史。

---

## 2026-08-26 — D001：Rust 起手式

**Status: Accepted**

第一实现语言选择 Rust。

理由不是“Rust 一定最快”，而是本项目本身是传输栈研究：wire codec、状态机、buffer ownership、fuzz、边界安全、低层 socket 行为等都值得直接暴露出来研究。

当前没有要求本地 Windows 必须配置 Rust。主要开发/实验方向转为 Linux server；VPS 提供真实 WAN peer；QEMU 与 Linux 网络工具提供可控实验环境。

尚未决定：async runtime、TLS/Noise 库、buffer model、workspace crate 拆分。

---

## 2026-08-26 — D002：猫娘从 UDP protocol 改为 carrier-agnostic Session transport

**Status: Accepted**

早期基线把项目定义为“UDP + AEAD + 自定义可靠传输”。这个方向仍然是第一实现切片，但不再定义猫娘本身。

新的核心抽象：

```text
Application / Tunnel
        -> Nekomusume Session
        -> Carrier Manager
        -> UDP / TCP / experimental carriers
```

TCP、UDP 等是底层 Carrier。逻辑 Session 不绑定某个具体 transport connection。

`docs/design-handoff.md` 保留为历史交接基线；最新架构方向见 `docs/carrier-architecture.md`。

---

## 2026-08-26 — D003：核心问题选择“异构 Carrier 生存性”（B）

**Status: Accepted**

项目不是主要为了同时提供 reliable stream + unreliable datagram（问题 A）。

当前核心问题是：

> 当网络环境让 UDP、TCP 或其他通信原语中的一部分不可用/严重退化时，能否让同一个逻辑隧道在异构 Carrier 之间 failover / migrate（问题 B）？

这也是 TCP + UDP 共存的主要理由。

---

## 2026-08-26 — D004：第一阶段只做 failover，不做 TCP/UDP 同时条带化

**Status: Accepted**

早期目标：

```text
UDP = primary
TCP = fallback
```

先证明 Session 可以跨 Carrier 恢复，再研究 concurrent heterogeneous multipath。

禁止在早期简单按 packet 轮流分发到 TCP/UDP；不同排队、重传和有序语义可能制造跨协议 Head-of-Line blocking。

---

## 2026-08-26 — D005：Path feedback 与 Session delivery state 分层

**Status: Provisional**

UDP Carrier 可以拥有 packet-level ACK / RTT / loss / cwnd；TCP Carrier 使用 TCP 自身可靠性，不重复实现 TCP packet ACK。

但 Session 仍需维护跨 Carrier 的逻辑交付状态，例如 `stream_id + offset ranges`，用于 failover 后判断已确认/不确定数据并去重。

具体 ACK 编码尚未冻结，进入 M0 研究。

---

## 2026-08-26 — D006：实验性 Carrier 列表

**Status: Research**

当前候选：

- Tier 0：UDP、TCP（必须实现）
- Tier 1：ICMP Echo、Raw IP experimental protocol（必须做 reachability 实验，不承诺成为常用路径）
- Tier 2：SCTP、DCCP（重点研究/可能实验实现）
- Tier 3：UDP-Lite、GRE、IP-in-IP、ESP、HTTP/WebSocket/MASQUE 等（协议考古与对照）

Raw IP 实验号必须显式配置，默认不开启；不得把实验值当成互联网正式协议号。

---

## 2026-08-26 — D007：Reachability Matrix 作为正式实验产物

**Status: Accepted**

不凭经验猜测“公网一般会不会放行”。对 Linux server、VPS、QEMU/虚拟拓扑以及后续其他端点运行可重复 reachability probe，记录协议、IPv4/IPv6、端口、payload、RTT、loss、双向持续可用性、权限和网络环境元数据。

项目的人类可读探测结果固定为：

```text
如果通：喵~！
如果不通：喵呜呜呜呜…

（已落地形式：实际人类输出行带 `pass:`/`fail:` 前缀——`pass: 喵~！`/`fail: 喵呜呜呜呜…`——与 exit code 一致；裸猫叫是行内的人类可识别部分。决策语义不变，前缀仅为输出格式澄清。）
```

同时必须存在机器可读状态与正确 exit code。

---

## 2026-08-26 — D008：真实 WAN 与可控网络实验并行

**Status: Accepted**

- Linux server + VPS：真实互联网验证。
- QEMU / netns / veth / tc netem：可重复故障注入与网络模型。

真实 WAN 用来判断“现实是否买账”；可控环境用来解释“为什么”。二者不能互相替代。

---

## 2026-08-30 — D064：UDP-primary + warm TCP fallback Carrier Manager contract

**Status: Accepted design contract — implementation, WAN and release gates remain separate**

M3 采用 **single-active, multi-ready**：UDP 负责新 Session data；TCP 可并发建立、认证、独立验证、资源准入并保持 `warm`，但 warm/standby 仅承载 readiness/control/resume，不承载新的 application data。任一 Session active epoch 至多一个 active owner；per-packet striping、aggregation 与 heterogeneous multipath 仍由 M4 gate 禁止。路径 operational states 固定为 `standby -> warm -> active -> draining`，generation-scoped `failed` 为终态；迁移先 drain 旧 active，再提升新 active。

readiness 独立于 carrier packet feedback 与 Session delivery，须绑定 Session identity、PathGeneration、DeliveryEpoch 的 authenticated challenge/response；TCP connect/write 与 UDP packet ACK 不能证明 readiness 或 logical delivery。未验证路径严格遵守 `bytes_sent <= 3 * bytes_received`，且受 absolute bytes/payload/rate/in-flight probe caps。默认 `k_ready=3`。

恢复分为 warm/cold，分别报告 median/P95；记录 failure/new-active timestamps、class、reason、generations、active epoch、uncertain/replayed/duplicate/confirmed/lost bytes 与 success。reason codes 固定为 `udp_blackhole`、`udp_path_degraded`、`tcp_ready_preferred`、`address_change`、`operator_request`、`drain_deadline`、`resume_rejected`、`carrier_error`、`shutdown`。默认 probe 1s、`k_failure=3`、active dwell 5s、voluntary cooldown 10s、score margin 20%。

draining 不接新数据；无明确 logical Session delivery proof 的 assigned ranges 转为 `UNCERTAIN`，按稳定 Session/stream/offset（或后续批准的 DataId）有界保留、幂等去重、冲突 fail-closed；deadline 到期重放，不猜测已交付。完整 manager contract、方案比较及实现 gates 见 [`docs/adr/m3-concurrent-carrier-semantics.md`](adr/m3-concurrent-carrier-semantics.md)。

**2026-09-02 runtime deadline addendum.** The three authenticated readiness observations remain sequential with one outstanding request and unchanged tuple/generation/epoch/challenge, live resource-admission, fail-closed and single-active rules. Runtime uses `READINESS_PROBE_TIMEOUT = 1 s` for each read/write and `READINESS_SEQUENCE_TIMEOUT = k_ready * READINESS_PROBE_TIMEOUT = 3 s` for the complete proof. The sequence clock starts immediately before challenge 1, after negotiation, Noise authentication and resume validation; every operation is bounded by the minimum of the per-probe, remaining sequence and remaining experiment budgets. This replaces the falsified one-second whole-sequence interpretation without changing wire or Session semantics.

## 未决事项

- M0 crate/workspace 结构。
- v0 magic/version 与 canonical integer encoding。
- Session delivery ACK 具体格式。
- UDP Carrier 的第一拥塞控制基线。
- UDP/TCP migration handshake 与 anti-replay 细节。
- Carrier scoring 与 hysteresis。
- ICMP / Raw-IP probe 的 payload 与安全边界。
- 第一批真实测试节点和矩阵规模。

---

## 2026-08-26 — Research integration index

**Status: Accepted as documentation governance; implementation decisions remain gated**

The standards, security and transport research are indexed by [`docs/m0-spec-plan.md`](m0-spec-plan.md). The versioned document [`docs/specs/nekomusume-session-v0.md`](specs/nekomusume-session-v0.md) is the sole normative-source entry point; it remains provisional until its gates are reviewed. Research files are non-normative; this log records status and links rather than duplicating wire rules. `docs/design-handoff.md` is historical/non-normative.

## 2026-08-26 — D009：M0 先落地边界，不落地传输

**Status: Accepted — historical M0 scope; superseded for UDP by D012**

M0 established only the virtual Cargo workspace and the `neko-wire`, `neko-session`, `neko-carrier`, and `neko-cli` crate boundaries. Within the M0 slice, UDP/TCP, cryptography, wire codec, Session state machine, and failover were not implemented; those capabilities required their own specifications and safety gates. The later M1-S1 loopback UDP slice is documented by D012 and does not retroactively change the M0 scope recorded here.

## 2026-08-26 — D010：采用 MIT OR Apache-2.0

**Status: Accepted — administrator decision**

管理员裁决本项目采用双许可证表达式 `MIT OR Apache-2.0`，使用者可任选其一。根目录 `LICENSE-MIT` 与 `LICENSE-APACHE` 提供完整文本；workspace 与全部 crate manifest 统一声明该 SPDX 表达式。D010 仅决定项目许可证表达与 SPDX 标注，不是任何依赖的批准、选型或安全审查；依赖许可证与引入仍须独立门禁。cargo-deny 不在本次变更中启用，许可证策略另行处理。

## 2026-08-26 — D011：M1-S0 bounded MemoryPair candidate

**Status: Candidate — implementation slice only**

`neko-carrier` now exposes a synchronous, non-blocking opaque-byte `Carrier` contract and a bounded in-memory `MemoryPair`. It preserves message boundaries, uses independent FIFO queues, copies input on send, applies checked byte accounting, and defines idempotent close with queued-data drain and explicit closed/peer-closed errors.

This candidate opens no socket and has no runtime, routing, tunnel, firewall, service, UDP, or cryptographic behavior. It does not create `SessionDelivery` or `PathValidated` evidence and does not call `confirm_received`. M1, UDP, crypto, and production transport remain incomplete and unclaimed.
## 2026-08-26 — D012：M1-S1 loopback UDP carrier

**Status: Accepted — minimal safety slice**

M1-S1 adds `neko-carrier::UdpLoopbackPair` and `UdpLoopbackEndpoint` using only `std::net::UdpSocket`. Construction binds both endpoints to `127.0.0.1:0`, connects the two ephemeral sockets to each other, and sets them nonblocking. The implementation keeps UDP errors in an independent `UdpError` type rather than migrating the existing `CarrierError`; this preserves the M1-S0 API and avoids cross-layer semantic promotion.

Acceptance scope is limited to bidirectional opaque datagrams, preserved message boundaries, empty datagrams, oversize rejection without enqueue, nonblocking `WouldBlock`, OS errors, local idempotent close, and socket resource release by normal ownership. No worker, runtime dependency, fixed port, non-loopback bind, routing, tunnel, firewall, service, netns, WireGuard, TUN, OSPF, or policy-route operation is introduced. The slice makes no claim of `PeerClosed`, `SessionDelivery`, `PathValidated`, ACK, failover, reliability, or production reachability.

The M1-S1 gate passed formatting, workspace check/test/clippy, script checks, and `git diff --check`; the environment snapshot observed no network mutation. Existing fuzz-smoke evidence is inherited from the reviewed baseline. It was intentionally not rerun during documentation closure because the script creates untracked `fuzz/corpus/decode/*` artifacts; those artifacts were removed after the prior run and the repository was returned clean.

## 2026-08-26 — D013：M1-S2 bounded candidate record framing seam

**Status: Candidate gate — implementation/test slice only; not a frozen specification**

M1-S2 connects the existing `neko-wire` candidate `encode`/`decode` to `MemoryPair` messages and `UdpLoopbackPair` datagrams in integration tests. Each carrier unit contains exactly one complete record; boundaries and FIFO order are preserved. Empty payloads, the `MAX_PAYLOAD_LEN` boundary, oversized records, nonblocking `WouldBlock`, and malformed magic/version/type/flags/length, truncation, and trailing bytes are covered.

Malformed decoding remains local to the framing seam: tests keep rejection before any evidence-producing API and confirm the carrier remains independently usable. No production session code, crypto/auth/key material, ACK machinery, retransmission, congestion control, network configuration, or new runtime/network dependency is introduced. This candidate gate does not freeze the provisional wire format.

## 2026-08-26 — D014：M1-S3a Crypto/Handshake security gate stage 1

**Status: Candidate security gate — documentation and synthetic contract only**

M1-S3a adopts the Noise Framework as the direction for a future authenticated handshake, but does not select a concrete pattern or library/version, nor approve license compatibility for any future cryptographic dependency; those choices require later G0/G2 approval. The accepted project license decision in D010, `MIT OR Apache-2.0`, remains unchanged. Stage 1 is dependency-free and changes no Cargo manifest, production `src/` code, wire/carrier/session/CLI code, runtime, or network service.

The stage establishes reviewable future invariants for identity/authorization, transcript and AAD binding, independent direction/epoch/key-phase state, nonce uniqueness and checked overflow refusal, replay/duplicate/old-epoch rejection, disabled 0-RTT, bounded pre-auth resources and anti-amplification, and secret-safe logging/error boundaries. The synthetic contract tests only state and rejection semantics: authentication failure, tampering, wrong direction/epoch/key phase, AAD mismatch, truncation, duplicate, oversize, and nonce-counter overflow. It must never fabricate authentication or encryption success and must produce no `SessionDelivery`, `PathValidated`, or `ACK` evidence.

This is a candidate gate, not a security audit or protocol freeze. Real Noise/TLS/AEAD/KDF, key/nonce generation, handshake, identity loading, replay window, path authentication, UDP encryption, and runtime/network implementation remain prohibited until the later approved gates.

## 2026-08-26 — D015：Noise IK 25519/ChaChaPoly/SHA256 G0 candidate contract

**Status: Candidate only — not frozen; not implementation approval**

`Noise_IK_25519_ChaChaPoly_SHA256` is recorded as a G0 candidate only. This
entry authorizes no Cargo, `src/`, dependency, test, runtime, or network change.
The complete candidate contract and its unresolved blockers are in
[`docs/adr/m1-g0-noise-ik-candidate.md`](adr/m1-g0-noise-ik-candidate.md).

The blockers explicitly include trust-store versioning, signatures, rotation,
revocation and rollback; authentication not being authorization; identity
leakage and uniform failure behavior; strict prologue/AAD domain separation;
complete header/wire mapping; nonce uniqueness across restart, concurrency and
rollback; replay-window capacity/TTL/eviction; key phase and old-epoch rules;
absolute CPU/memory/concurrency/resource and anti-amplification budgets; disabled
0-RTT; and isolation of ACK/path/session evidence.

D012 `Accepted` remains limited to the M1-S1 loopback UDP slice acceptance; it
does not accept Noise or production security. The v0 normative-source title is
provisional and does not freeze the protocol. G0 PASS and STOP conditions are
normative review gates in the ADR; until PASS, implementation and security
claims must stop.

## 2026-08-26 — G0 non-escalation clarification

The status labels in this log are scoped to the exact decision text and its
stated slice. `Accepted` never implicitly selects, freezes, approves, or
promotes a `Candidate`, `Research`, or synthetic-contract result. In
particular:

- **D010** is only the project license and SPDX-expression decision
  (`MIT OR Apache-2.0`); it is not approval of any dependency, library, version,
  cryptographic primitive, or dependency license review.
- **D012 Accepted** is only the `127.0.0.1` loopback UDP slice acceptance. It
  does not accept Noise, authentication, authorization, production transport,
  or non-loopback networking.
- **D014** is only the Noise direction and a dependency-free synthetic
  contract. It does not select a Noise pattern/library, create cryptographic
  evidence, or approve implementation.
- **D015** is only a Noise IK candidate review target. It is not selected,
  frozen, implemented, or **PASS**; it does not choose IK, a library, or keys.

`docs/specs/nekomusume-session-v0.md` is a provisional normative entry point,
not a frozen specification. `docs/research/security-threat-model.md` is
research input only: non-normative, not an audit, and not an approval. If any
of these documents conflict, G0 is **STOP**. No implementation, merge, or
security claim may proceed until an explicit new ADR (or explicit reviewed
amendment) resolves the conflict and states the new scope.

## 2026-08-26 — D016：Trust/authz candidate boundary for M1-G0

**Status: Candidate only — non-frozen; real implementation and dual review required**

This documentation-only slice records a candidate trust/authz boundary for the
future M1 handshake. A future trust record may carry explicit schema/version,
identity, source/provenance, status, rotation, revocation, and rollback
metadata. Field names, encoding, proof, source validation, freshness,
rotation/revocation procedure, and rollback semantics remain **to be frozen**;
presence or parseability is not trust.

Authentication does not equal authorization. Authentication may establish only a
candidate identity. Authorization is an independent policy decision that must
bind the applicable trust record to the session and carrier context, including
transcript, carrier role/instance, direction, epoch/key phase, and relevant
path/context. mDNS, IP, and peerId are never authorization inputs or trust roots.

Unknown, revoked, expired, invalid, corrupt, unsupported, downgraded, or
indeterminate trust state fails closed. Authentication must complete before any
`Delivery`, `PathValidated`, or `ACK` evidence can be produced; independent
authorization must also succeed before delivery or path/ACK evidence is
promoted. No cache, rollback, rotation ambiguity, or partial handshake may
weaken this boundary.

D016 is candidate/non-frozen documentation only. It authorizes no Cargo,
`src/`, dependency, test, runtime, or network change and is neither a security
approval nor a G0 PASS. The contract requires later real implementation,
reproducible negative tests, and independent two-person review.

## 2026-08-27 — D017：Wire canonical field-map candidate boundary

**Status: Candidate only — non-frozen; G0/G2, vectors, and implementation review required**

The current visible framing seam is recorded only as a candidate map:
`NK/version/type/flags/length/payload`, with `length` selecting the payload
boundary. This entry does not freeze a wire format or authorize codec, Cargo,
`src/`, dependency, test, network, or runtime changes. The complete candidate
map, malformed-input boundary, and review gates are in
[`docs/adr/m1-g0-noise-ik-candidate.md`](adr/m1-g0-noise-ik-candidate.md).

Canonical encoding remains unresolved: field widths, integer encoding and
endianness, length unit/maximum, padding, exact record consumption, tag
placement/counting, and allocation-before-validation rules require explicit
vectors. Unknown version/type and reserved flags behavior is unresolved and
must not silently weaken security. Malformed, non-canonical, truncated,
overlong, overflowed, unsupported, or ambiguous input must fail closed without
creating delivery, ACK, path, session, or authorization evidence; these are
candidate requirements, not implementation claims.

`session_id`, `carrier_id`, `path_id`, `data_id`, `stream`, `offset`,
`delivery_epoch`, `key_phase`, `packet_sequence`, ACK, and path challenge are
explicitly not frozen. Their presence, encoding, scope, lifecycle, replay and
cross-carrier semantics require separate design. No parseable value is evidence
of delivery, path validation, or authorization.

The exact authenticated field subset, ordering, and byte-level coverage remain
open. Noise prologue and per-record AAD are domain-separated and must not be
conflated; this documentation is not a real AEAD proof or interoperability
vector. D017 is candidate/non-frozen only and cannot become implementation or
security approval without G0/G2 review, canonical vectors, and implementation
review.

## 2026-08-27 — D018：Privacy-preserving uniform failure candidate boundary

**Status: Candidate only — non-frozen; real implementation and dual review required**

This documentation-only slice records a candidate privacy boundary for future
M1-G0 handshake and authorization failures. External failures must use a
reviewed uniform outcome that does not disclose identity, trust-store,
authorization, key/epoch, replay, path/carrier/session, parse, or cryptographic
state. Internal diagnostics remain bounded, access-controlled, and redacted;
they must never cross the external boundary or promote failed state into
`Delivery`, `PathValidated`, `ACK`, or equivalent evidence.

The complete candidate contract, cleanup ordering, redaction requirements, and
open review questions are in
[`docs/adr/m1-g0-privacy-uniform-failure.md`](adr/m1-g0-privacy-uniform-failure.md).
D018 does not claim constant-time behavior, side-channel elimination, a real
implementation, a security approval, or G0/G2 PASS. It authorizes no Cargo,
`src/`, dependency, test, runtime, network, carrier, wire, cryptographic,
implementation, or merge change. Any conflict with D014–D017 or D019 is G0
**STOP** until an explicit reviewed amendment or superseding ADR resolves it.

## 2026-08-27 — D019：Pre-auth resource budget / anti-amplification candidate boundary

**Status: Candidate only — non-frozen; instrumented implementation, tests, and independent review required**

This documentation-only slice records auditable candidate absolute limits and
counting domains for pre-auth concurrency, input/work, memory, queues,
responses, timeouts, and lifecycle, plus a send-before-validation
anti-amplification rule. The complete contract and candidate values are in
[`docs/adr/m1-g0-preauth-resource-budget.md`](adr/m1-g0-preauth-resource-budget.md).

The contract defaults 0-RTT and unauthenticated early data to disabled. Budget
exhaustion is fail-closed and cannot create `Delivery`, `PathValidated`, `ACK`,
or equivalent authorization/session/path evidence. Values are candidate only;
G0 cannot change them without instrumented, reproducible tests and independent
review. D019 authorizes no Cargo, `src/`, test, runtime, network, carrier,
cryptographic, dependency, implementation, merge, or security approval.

## 2026-08-29 — D020：管理员授权有界研究实现

**Status: Accepted — administrator authorization; not a security audit or protocol freeze**

管理员明确授权继续推进 G0 之后的密码学、Session 和 loopback UDP 研究实现，
并授权 agent 自主拆分和执行 task。该授权只覆盖本地、loopback、内存、单元/集成
测试、fuzz 和隔离实验；不等同于外部安全审计、生产批准、协议冻结、互操作批准或
公网暴露批准。

允许实现并审查维护中的密码库、候选 trust/authentication/authorization、
transcript/AAD、directional nonce、replay、epoch/key-phase、pre-auth budget、
加密 record 和 loopback encrypted echo。原有 G0 每项通过标准仍是实现门禁，管理员
授权不豁免测试、依赖许可证/维护审查或 fail-closed 约束。

公网/非 loopback listener、生产 tunnel/proxy、第三方探测、真实生产秘密、0-RTT
和安全审计/生产就绪/协议冻结声明继续禁止。G0 状态改为“research-authorized /
not security-approved”，而不是 PASS；详细边界见
[`docs/adr/m1-g0-research-authorization.md`](adr/m1-g0-research-authorization.md)。


## 2026-08-29 — D021：Noise IK bounded secure-session research slice

**Status: Candidate implementation — local/loopback research only**

The reviewed `snow` 0.10.0 dependency implements the exact
`Noise_IK_25519_ChaChaPoly_SHA256` research pattern in `neko-crypto`. The slice
separates trust authentication from scope authorization, binds a domain-specific
prologue, authenticates canonical delivery epoch/key phase/path/stream/direction
context inside each record, uses direction-local fail-closed sequence counters,
and advances a bounded replay window only after successful AEAD authentication
and context validation. External failures collapse to `SessionRejected`; private
identity material has no `Debug` representation. Tests cover IK both directions,
tamper, replay, context/prologue mismatch, wrong scope and bounds.

This is not a security audit or protocol freeze. Key persistence/rotation and
restart rollback policy are not implemented; generated identities are test/local
process material. No listener, production configuration, public network behavior,
0-RTT, delivery evidence, path validation or authorization side effect is added.


## 2026-08-29 — D022：Bounded encrypted UDP loopback echo

**Status: Accepted research slice — loopback-only**

The M1 loopback seam now composes connected ephemeral `127.0.0.1` UDP endpoints
with the D021 Noise IK secure session. Integration tests perform authenticated
handshake, independent scope authorization, bidirectional encrypted echo, local
idempotent close, ciphertext plaintext-absence check, corruption rejection and
no-response-on-authentication-failure. Pre-auth input is charged before parse and
the response is charged against both packet and 3x byte anti-amplification limits.

This is not a daemon or public listener. It adds no fixed port, bind-all address,
CLI server behavior, QEMU/LAN/WAN claim, reliability, retransmission, congestion
control, proxy, TUN or production deployment.


## 2026-08-29 — D023：Bounded deterministic UDP recovery core

**Status: Candidate implementation — Carrier-local state only**

`neko-reliable` implements full-width fail-closed packet numbers, bounded
canonical ACK ranges, RFC 9002-inspired RTT/PTO and packet/time-threshold loss
state, frame-level retransmission selection, a Reno baseline, and pacing
intervals. PTO probes do not declare loss; lost packet images are not resent;
only outstanding frame identities become eligible. Sent state and frame lists
are bounded. Deterministic simulations cover reversal and 0/1/5/10% first-send
loss with complete final delivery.

Packet ACK remains UDP Carrier evidence and cannot confirm Session delivery or
validate a path. This slice adds no public listener, daemon, production service,
wire ACK parser, benchmark result, or performance superiority claim.


## 2026-08-29 — D024：Bounded UDP-to-TCP heterogeneous failover

**Status: Candidate implementation — loopback research only**

The carrier layer now provides bounded four-byte-length TCP framing on ephemeral
`127.0.0.1`, explicit UDP/TCP capabilities, and a bounded failover controller.
Consecutive UDP PTO observations form the hard-failure gate; uncertain DataIds
are resent over TCP with fresh authenticated Noise records and deduplicated at
the receiver. Conflicting DataId reuse fails closed. Metrics expose switch and
recovery counts, monotonic recovery latency, unique delivery bytes and duplicate
bytes. The integration test models an actual UDP blackhole and proves complete
encrypted recovery over TCP.

TCP uses its native reliability and has no packet ACK layer. Packet/path/Session
evidence remain separate. Migration back requires a newly validated UDP path
generation and Carrier Manager hysteresis; it is intentionally not automatic
here. No public bind, proxy, production listener, concurrent striping or WAN
claim is introduced.


## 2026-08-29 — D025：Bounded multi-stream fairness and Carrier Manager

**Status: Candidate implementation — deterministic local state only**

The carrier layer now includes bounded stream/session queues with explicit stream
IDs, priorities, per-stream and session byte ceilings, and round-robin scheduling
so a bulk stream cannot monopolize the queue ahead of an interactive stream. A
Carrier Manager records bounded RTT/loss/PTO health samples, computes a simple
health score, and requires a minimum hold plus score margin before switching.
Deterministic tests prove atomic flow-limit rejection and bounded path oscillation.

This slice does not expose a service or perform network probing. Automatic UDP
migration-back remains gated on a newly validated path generation and is not
implemented here.


## 2026-08-29 — D026：Isolated deterministic benchmark fixture

**Status: Candidate benchmark fixture — not network performance evidence**

The repository now ships `scripts/bench/run-isolated.sh`, which emits a stable
JSON schema covering baseline, modeled RTT, deterministic 1/5/10% first-send
loss, reversal/reorder, modeled bandwidth and blackhole scenarios. It reports
frames, delivered frames, retransmission count, rounds, failures, median and P95
local harness timing. The fixture makes no socket, route, firewall, netns, veth,
WAN or third-party change. Timing is harness execution time, not RTT, throughput
or WAN performance.


## 2026-08-29 — D027：Cleanup-safe netns/netem experiment matrix

**Status: Accepted isolated experiment evidence — not comparative performance**

A privileged lab run created only two unique temporary namespaces and one veth
pair, applied baseline, delay, random/burst loss, reorder, rate and blackhole
netem conditions, wrote machine-readable samples, then removed all resources by
trap. Nine scenarios completed with zero harness failures; measured ICMP median
RTT was 0.050 ms and P95 was 10.054 ms. These figures validate the experiment
harness and qdiscs, not Nekomusume throughput.

The HY2 comparison script remains fail-closed and unexecuted because no exact
controlled HY2/Nekomusume commands, endpoint and equal-condition metadata exist.
No superiority or WAN claim is made.


## 2026-08-29 — D028：Validated UDP migration-back gate

**Status: Candidate implementation — Carrier Manager local state only**

Migration-back from active TCP to UDP now requires, atomically and in order, a
matching path generation, explicit path validation, healthy candidate sample,
score margin over the active TCP path, and minimum hold hysteresis. Rejected
old/mismatched, unvalidated, unhealthy, low-margin, or premature candidates do
not mutate active path, hold metrics beyond the bounded hold observation, switch
count, or Session evidence. Successful commit increments the bounded switch
metric once. No public listener, WAN probe, production service, or automatic
application-level migration claim is introduced.


## 2026-08-29 — D029：Bounded synchronized key-phase update

**Status: Candidate implementation — local research only**

`SecureSession::update_key_phase` performs a bounded Noise rekey on both
directions, increments the authenticated `RecordContext.key_phase`, resets the
directional nonce only after rekey, and clears the replay window. Phase overflow
is rejected. Both peers must invoke the transition in synchronized order; an
unsynchronized peer fails closed and old-phase ciphertext cannot be accepted
under the new context/key. Tests prove nonce reset to zero is unique under the
new key, bidirectional post-update records, old-phase rejection and overflow.

This remains a candidate research behavior, not a protocol freeze or security
approval. 0-RTT, listeners and production deployment remain disabled.


## 2026-08-29 — D030：Bounded authenticated PLPMTUD state

**Status: Candidate deterministic implementation — no live probing**

The UDP recovery layer now models packetization-layer PMTU discovery using a
configured safe base, explicit upper bound, bounded binary search, one
outstanding probe, bounded retries/probe count, and acknowledgements bound to
probe ID, exact size and path generation. Only authenticated explicit probe ACKs
raise the confirmed MTU; unauthenticated ICMP is not a trust input. Timeout lowers
the candidate upper bound but is not path-failure evidence. Repeated confirmed-
size loss may conservatively return to base after a threshold, without claiming
causality. New generations discard old probe evidence.

This adds no socket, listener, route change, ICMP parser, public probe, production
behavior or performance claim. Live integration requires authenticated carrier
probe records and a separate reviewed gate.


## D031 — Bounded authenticated unreliable datagram

Candidate local implementation: 1200-byte cap, authenticated context/nonce/replay, uniform rejection, no retransmission or delivery evidence; 0-RTT and public/WAN use remain disabled.

> **Cross-reference — D067 opt-in exception.** Under the explicit PLPMTUD flag only, a PMTU probe (process kind 6, zero padding) may be sealed/opened with a larger, `max_mtu`-derived bound (`seal_probe` / `open_probe`). The 1200-byte cap above is unchanged for every other record and for all default traffic. See D067 for the values.


## 2026-08-29 — D032：Bounded XOR FEC candidate, not enabled

**Status: Candidate implementation — no default activation**

Existing isolated evidence demonstrates recovery behavior under deterministic
loss, but no workload or network result shows FEC improves goodput, latency,
recovery time or resource use. We therefore add only a bounded systematic XOR
block candidate for controlled experiments: 2–32 equal-size data symbols plus
one parity symbol, single-loss recovery, explicit multi-loss failure, duplicate
and bounds errors. It remains separate from packet ACK, Session delivery,
retransmission and congestion control and is not enabled by any carrier.

No wire negotiation, public service, WAN experiment, production behavior or
performance claim is introduced.


## 2026-08-29 — D033：0-RTT gate remains explicitly disabled

**Status: Governance closure — no early-data implementation**

Current evidence covers established-session authentication, bounded replay, key
phase changes, trust/scope authorization and pre-auth budgets, but not replay-safe
resumption across restart/rollback, ticket freshness, persistent anti-replay
state, or authorization-before-side-effect vectors. 0-RTT therefore remains
rejected. Failed or early data cannot produce delivery, path, ACK, authorization
or mutating control evidence.

This decision neither claims 0-RTT impossible nor authorizes future tickets,
resumption keys, wire changes, listeners or production behavior. A future gate
requires a concrete design, canonical vectors, persistence/rollback tests and
independent review.


## 2026-08-29 — D034：Concurrent-carrier and multipath aggregation remain disabled

**Status: Governance closure — no striping implementation**

Sequential UDP/TCP failover, validated migration and health scoring are proven
in bounded local slices, but no controlled application A/B result demonstrates
a benefit from simultaneous UDP+TCP. A complete connection-level data sequence,
bounded cross-path reorder/gap state, retransmission ownership, ACK attribution,
TCP-HOL policy and coupled congestion-control design is also absent. Implementing
round-robin striping now would risk unbounded queues, duplicate transmission,
carrier-feedback confusion and unfair bottleneck competition.

Concurrent UDP+TCP and heterogeneous aggregation therefore remain explicitly
disabled. A future gate requires a deterministic DSN/reordering/congestion model
and isolated asymmetric-path/blackhole A/B evidence before any live scheduler.
No wire field, listener, WAN experiment, production setting or superiority claim
is introduced.


## 2026-08-29 — D035：Wire decoder boundary and panic-free fuzz evidence

**Status: Candidate test hardening — no wire freeze**

The wire suite now checks all byte lengths 0–7 and representative overflowing
and non-canonical varints. The fuzz target wraps decoding in a panic assertion,
while preserving malformed-input rejection and zero evidence promotion. Fuzz
corpus discoveries remain disposable artifacts and are removed after smoke runs.
No field map, interoperability contract, listener or production behavior is
changed.


## 2026-08-29 — D036：Fuzz smoke artifacts are worktree-isolated

**Status: Accepted test-harness hardening — no protocol change**

Fuzz smoke now copies tracked decoder seeds into a unique temporary corpus and
routes libFuzzer discoveries/crash artifacts to a temporary artifact directory.
Signal/normal-exit cleanup removes both. A regression smoke asserts identical
full porcelain status before and after execution. This prevents recurring CI or
cron verification from dirtying or deleting audited seed vectors. Decoder and
wire semantics are unchanged.


## 2026-08-29 — D037：Status evidence mutation regression is part of the full checker

**Status: Accepted governance-harness hardening — no protocol change**

The repository checker now runs both status evidence validation and its isolated
mutation regression. The regression proves that missing, absolute, directory,
and invalid-status mutations fail closed while a valid copied table passes. It
uses a temporary directory and does not alter the audited status file or any
protocol artifact.


## 2026-08-29 — D038：Maintained shell scripts require syntax validation

**Status: Accepted repository-harness hardening — no protocol change**

`check-shell-syntax.sh` runs `bash -n` over every maintained `scripts/**/*.sh`
file. Its isolated regression copies the script set to a temporary directory,
adds malformed shell, verifies rejection, and asserts the repository porcelain
status is unchanged. This catches accidental cron/check harness syntax drift
without modifying network, protocol, fuzz corpus, or production state.


## 2026-08-29 — D039：Release-readiness and real-WAN gate remains blocked

**Status: Governance boundary — no public or production activity**

Local/loopback candidate slices and isolated netem evidence do not establish
public reachability, sustained WAN behavior, NAT/endpoint-change safety,
interoperability, production resource safety, independent security review or
HY2 superiority. Public listeners, VPS/WAN probes, production deployment and
comparative claims remain blocked. A future release requires explicit scope,
controlled endpoints, rollback, reproducible metadata, independent review,
canonical vectors, repeated WAN evidence and abuse/resource limits.


## 2026-08-29 — D040：Governance-facing Markdown links are checked

**Status: Accepted repository-harness hardening — no protocol change**

The full checker validates local Markdown links in key user/governance documents.
Repository-relative targets must exist and may not be absolute, traverse outside
the repository, contain backslashes, or include malformed backticks. An isolated
mutation regression proves fail-closed behavior. External URLs are intentionally
left to separate availability checks.


## 2026-08-29 — D041：Release boundary invariants are checked automatically

**Status: Accepted governance-harness hardening — no protocol change**

The full checker now asserts that `reachability` and `production` status rows
exist, remain `blocked`, and retain explicit prohibitions. An isolated mutation
regression proves accidental unblocking and unsafe release wording fail closed.
This guards the research-only boundary without probing networks or changing any
protocol behavior.


## 2026-08-29 — D042：Roadmap and executable plan markers are synchronized

**Status: Accepted repository-harness hardening — no protocol change**

The full checker now compares the completion markers for shared experimental
gates in `ROADMAP.md` and `IMPLEMENTATION_PLAN.md`: PLPMTUD, FEC, unreliable
datagrams, key update, 0-RTT, concurrent UDP/TCP and heterogeneous aggregation.
An isolated mutation regression proves marker drift fails closed. This prevents
planning documents from silently overstating or understating the same candidate
without enabling any blocked feature.


## 2026-08-29 — D043：Status evidence must be Git-tracked

**Status: Accepted governance-harness hardening — no protocol change**

Status evidence validation now requires each evidence target to be an existing
repository-relative regular file and a Git-tracked path. An isolated regression
constructs an otherwise valid temporary evidence file and proves it cannot
satisfy the status table. This prevents generated or unreviewed artifacts from
being used as governance evidence.


## 2026-08-29 — D044：Scoped status evidence coverage

**Status: Accepted governance-harness hardening — no protocol change**

The checker now requires each status-referenced `docs/spec/` or `docs/adr/`
evidence path to be a unique, Git-tracked regular file. It deliberately does
not require every planning or ADR document to appear in the status table: unused
research/planning documents remain valid. Isolated mutations cover missing and
duplicate scoped evidence.


## 2026-08-29 — D045：Decision ledger headings are unique

**Status: Accepted repository-harness hardening — no protocol change**

The full checker validates numbered `D###` decision headings in this ledger and
rejects duplicate IDs. The isolated regression duplicates a real decision heading
and proves fail-closed behavior. Unnumbered historical notes remain outside the
ledger index; no protocol, network or release boundary changes.


## 2026-08-29 — D046：FEC block identity is bounded

**Status: Candidate test hardening — no FEC enablement**

The bounded XOR candidate now enforces `block_id <= max_blocks` before cloning
symbols or allocating parity. Zero and the configured maximum ID are accepted; the
next ID and `u64::MAX` fail as `TooManyBlocks` with no block state. This
keeps resource limits tied to identity as well as payload size without changing
wire, Session, retransmission or carrier behavior.


## 2026-08-29 — D047：PLPMTUD edge arithmetic remains bounded

**Status: Candidate test hardening — no live probing**

Near-maximum `u16` MTU arithmetic, `u64::MAX` path generation, stale ACKs and
wrong-size ACKs are now deterministic regression cases. Rejected ACKs preserve
the outstanding probe; checked probe-ID increment and max-probe admission remain
fail-closed. No network behavior or ICMP trust is introduced.


## 2026-08-29 — D048：Unreliable datagram oversize rejection is replay-atomic

**Status: Candidate test hardening — no datagram API enablement**

The unreliable open path now rejects oversized record envelopes before generic
AEAD open and replay-window mutation. A regression proves a 1201-byte payload
record is rejected by the unreliable policy without consuming its sequence; the
generic bounded record path remains independently testable. Context binding and
replay semantics are unchanged for accepted datagrams.


## 2026-08-29 — D049：Failover uncertain state remains bounded at edges

**Status: Candidate test hardening — loopback only**

Failover regression now covers `DataId(u64::MAX)`, exact duplicate/conflict
behavior, missing confirmation, wrong-carrier resend, saturated PTO counters,
and recovery timestamps near `u64::MAX`. Rejections remain atomic. No public
listener, production failover or Session-delivery claim is introduced.


## 2026-08-29 — D050：Bounded-local candidate work is closed out

**Status: Research closeout — blocked gates unchanged**

All currently executable DATA5/local-loopback candidate audits have completed.
The durable capability and blocker ledger is
[`docs/bounded-local-closeout-2026-08-29.md`](bounded-local-closeout-2026-08-29.md).
This closeout does not authorize WAN/public listeners, production deployment,
security approval, protocol freeze, 0-RTT, FEC activation or multipath.


## 2026-08-29 — D051：Bounded authenticated VPS probe runtime

**Status: Candidate implementation — explicit test runtime only**

The CLI now provides bounded `server`, `client`/`probe`, and `keygen` commands
for one authenticated encrypted echo over TCP or UDP. Ports are restricted to
40080–40100, payloads to 1–1200 bytes, duration to 1–30 seconds, and the server
handles one exchange before exiting. It has no proxy/tunnel behavior, no routing
changes, no system service and no production claim. Public validation remains
experimental and must use the isolated `neko-test` VPS only.


## 2026-08-29 — D052：Dedicated VPS single-exchange probe evidence

**Status: Candidate WAN observation — not release evidence**

On the isolated `neko-test` VPS, the bounded candidate binary completed one
authenticated encrypted IPv4 TCP echo on port 40080 and one IPv4 UDP echo on
port 40081 from the controlled client. The server was stopped and cleaned after
each exchange. No global IPv6 endpoint was present, and no IPv6 positive claim
was made. Results and limits are recorded in
[`docs/vps-experiment-2026-08-29.md`](vps-experiment-2026-08-29.md).


## 2026-08-29 — D054：Carrier API is transport-neutral

**Status: Candidate architecture hardening — no wire change**

The generic `Carrier` contract now exposes only `CarrierLimits`, `CarrierError`,
and opaque `IoObservation` vocabulary. Memory, UDP and TCP retain native
adapter APIs and map their errors/limits at the generic boundary; no
`MemoryLimits` or `MemoryPairError` appears in the trait.


## 2026-08-29 — D055：Session context migration is monotonic

**Status: Candidate architecture hardening — no wire change**

DeliveryLedger now accepts component-wise non-regressing key-phase and path
generation changes. Delivery epoch advancement is a separate migration boundary
and cannot be combined with a crypto/path regression; old values fail closed.
Overlapping segments with mixed delivery states are not collapsed into a
misleading single state. Delivery watermark and evidence separation remain
monotonic.


## 2026-08-29 — D056：Authenticated SessionRecord has an explicit Frame list

**Status: Candidate wire architecture — non-frozen**

The NK outer header is retained while its authenticated payload gains a bounded
frame grammar. DATA, DELIVERY_ACK, CLOSE, PATH_CHALLENGE and PATH_RESPONSE are
known candidates; low-bit ignorable semantics, reserved types, 1024-byte frame
limits, 4096-byte record limits and 64-frame limits are tested. Unknown
critical/reserved types fail closed while unknown ignorable types remain
extensible. This does not select cryptographic AAD fields or freeze v0.


## 2026-08-29 — D057：Bounded CLI lab/timeline output

**Status: Candidate research tooling**

`neko lab --json` now emits a stable bounded failover timeline fixture covering
UDP active/PTO/uncertain, TCP validation/migration, duplicate de-duplication and
recovery. Probe JSON output is also stable and retains fixed transport, port,
byte and duration limits. These outputs describe candidate simulations and do
not claim a production runtime or performance result.


## 2026-08-29 — D058：Bounded deterministic fault sequence generation

**Status: Candidate state-machine tooling**

The carrier crate exposes a bounded seeded event generator for insert/send/loss,
uncertain, generation change, duplicate, old/new ACK, drain, fail and activate
scenarios. It is a deterministic test input source capped at 4096 events; it
does not itself promote packet evidence to delivery or enable live fault injection.


## 2026-08-29 — D059：Failover vertical timeline evidence

**Status: Candidate loopback implementation**

The bounded TCP failover integration now records an explicit state sequence:
UDP active → UDP uncertain → PTO → TCP active → TCP resend → delivery ACK.
Encrypted payload recovery remains DataId-deduplicated and byte-preserving. The
sequence is bounded and local/loopback only; no WAN, performance or production
claim is added.

## 2026-08-29 — D060：Experimental Wireshark candidate dissector

**Status: Non-authoritative research tool — non-frozen**

`tools/wireshark/nekomusume_candidate.lua` can label the documented candidate
NK outer header and bounded SessionRecord frames on TCP/UDP port 40080. It is
not an interoperability implementation, does not validate cryptographic
integrity, and carries no security or production claim.


## 2026-08-29 — D061：M3-alpha First Surviving Session contract

**Status: Accepted design contract — implementation and WAN gates remain separate**

M3-alpha is defined as a Session-owned bounded multi-exchange runtime over
carrier-neutral interfaces. Its acceptance requires stable Session/stream
lifecycle, atomic resource limits, virtual-clock deadlines/cancellation/idle and
close behavior, exactly-once ordered application delivery, shared observable
events, deterministic FaultInjectCarrier simulation, and only then an isolated
authenticated UDP-primary/TCP-standby WAN experiment. The detailed seam audit and
acceptance tests are recorded in
[`docs/m3-runtime-contract-2026-08-29.md`](m3-runtime-contract-2026-08-29.md).
0-RTT, multipath, FEC enablement, proxy/tunnel behavior and production/security
claims remain excluded.


## 2026-08-30 — D062：迁回 UDP 使用显式有界状态机

**Status: Candidate design — local/loopback implementation gate only**

现有 `CarrierManager::migrate_back_to_udp` 已实现 generation、独立 validation、
health、score margin 和 hold gates，但此前没有单独记录拒绝原子性、hold 递进与
激活边界的状态机契约。新增
[`docs/adr/m4-migration-back-state-machine.md`](adr/m4-migration-back-state-machine.md)
固定候选设计：TCP_ACTIVE → TCP_HOLD → UDP_ACTIVE；只有 eligible proposal 才能
递进，拒绝不得改变 active/generation/switches，hold rejection 仅允许递增有界
hold counter。该文档不新增代码、wire、socket、WAN 或生产/安全批准；loopback
实现和 process-level gate 仍需单独验证。


## 2026-08-30 — D063：Previous/current 与 soak 任务边界

**Status: Accepted planning boundary — execution remains gated**

Previous/current interoperability is `unavailable/not-applicable` until a
formal previous protocol release and frozen compatibility contract exist. The
standing research authorization ends at 10 minutes; medium/long soaks require
fresh explicit authorization. `docs/vps-soak-plan-2026-08-30.md` defines a
non-executable 5/10-minute plan, 1-second resource sampling, abort guards,
redacted retention and cleanup verification. This decision does not authorize
WAN/VPS execution or production exposure.


## 2026-08-30 — D065：Unreliable Session datagram semantic contract

**Status: Candidate/provisional — no wire/API/code/runtime/WAN change**

确认本决策的 parent 尾号为 D063。现有 `seal_unreliable`/`open_unreliable`
仅是 authenticated record API；它们不能把内层可靠的
`ProcessMessage::Data` 降级为 unreliable Session message。1200 是 payload
cap，必须与 authenticated envelope 和 carrier/path packetization limit
区分。该候选语义明确 drop/admission、无 retransmission/ACK、无 ordering，且
不自行提供 flow/congestion control；mixed reliable/unreliable traffic 必须
分别记录结果并避免 unreliable traffic 造成 reliable delivery starvation。

`offered`、`admitted`、`opened`、`dropped`、各类 rejection、carrier
unadmitted 和 queue dropped 等仅可作为候选诊断 counters，不构成 receipt、
ordering、fairness、throughput、congestion 或 application-effect 证据。CLI
决定为保留现有 bounded probe，暂不新增用户级 datagram CLI。本文档、
`docs/spec/m2-unreliable-datagram.md` 和
`docs/specs/nekomusume-session-v0.md` 只记录语义边界，不授权 wire/API/code/
runtime/WAN 变更或生产暴露。


## 2026-08-30 — D066：Era-4 L protocol release/versioning candidate boundary

**Status: Candidate release process — non-frozen, unreleased**

`docs/era4-protocol-release-v1.md` defines the first formal release criteria,
authenticated capability negotiation and explicit downgrade rules, plus
per-feature mixed-conformance boundaries. `docs/era4-capabilities.v1.json` is
a conservative candidate-process manifest: all release gates are false. This
slice adds no wire negotiation implementation and does not establish
previous/current interoperability, security review, WAN evidence, production,
public exposure, 0-RTT, FEC or multipath.


## 2026-09-29 — D067：Live PLPMTUD integration — runtime seam, and open policy candidates

**Status: Candidate — carrier seam only; no wire frame, socket, CLI or live probing.
Policy values below are NOT decided.**

`neko_carrier::ReliableUdpRuntime` gains an opt-in, default-off
`neko_reliable::Plpmtud`. The probe path is kept entirely outside `Recovery`, Reno
bytes-in-flight, `RetransmitBuffer` and the packet→frame map. A probe is therefore
not Session data: its loss is never congestion loss, never a PTO, and never
retransmission work. A probe also never enters the ACK packet-number space; it is
confirmed only by an explicit authenticated probe-ACK bound to
`(probe id, path generation, exact size)`. Admission against the congestion window
is checked before the model mutates, so a refusal consumes no probe id or budget.
Teardown drops probe state and fails every probe operation closed. The plan is
`docs/notes/plpmtud-live-integration-plan-20260929.md`.

Open policy candidates. They need a maintainer decision (routed through Session
85461) before any value is made a default or used outside an explicit opt-in:

1. **Probe congestion charging.** The ADR says probes "consume the same carrier
   pacing/congestion budget". The seam currently only *admission-checks* probe size
   against cwnd and does not charge bytes-in-flight. Charging would need a
   probe-owned charge/release path that stays out of loss accounting. Candidate:
   keep admission-only until decided.
2. **Probe size ceiling** (`max_mtu`). ADR example 1500, with `PathMtuLimits`
   header accounting of 28 (IPv4) / 48 (IPv6) bytes.
3. **Retry and budget.** Attempts per size (ADR candidate 2) and total probes per
   path generation (ADR candidate 32).
4. **Cadence and cooldown.** At most one probe per RTT, ≤1% of path bytes over a
   rolling interval, and a black-hole cooldown (ADR candidates; no value chosen).

No wire, CLI, socket, ICMP/PTB, IPv6, READY_LIVE, release-flag, H-I4-119 or D019
change.

**Working hypothesis for candidate 1 (2026-09-29):** Session 85461 agrees to
"admission-check only, not charged to bytes-in-flight" as the working hypothesis for
slices 2 and 3. The final value awaits maintainer confirmation; this is **not** a
decision.

**Fact for candidate 2 — the current UDP carrier base datagram (measured, exact
`cd90d0c`).** Measured with `strace` on a real loopback `failover` server/client pair,
with and without `--reliable-udp`. The live UDP Data datagram is
`seal_unreliable(ProcessMessage::Data)`:

| Layer | Bytes |
|---|---|
| Logical Data frame (`NK` magic 2 + version 1 + type 1 + session 8 + stream 8 + offset 8 + length 2) | 30 + payload |
| Sealed record (sequence 8 + record context 26 + AEAD tag 16) | +50 |
| **UDP payload** | **payload + 80** |

There is no separate outer packet header on this path; the sequence doubles as the
packet number. At the largest payload that works today (1170, see the defect below),
the largest emitted UDP payload is **1250 bytes**. That is an IP packet of
**1278 (IPv4) / 1298 (IPv6)**. All other datagrams observed are smaller (control
records ≤ 224, ACK ≤ 95). The effective base PLPMTU of the current carrier is
therefore 1278 on IPv4 as an IP packet, not the ADR's nominal 1200. A probe search
based at 1200 would start *below* traffic the carrier already sends.

**Experimental defaults approved by the administrator, 2026-09-29** (relayed by Session
85461; administrator's words: "建议照旧，先这样吧，反正必须要测"). These are
**experimental defaults pending measurement and review, not release policy**. They
apply only behind an explicit opt-in flag; PLPMTUD stays off by default, and the
status R row changes only once live evidence exists.

1. Congestion budget: probes are admission-checked against cwnd only and **not**
   charged to bytes-in-flight. This promotes the working hypothesis above to an
   experimental value.
2. `max_mtu` = 1500 (ADR candidate). The search starts at the measured current base,
   **IPv4 1278 / IPv6 1298** (see the table above), not 1200. Header overhead
   deducted: 28 bytes (IPv4) / 48 bytes (IPv6).
3. Retries: 2 attempts per size; at most 32 probes per path generation.
4. Cadence: at most one probe per RTT and no more than 1% of path bytes. Black-hole
   cooldown 30 s. **The 30 s value is 85461's provisional choice; it is not in the
   ADR** and must be labelled as such in evidence.

If measurement shows a value is unsuitable (for example 1500 black-holes on the local
path, or the 1% limit lets no probe out in a short session), the data is recorded and
reported to 85461. Values are not changed unilaterally.

**DF / fragmentation behaviour (measured 2026-09-29, before any socket change).**
The carrier sets no `IP_MTU_DISCOVER` / `IPV6_MTU_DISCOVER` / `IPV6_DONTFRAG` today.
Three namespaces A–R–B were used, with the bottleneck on R's egress (mid-path) and
Linux 6.8 defaults (`ip_no_pmtu_disc=0`):

| Case | Default socket | `PMTUDISC_PROBE` socket |
|---|---|---|
| v4 1400 over a 1278 hop, first send | lost; R returns ICMP frag-needed (mtu 1278); A caches PMTU 1278 | lost; ICMP returned; **cache ignored** |
| v4 1400, second send after the ICMP | **delivered** (fragmented at source from the cache) | lost again |
| v6 1400 over a 1350 hop, first send | lost; R returns Packet Too Big; A caches 1350 | lost |
| v6 1400, second send after the PTB | **delivered** (source fragmentation) | lost again |
| datagram that fits the hop | delivered | delivered |
| sender's own interface smaller than the datagram | v4: fragmented and delivered | v4: local **EMSGSIZE** at `sendto` |

So with the default socket a probe *above* the path MTU succeeds from its second
attempt onward. That is a false success, confirming 85461's concern. With
`PMTUDISC_PROBE` it never does. PLPMTUD evidence is therefore invalid unless the
probe socket sets DF/PROBE.

Two further facts:

- **Router ICMP versus silent black hole are different paths.** An undersized hop
  on a router returns ICMP (v4 frag-needed / v6 PTB). A `tc` `basic` filter on R's
  egress matching the **L3 total length** (`cmp(u16 at 2 layer network gt 1300)`
  for v4; for v6, IPv6 payload length `at 4 gt 1260`, which is L3 total > 1300)
  drops silently. Both tc drop counters incremented, and no new ICMP reached A.
- **IPv6 cannot run over a 1278-byte link.** IPv6 requires a minimum link MTU of
  1280. At 1278 the kernel removes the interface's IPv6 addresses, and a v6 `sendto`
  returns `ENETUNREACH`. The v6 base datagram is 1298 anyway, so an "IPv6 × 1278"
  matrix cell cannot be constructed.

**Slice 3 landed (2026-09-29, opt-in `--plpmtud` on `client`/`server`, UDP only).**
Experimental values per the approvals above; nothing here is release policy.

- Both ends must pass the flag. There is no capability negotiation
  (`VersionNegotiator` carries versions only), so a one-sided flag is an operator
  error that surfaces: an upgraded peer decodes kind 6/7, an unupgraded peer fails
  closed on the Malformed class, and the client fails closed on any DF failure
  (`PMTUDISC_PROBE`; on non-Linux or any setsockopt error it prints a diagnostic and
  exits nonzero — it never probes on a fragmentable socket).
- Client: after the data exchange it runs the bounded probe loop — binary search
  from the base 1278/1298 to `max_mtu` 1500, 2 attempts per size, 32 probes per
  generation, one probe per acknowledged exchange (≥50 ms spacing). Probe loss is
  probe-local evidence: it only lowers the search bound after the retries; it is
  never congestion loss, never retransmission. EMSGSIZE on send lowers only the
  bound. The probe-ACK wait uses the negotiated `--duration`.
- Server: answers an authenticated probe with the fixed 22-byte `PmtuProbeAck`
  (no amplification), stays reachable until its application deadline, then stops.
- The periodic command family never references the probe path (pinned by test).
- Local real-process evidence: loopback run converges to `confirmed_mtu=1500` with
  the flag on both ends, and with the flag off the output contains no PLPMTUD
  lines and D031 behaviour is unchanged. Loopback MTU is 65536, so this proves the
  plumbing, not a path MTU; the changed-hypothesis VPS run is the next step.

**Slice 3 blocker — the D031 unreliable cap forbids any probe above the base (found 2026-09-29, before writing slice 3).**
`seal_unreliable` / `open_unreliable` enforce the D031 bound of 1200 bytes of
plaintext (`MAX_UNRELIABLE_DATAGRAM`), and the live UDP carrier seals every datagram
through them. The seal overhead is fixed: sequence 8 + context 26 + tag 16 = 50
bytes. The largest sealable UDP datagram is therefore 1250 bytes, which is an IP
packet of **1278 (IPv4) / 1298 (IPv6)**. That is exactly the measured base above, so
every upward probe — anything from 1279 up to `max_mtu` 1500 — is refused at seal
time. A 1500-byte IPv4 probe needs 1422 bytes of plaintext (probe header 24 +
padding 1398); IPv6 needs 1402. Slice 3 cannot send a single useful probe without
changing a security bound. This entry proposes candidates only; **it decides
nothing**:

- **(A) Probe-only seal bound (recommended candidate).** Add a separate
  `seal_probe` / `open_probe` pair next to the unreliable pair, with its own
  ceiling `max_mtu − IP/UDP header − 50`, i.e. 1422 for IPv4 at `max_mtu` 1500.
  - The existing `MAX_UNRELIABLE_DATAGRAM` = 1200 stays unchanged for all Data.
  - The receiver opens with the larger bound only when `--plpmtud` is on. The
    plaintext must then decode as kind 6 `PmtuProbe`, otherwise the datagram is
    rejected.
  - Cost: a receiver with the flag on accepts up to 1472 bytes before AEAD instead
    of 1250.
  - The reply is a 22-byte `PmtuProbeAck`, so there is no amplification.
- **(B) Raise `MAX_UNRELIABLE_DATAGRAM` globally.** This changes D031 for all
  traffic, including default behaviour. Not recommended.
- **(C) Seal probes with the reliable `seal`** (bound `MAX_RECORD_PLAINTEXT` 4096).
  It reuses an existing API, but the pre-AEAD acceptance on the UDP receiver would
  have to rise to about 4146 bytes, more than (A) needs.

Until 85461 or the maintainer decides, slice 3 is not written. No implementation
may pick one of these unilaterally, because each changes a D031 security bound.

**Decision (85461, 2026-09-29): candidate (A), experimental, flag-only.**
This is a security-bound exception, not release policy.

- `neko_crypto::seal_probe` / `open_probe` share the one nonce manager and replay
  window of the `SecureSession`.
- Bounds are derived, not literal. With `PLPMTUD_MAX_MTU` = 1500 (the approved
  experimental `max_mtu`) and `RECORD_SEAL_OVERHEAD` = 50 (sequence 8 + context 26 +
  tag 16):
  - IPv4 probe plaintext ≤ 1500 − 28 − 50 = **1422**; IPv6 ≤ 1500 − 48 − 50 = **1402**;
  - the pre-authentication record size is ≤ **1472** (v4) / **1452** (v6), against
    D031's 1250.
- The receiver dispatch is `open_datagram(record, plpmtud)`.
  - With the flag off (`None`) it is exactly `open_unreliable`, and `open_probe`
    is unreachable.
  - With the flag on, only a record larger than the D031 bound goes to
    `open_probe`.
- Both ends admit nothing but a structurally valid probe: `NK`, version 1, kind 6,
  a 24-byte header, then exactly `padding_len` zero bytes. `seal_probe` checks
  before sealing, and `open_probe` checks after authentication.
- Every refusal is the same `SessionRejected` as `open_unreliable`. Data, ACK and
  other kinds cannot use the larger bound even with the flag on.

**Capability negotiation gap.** The only pre-data exchange is
`neko_wire::VersionNegotiator`, a version list (`SUPPORTED_VERSIONS` =
`[NEGOTIATION_VERSION]`) with no capability or extension field. Per 85461's rule, no
new mechanism is invented here. Probes are gated on the explicit flag being set on
**both** ends. A peer that has not been upgraded decodes kind 6/7 as `Malformed`:
the live `if let` loops skip it, and the periodic runner fails closed. So an
operator error of enabling the flag on only one side is visible, not silent.

**Defect found while measuring (not fixed here):** `failover` accepts `--bytes` up to
1200 (`MAX_BYTES = MAX_UNRELIABLE_DATAGRAM`), but that cap is applied to the user
payload. `seal_unreliable` applies the same 1200 cap to the *encoded logical frame*,
which is 30 bytes larger. For `--bytes` 1171–1200 the client therefore passes argument
validation and then panics (`SessionRejected` unwrap at `main.rs:2616`, exit 134).
The server times out (exit 2). Bisected: 1170 succeeds, 1171 fails. The fix is
either to cap `--bytes` at 1170 or to make the unreliable cap count the frame. That
choice decides what "base" means, so it is reported rather than chosen here.

**HK real-path survey facts (2026-09-30, run `hk-survey-20260930A`; evidence
`docs/notes/plpmtud-hk-survey-executed-20260930.md`, gated at `4fdde89`/`ebb8bee`;
frozen binary `efe5d922`).** Measured observations only — no value below is
changed and nothing is recommended:

- On both overlay cells that converged exactly (confirmed 1500 == all three
  oracles), every converged run sent exactly **8 probes** (ladder 1389→1445→
  1473→1487→1494→1497→1499→1500, one size per step, 8/8 acked, zero retries),
  after a data exchange of 211–778 ms. A clean path costs 8 probes and fits a
  2-exchange/8-second short session.
- On the WAN-loss cell (deadline-bounded in all three runs), 6–7 probes were
  sent within the 8 s (short) and 20 s (long) budgets: each unacked size burns
  its retry budget at the negotiated probe-ACK wait, so timeouts — not probe
  count (32) — are the binding constraint. Max acked size reached 1487 (long
  run) without ever confirming above the oracle; the search stayed bounded and
  fail-closed at the deadline.
- The ≤1%-of-path-bytes cadence candidate was **not enforced** by the
  admission-only implementation, and as literally written it would have
  permitted **zero** probes in these sessions: session data was 64 B (short) /
  256 B (long) while the probe stream was ~11.4 KB (8 probes × ~1.4 KB) —
  roughly 45–180× the data volume. Under the candidate as written, the
  observed 8-probe search would require ≥ ~1.1 MB of prior path data. Any
  future enforcement needs a definition that covers short sessions (e.g. a
  floor or a per-generation allowance); that is a policy decision, recorded
  here as an open fact, not a proposal.

**CONFIRMED-state raise mechanism (2026-09-30, 85461-directed slice; RFC 8899
§4.1).** Mechanism recorded; the interval value remains an open candidate, not
a decision.

- After convergence the model supports `start_raise_probe()`: one probe at
  `max_mtu`, charged to the same per-generation probe budget (32) as search
  probes. Its ACK raises `confirmed` through the normal authenticated-ack
  path; its timeout or local EMSGSIZE resolves the raise **without lowering
  `confirmed` or the search bound** — CONFIRMED is carried-traffic evidence,
  and only black-hole evidence (the next slice) may step it down. A refused
  raise reschedules the next interval.
- CLI: `--plpmtud-raise-interval <seconds>` (0 disables; absent = the RFC 8899
  reference value 300 s, externally anchored — it cannot fire inside the 30 s
  session deadline, so existing opt-in callers keep their previous behaviour
  unless they shorten it). Raise outcomes are machine-readable events
  (`plpmtud_raise_timeout`; refused raises surface as the existing
  emsgsize/retry events followed by the next interval).
- Host-local live verification (netns/veth, sudo ip, both endpoints
  teardown-verified by command): a 1400-MTU path converged at 1400; two
  raises at 1500 were refused while the path stayed 1400 (`confirmed` held at
  1400); after the veth grew to 1500 mid-session, the next interval's raise
  at 1500 was acked and `confirmed_mtu` advanced to 1500 — growth discovered,
  shrinkage never fabricated. Two wiring defects found and fixed by this live
  check before commit (the ack-path converged arm still broke out of the
  loop; a started raise was lost to the loop head's break) — recorded here as
  the reason the live check exists.

**Black-hole fallback semantics (2026-10-01, 85461-directed slice; ADR m2
"State machine and black-hole behavior").** Mechanism recorded.

- Two authoritative triggers reset the model identically: (a) a kernel
  EMSGSIZE whose reported path-MTU ceiling (clamped to `max_mtu` at the
  adapter entry and again in the model) sits **below the confirmed size but
  not below the base**; (b) `blackhole_threshold` (3) consecutive losses of
  datagrams at or below the confirmed size. Both atomically: confirmed ->
  base, outstanding cancelled, per-generation flags cleared, fresh generation
  with a fresh probe budget. The EMSGSIZE path bounds the re-search by the
  clamped ceiling; the loss path carries no ceiling so the bound only rises
  to the base if it was below. Never a silent downgrade: the client emits
  `plpmtud_blackhole_fallback {generation, ceiling}` and the re-search's new
  converged value prints as a fresh `plpmtud_converged` line (converged lines
  are value-change-driven, not event-driven).
- The CONFIRMED-state raise is allowed also at `confirmed == max_mtu`: that
  probe is the RFC 8899 CONFIRMED verification probe and is the only sender
  able to discover shrinkage (its local EMSGSIZE is the authoritative
  trigger). A raise timeout still never lowers anything.
- `observe_confirmed_size_loss` now returns the new generation on fallback
  (None below threshold). Losses above the confirmed size are not black-hole
  evidence; progress resets the run.
- Host-local live verification (netns/veth, teardown command-verified):
  1500-MTU path converged at 1500; the veth was dropped to 1300 mid-session;
  the next verification raise was refused locally with a 1300 ceiling; the
  model fell back (generation 2, ceiling 1300) and the re-search converged at
  1300. Shrinkage discovered through authoritative evidence only.
- The `--plpmtud-raise-interval` opt-in gates all raise/verification probes
  (unchanged from the raise slice).

---

## 2026-10-08 — D068：库层会话硬上限的 measurement 例外构造器

**Status: Provisional（设计已定；实现、断言与 gate 验证未落地，落地后转 Accepted）**

### 问题

W1 带宽测量的 512 MiB / 2 GiB 档被库层硬上限挡死：
`neko-session` 的 `SessionRuntime::new`（`crates/neko-session/src/lib.rs:1396-1412`）
拒绝任何超出 `HARD_MAX_RUNTIME_TOTAL_BYTES = 64 MiB`（`lib.rs:12`）或
`HARD_MAX_RUNTIME_QUEUE_RECORDS = 65,536`（`lib.rs:10`）的
`RuntimeLimits`。这些硬顶是安全防线，由 460 条断言（neko-session 内
`assert` 总数）与 CLI 侧 measurement pin（`crates/neko-cli/src/measurement.rs`
的 `const _` 编译期 pin 与 `tests/measurement_mode.rs` 集成测）共同锁定，
**默认构造器与全部既有断言必须原样保留，不允许默认放宽**。

现有 measurement 模式（D051 框架内，`NEKO_MEASUREMENT=1`）的哲学是
"研究顶 = 库层地板"——每个放宽值都被推导成恰好贴住某个 HARD 常量
（`measurement.rs` 文档头）。该哲学对 24h 时长、65,530 计数等维度够用，
但对 W1 的 512 MiB / 2 GiB 档结构性不够：库层地板本身低于测量目标。
这是第一次需要突破库层硬顶本身的例外，因此必须是一个显式、封闭、
自标记的库层构造器，而不是 CLI 侧数值调整。

### 选项

1. **全局上调 HARD 常量**（64 MiB → 2 GiB）。拒绝：默认防线即测量上限，
   安全语义与测量需求耦合，回滚面大，违背"安全上限不是性能参数"原则。
2. **`RuntimeLimits` 加 `measurement: bool` 标志**。拒绝：污染所有调用点的
   结构体字面量；默认路径的每处构造都多一个可写错的开关。
3. **新增独立例外构造器**（`SessionRuntime::new_measurement` 或等价命名的
   `pub fn`），接受一个封闭的例外上限集合。采纳：例外必须显式命名才能
   到达；默认 `new` 的校验逻辑一字不改；调用点可被 grep 审计。

### 证据

- 硬上限与校验点：`crates/neko-session/src/lib.rs:9-13`（五个 HARD 常量）、
  `:1396-1412`（构造器拒绝路径）。
- `max_total_bytes` 是生命周期累加器、只增不减：`crates/neko-cli/src/measurement.rs`
  文档头（periodic 例外值的推导依据，同一语义）。
- 例外集只需三轴：`max_total_bytes`、`max_queue_records`、以及派生的
  `max_queue_bytes`（HARD=16 MiB，`lib.rs:11`）。**`max_streams`（HARD=4,096）
  与 `max_record_bytes`（HARD=1 MiB）不入例外集**——bulk 负载是单/少 stream、
  记录 ≤ `PROCESS_FRAME_MAX`=4,096B（multistream 先例 `MULTISTREAM_RECORD_BYTES_MAX`=4,000）。
  **`max_session_window`/`max_stream_window` 无既有 HARD 硬顶**（构造器只查
  非零，`lib.rs:1407-1408`），bulk CLI 直接声明大窗口即可，无需库层例外。
- W1 定义（真实负载表）：512 MiB / 2 GiB 档；bulk 语义为 sink+分块校验+终末
  SHA-256（非回显），单向累计 = 数据量。
- 例外值推导：
  - `MEASUREMENT_MAX_TOTAL_BYTES = 2 GiB (2^31)`：W1 最大档，sink 语义下单向
    累计恰好覆盖。若未来 bulk 改回显语义（累计≈2×数据量），须先修订本 ADR
    将例外升至 4 GiB，不允许实现侧自行取巧。
  - `MEASUREMENT_MAX_QUEUE_RECORDS = 4 Mi (2^22 = 4,194,304)`：以 512 B 为
    最小可测记录粒度，2 GiB ÷ 512 B = 2^22，使记录轴在整个例外区间内不先于
    字节轴成为约束（现实 1,176 B 数据帧下 2 GiB ≈ 1.83M 条记录，字节轴先绑）。
  - `MEASUREMENT_MAX_QUEUE_BYTES = 2 GiB`：与 total 同值锁步——已发送未确认
    的在途窗口字节不可能超过生命周期总量。
- CLI measurement 先例（env 门控、编译期 pin、`measurement_mode=true`
  marker 行、capabilities 自报告）：`crates/neko-cli/src/measurement.rs`、
  `main.rs` capabilities 段。

### 决定

1. `neko-session` 新增例外构造器（建议名 `SessionRuntime::new_measurement`），
   仅放行封闭三轴 `{total_bytes ≤ 2 GiB, queue_records ≤ 4 Mi, queue_bytes ≤ 2 GiB}`；
   其余各轴（streams、record_bytes、windows、timeout 非零）沿用默认校验，
   越界仍 `InvalidLimits`。例外常量以 `pub const MEASUREMENT_MAX_RUNTIME_*`
   形式从 neko-session 导出，供 CLI 编译期 pin。
2. 默认构造器 `SessionRuntime::new` 行为逐字节不变；全部既有断言原样保留。
3. 例外路径的唯一合法调用点是 CLI 的 bulk/测量命令，且仅当
   `NEKO_MEASUREMENT=1`（复用 `measurement::enabled()`）；release 构建产物
   语义不变——例外构造器在默认 env 下不可达（CLI 侧集成测锁定）。
4. 自标记（observable 要求）：
   - CLI stdout 沿用既有 `measurement_mode=true relaxed_limits` marker
     （`measurement.rs emit_marker`），bulk 命令额外输出
     `measurement_limits_exceptions=total_bytes,queue_records,queue_bytes` 行；
   - capabilities JSON 在 measurement 模式报告例外字段；
   - **库层不新增 `RuntimeEventKind` 变体**——Era-4 observability v1 事件名
     为 append-only 契约（`docs/era4-observability-contract.md` §1.5），
     例外属于构造边界不属于事件语义，走 CLI 层自标记即可。
5. 断言影响（实现必须同步落地，详单见下）：现有 460 条断言零修改；
   新增约 10-14 条（默认路径补 2 条既有缺口 + 例外路径 8-12 条）。

### 断言影响清单（交实现的验收单）

保持不变（抽样点名，非穷举）：

- `crates/neko-session/src/lib.rs:3146` `hostile_runtime_limits_are_rejected_
  before_allocation`（queue_bytes / record_bytes HARD+1 拒绝）；
- `lib.rs:3281` `runtime_limits_reject_zero_and_above_hard_ceiling`
  （streams=0、queue_records=0/HARD+1、queue_bytes HARD+1、record_bytes=0、
  idle=0 拒绝）；
- CLI `measurement.rs` `const _` 七条编译期 pin、三条单测；
  `tests/measurement_mode.rs` 八条集成测（默认模式旧边缘仍拒绝）。

既有缺口，随本 ADR 顺手补（默认路径，各 1 条）：

- `max_total_bytes = HARD_MAX_RUNTIME_TOTAL_BYTES + 1` 的拒绝用例**目前不存在**
  ——本例外恰好落在此轴上，必须补上；
- `max_streams = HARD_MAX_RUNTIME_STREAMS + 1` 的拒绝用例同样不存在，补齐
  对称性。

例外路径新增（必须全绿才算落地）：

1. 交叉 pin：默认 `SessionRuntime::new` 拒绝例外尺寸（total=2 GiB /
   queue_records=4 Mi / queue_bytes=2 GiB 各自 `InvalidLimits`）——例外值
   不得渗入默认语义；
2. `new_measurement` 接受恰好等于三个例外常量的值，拒绝任一轴例外值+1；
3. 例外集封闭性：measurement 路径下 streams HARD+1、record_bytes HARD+1
   仍被拒绝；
4. 生命周期真到达：>64 MiB 累计（如 4 KiB × 16,385）不被 `TotalLimit`
   拦截、2 GiB 边界处拦截——证明运行期执行点引用 `self.limits` 而非
   HARD 常量（构造器校验与运行期执行是两处代码，此断言锁住后者）；
5. CLI 集成（`measurement_mode.rs` 风格，真二进制子进程）：
   `NEKO_MEASUREMENT` 未设时 bulk 不可用例外路径（拒绝或降级默认上限）；
   设 1 时 marker 与例外自标记行出现；
6. 编译期 pin（`measurement.rs const _` 先例）：CLI 例外常量 ≤
   `MEASUREMENT_MAX_RUNTIME_*` 且 > 默认 HARD 常量。

### 回滚

- 触发即回滚（任一）：① 例外尺寸逃逸进默认模式（测试 1 或 5 失败）；
  ② 运行期执行点被发现引用 HARD 常量而非 `self.limits`（测试 4 失败）；
  ③ bulk 例外路径实测出现无界内存增长/OOM。
- 回滚动作：删除 CLI 对 `new_measurement` 的调用点即完全回到现状
  （默认路径无任何依赖）；库层构造器可保留为 dead code 一版后移除。
- 回滚不要求清退已产生的测量数据——数据本身不依赖例外常量的存续。

---

## 2026-10-08 — D069：bulk 吞吐瓶颈归因（F1 证伪）与批量 AEAD 记录合包路线

**Status: Accepted**

### 问题

bulk 跨境实测 3.7-11.8 Mbps（同路径 HY2 75-206 Mbps）的瓶颈归因，与
吞吐修复的技术路线选择。

归因证据链（loopback 与实测数字见
`docs/limits/2026-10-08-bandwidth-remeasure-redacted.md`、
`docs/limits/2026-10-07-wan-limits-redacted.md`；P0 裁决实验见
`docs/limits/2026-10-08-p0-nodelay-redacted.md`，A/B 二进制 SHA-256 8ddf7e25/
134b5b05，NODELAY 修复合入本仓 `b81785e`）：

1. **F1（Nagle×delayed-ACK）对吞吐证伪**：P0 A/B 同窗交错实测，P1
   （RTT 50ms）B/A = 1.01×，P2（RTT 165ms）B/A = 0.77×（负优化）；
   环境哨兵全程绿。机制解释（对早期"逐记录 stop-and-wait"归因的更正）：
   bulk 客户端发送循环（`crates/neko-cli/src/bulk.rs:314-356`，b81785e
   未改动该循环）是 fire-and-forget 连续发送，循环内无 ACK 等待——
   连续写满段流上 Nagle 结构性失效，体段从不需要等前段 ACK。历史
   "3.4×RTT+40ms" 拟合式中的 +40ms 项真实存在但只作用于单交换延迟
   （stop-and-wait fixture 的服务端回复方向），不是 bulk 吞吐瓶颈；
   引用该拟合式的历史对照须注明 b81785e 版本分界（其后不再含 +40ms）。
2. **F2+F3 联合坐实为真实瓶颈**：loopback 147 MB/s（勘误 2026-10-11：
   原标 Mbps 有误，×8≈1176Mbps；2GiB/14.6s=146.8MB/s 自洽铁证）= 单核 73%、15.7 万
   记录/s——每记录固定 CPU 成本。F3 = 记录粒度上限 1170B（根子是 crypto
   `MAX_UNRELIABLE_DATAGRAM = 1200`，`crates/neko-crypto/src/lib.rs:163`
   的数据报语义：一个 sealed record = 一个不可分 AEAD 单元）；F2 = 每记录
   CPU（AEAD + ProcessMessage encode + syscall + 收端对称）。两者不独立：
   记录变大/合包 k 倍，每字节固定成本摊薄 k 倍，同一杠杆的两面。

### 选项

1. **R1 大记录**：上调 `MAX_UNRELIABLE_DATAGRAM`（或分叉 TCP 专用 seal API）。
2. **R2 多记录合包**：crypto 新增 `seal_batch`/`open_batch`——N 条 ≤1170B
   明文记录按长度前缀拼接后一次 AEAD 封装；单条记录语义、尺寸上限、
   nonce/tag 结构不变。
3. 窗口化/批量确认优先（v1 草案主菜，batched-ack-design v1，已存档）。
4. 不动（接受 147 Mbps CPU 墙）。

### 证据

- **R1 在 UDP 是陷阱**：记录 >1464B（1500−28−8）必然 IP 分片或依赖
  PLPMTUD 探路；28KB 记录 = 24 段分片，在实测 11.67% 丢包路径上整记录
  存活率 (1−0.1167)^24 ≈ 5.3%。R1 仅在 TCP（字节流无 MTU 语义）可行。
- **R2 效率与 R1 等价**（一次 tag 验证覆盖 N 条）且不触碰
  `MAX_UNRELIABLE_DATAGRAM` 公共语义；replay 防护按 sealed batch 序列
  计，批内记录的 session 去重照常。
- **R2 是窗口化的基建**：合包点 = reliable 层 frame→packet 打包点
  （`DEFAULT_MAX_FRAMES_PER_PACKET = 64` 已预留，`crates/neko-reliable/
  src/lib.rs:9`）——一套基建两个用途。
- **窗口化降级依据**：TCP 侧 fire-and-forget 无 ACK 往返，窗口化无吞吐
  收益；UDP 侧收益真实但以 R2（打包基建）与 UDP bulk 路径存在为前提。
- **收益测算**（机制保证上限，跨境数字待 R2 实测不预填）：loopback
  CPU 墙 147 → ~770 MB/s（勘误 2026-10-11：本段与 147 基线同为 MB/s
  口径族，×8≈6160Mbps）（N=8 合包，每记录固定成本 4.65µs 摊到 9360B/batch，
  线性成本修正 α=0.7 保守值）。跨境收端 CPU 墙各端不同（P1/P2 实测
  3.2 倍差异），兑现度是待测问题。

### 决定

1. **R2 多记录合包为主线**：`seal_batch`/`open_batch` 长度前缀 framing；
   默认 batch 上限 8×1200（9.6KB，与现有单记录域同量级），measurement
   例外（`NEKO_MEASUREMENT=1` bulk 路径，D068 门控先例）放大至
   D068 例外集内。R2 先行。
2. **R1 大记录降为懒加载**：TCP-only 分档（若 R2 后仍需）。判据：R2 落地
   实测后 loopback >500 Mbps 且跨境 >50 Mbps，则 R1 不做。
3. **窗口化第三优先级保留设计不推进**：v1 草案 §2-3 分层/机制/安全设计
   有效存档（reliable 层 AckRanges/Recovery/Reno 基建已存在且被 failover
   验证）；TCP 侧取消，UDP 侧触发条件 = UDP 轴实测启动（W5/W9 或 QoS
   对照需要）。
4. **分层铁律**：batch 是 crypto 层封装，**不进 ProcessMessage**
   （保 `PROCESS_FRAME_MAX = 4096` 语义）；合包点 = reliable 层
   frame→packet 打包层，与 `MAX_FRAMES_PER_PACKET = 64` 预留对齐。
   UDP 上 batch 总尺寸 ≤1464B（无分片、无 PLPMTUD 依赖；PLPMTUD
   confirmed <1464 时自动降 N）。
5. **b81785e 负优化修正为前置缺陷修复**（头+体合并单 write，消除 4B 头
   独立成段致包数×2 的退化）——独立于 D069 排期，已另行指派。

### 断言影响

既有断言零修改（batch 为新 API 面，不触碰 `seal_unreliable` 路径与
ProcessMessage 语义）。新增预估 10-14 条：batch 编解码往返 ×N 边界、
畸形长度前缀负测（截断/重叠/恶意 N）、N=1 退化等价单记录、合包防重放
no-op、measurement 例外上限边界+1 拒绝、默认模式 batch 不可达（CLI
门控集成测）、UDP batch ≤1464 编译期 pin。合包长度前缀域为新增攻击面，
必须过既有 fuzz-smoke 管线。

### 回滚

- 删除 CLI 对 `seal_batch`/`open_batch` 的调用点即完全回滚（新 API 不进
  默认路径即无默认面）；数据不清退。
- 触发（任一）：合包解码 fuzz 出假成功或 panic；measurement 例外逃逸
  默认模式；UDP batch 在 pmtu <1464 路径未自动降 N 出现分片；内存越
  D068 防线。

<!-- D069-end -->

---

## 2026-10-10 — D070：UDP 发送窗口（Reno AIMD + SACK）与 replay 窗口耦合

**Status: Accepted**

### 问题

UDP bulk 路径不存在（bulk 命令 TCP-only）；UDP 侧现有命令全是停等形态
（probe 单包、failover 逐 DeliveryAck）。mesh 实测（2026-10-10，NET酱）：
78ms RTT 停等 79.0ms/exchange、单向 4.7 Mbps（= 同路径 TCP bulk 15.6 的
30%）、**count=2000/13980 全死**（无重传，单包丢失即 client 放弃，3s
per-wait cap）。D069 R2 合包杠杆在 UDP 上结构性不存在（sealed record
wire = 1200+50 = 1250B，2×1250 > 1464 MTU 预算 → batch N=1 封顶）——
**窗口化是 UDP 轴唯一吞吐/可靠性杠杆**。W5（码率流）/W9（failover 背景
流量）启动判据已满足（#6 已修、弹药在手、管理员授权「需要测」）。

**基线自洽注记**：4.7 Mbps ÷ (1250B×8/79ms ≈ 126.6 kbps/W) ≈ 有效并发
37——mesh 实测形态是"每流停等 × ~37 路隐式并发"的产物。窗口化的本质
是把隐式并发变成显式窗口 + 重传 + 拥塞控制：吞吐不靠路径时序运气，靠
机制；可靠性从 count>2000 全死变成有界重传全 confirm。**主价值是可靠
性与可控性；0% 丢路径吞吐收益上限 ≈ +30%**（W=48@78ms ≈ 6.1 Mbps vs
基线 4.7）。

### 选项

1. 固定窗口 W + Go-Back-N 全量重传。
2. Reno AIMD + SACK 选择性重传（复用 neko-reliable 全套）。
3. BBR-lite 带宽探测。

### 证据

- **基建零新造**：`Reno`（cwnd/ssthresh/bytes_in_flight/pacing，
  `crates/neko-reliable/src/lib.rs:477-529`）、`Recovery`（on_ack/on_pto/
  abandon_sent/frame_outstanding，`:215-475`）、`RttEstimator`、
  `AckRanges`（SACK 结构）全部已存在且被 failover 路径验证（CLI 已接线
  `apply_ack`，H-R9-025 typed outcome）。wire ACK 帧（`RecordType::Ack` +
  `encode_ack`，≤32 ranges + ack_delay_us，`neko-wire/src/lib.rs:858-899`）
  已冻结。
- **拒绝固定窗口**：高丢包无收缩 → 重传风暴（安全面）；低丢包不涨 →
  吞吐浪费。**拒绝 BBR**：主动带宽探测是测速风暴攻击面 + 算法量级大；
  √p 高丢包缺口（p=11.67% 实测路径稳态 ≤1.72 Mbps）属 BBR 类独立 ADR。
- **replay 窗口耦合推导**：crypto `MAX_REPLAY_WINDOW = 64`
  （`crates/neko-crypto/src/lib.rs:13`）是接收端滑窗宽度；in-flight 数据
  record 达 64 时乱序到达会让重传滑出窗口被误判 replay。**cwnd ≤ 48**
  （64 − 16 余量，覆盖 ACK 帧与乱序抖动），编译期 pin。
- **吞吐模型**（mesh 78ms、1250B wire record）：W=8/16/32/48 →
  0.86/2.03/4.05/6.08 Mbps（0% 丢，窗口受限）；p=11.67% 时全档被
  Reno √p 稳态（MSS/(RTT×√p)）压至 ≤1.72 Mbps。追平 TCP bulk 15.6 需
  多 stream 复用（现成机制，独立 Recovery 实例）或 BBR/记录粒度——均非
  本设计范围。
- **PLPMTUD 交互**：数据 record 1250+28 = 1278B < 1464 ✓；路径
  confirmed MTU < 1300 时 1278B 包超路径容量 → IP 分片风险。运行中自
  适应降粒度会引入伪造小 PMTU 的降级攻击面；fail-closed 拒绝启动是
  正确语义（D067 fail-closed 先例）。

### 决定

1. **Reno AIMD + SACK 选择性重传**，全部复用 neko-reliable 既有 API 与
   wire ACK 帧，零新协议面、零新算法。窗口档位 `--window {8,16,32,48}`
   默认 32。
2. **cwnd ≤ 48 编译期 pin**（replay 耦合推导）。注记：若 mesh 实测出现
   replay 误杀（回滚触发器一），先降 W 再查余量，**不许临时放宽 pin**。
3. **既有行为变更（显式声明）**：重传-重复 record 到达接收端时，若原
   record 已被接受 → **静默 no-op（不 fail 会话）**——TCP 语义本身如此
   （重复段 no-op），杀会话等于把丢包升级成 DoS；replay 防线职责是拒绝
   未认证重放，已接受的认证重复是幂等良性。现状 bulk server 的
   `fail("unauthenticated bulk data")` 行为在 UDP 窗口化路径改为跳过
   继续。nonce 序不因重传消耗（重传不调 seal，无新 nonce）；0868859
   「试解失败不烧序列号」语义沿用。**断言④⑤（no-op 不死会话、nonce
   不因重传消耗）为硬门。**
4. **接收端资源硬顶**：排序缓冲 ≤ 窗口内 records = 48×1250B = 60KB/
   会话；ACK 编码缓冲 ≤32 ranges——远低于 D068 例外集与 64MiB 默认
   防线，**不需要新例外**。放大系数 pin：ACK 字节 < 数据字节 × 0.25。
5. **PLPMTUD confirmed < 1300 → fail-closed 拒绝启动**（UDP bulk 路径）。
6. UDP bulk 走 `NEKO_MEASUREMENT=1` 门控（D068/D069 先例）；默认模式
   UDP bulk 不可达。
7. W5/W9 启动判据满足（#6 已修、mesh 弹药、管理员「需要测」）——P4
   立项成立，优先级：可靠性全 confirm > W9 载体 > 吞吐。

### 断言影响

既有断言零修改（窗口化是新命令分支，不触碰 TCP 路径与 failover 现状）。
新增预估 12-16 条：① cwnd≤48 编译期 pin；② 窗口门控（cwnd 满拒绝）；
③ SACK 乱序结算；④ **重传到达已接受 record → no-op 不死会话（硬门）**；
⑤ **nonce 不因重传消耗（硬门）**；⑥ PACKET_THRESHOLD=3 快速重传；⑦
LOSS_TIME 判丢；⑧ PTO backoff + persistent congestion cwnd 重置；⑨ ACK
≤32 ranges 截断保序；⑩ 排序缓冲 ≤60KB；⑪ 放大系数 <0.25；⑫ PLPMTUD
<1300 fail-closed；⑬ 非 measurement 模式 UDP bulk 不可达；⑭ **netns
注入丢包下 count=2000/13980 全 confirm（对「全死」的直接回归）**；⑮
窗口耗尽超时的可观测终态事件；⑯ 多 stream 独立 cwnd 不互染。

### 回滚

- 删 `--transport udp` 分支即完全回滚（TCP 路径零依赖）；neko-reliable/
  wire ACK 均为既有面不动。
- 触发（任一）：① replay 误杀会话（先降 W 再查余量，不许放宽 pin）；
  ② netns 矩阵假成功；③ 放大系数超标；④ 排序缓冲越顶；⑤ count>2000
  回归失败。
- 数据不清退；mesh 实测标注实现世代（停等 vs W 窗口）。

<!-- D070-end -->

---

## 2026-10-11 — D071：research-scope SOCKS5 代理入口（supersede D051 no-proxy 条款）

**Status: Accepted**

### 问题

W 表真实应用对比（W2 网页多对象/W4 混合流量/W7 多客户端）需要「同一
应用经隧道」入口；bulk 命令测的是协议层 goodput，不是应用经隧道。
D051（2026-08-29）明文 "no proxy/tunnel behavior"（本文件 :789-801；
`crates/neko-cli/src/main.rs:57` USAGE 尾行同款），与代理入口**直接冲突**
——需要显式修订而非默认蔓延。设计源：代理入口研究报告 v2（仓库外
战役目录 `proxy-entry-research.md`，迷迭香主笔、佩丽卡评审通过；生态
对照/落点分析/安全边界全文见该报告）。

### 选项

1. 显式代理 SOCKS5 本地入口（CLI 子命令族，TCP-only）。
2. 透明代理/TUN/链式/CDN 中转（生态四档）。
3. 端口转发（无 CONNECT 协议面）。

### 证据

- 生态对照（报告 §1.1）：显式代理最适配（不动路由/系统、白名单可控、
  curl --socks5 即测）；透明代理/TUN 违反实验约束 5（不碰生产路由）且
  TUN 已拒绝（D069 v1 裁决）；链式/CDN 当前无场景。
- 落点裁决（报告 §2.1）：CLI 应用层（socks 子命令族）零协议面变更——
  wire/帧/记录格式全不动，replay/放大防线零影响；carrier 层插拔
  （ProxyCarrier）语义不兼容（carrier 搬运 sealed 记录、代理转发发生在
  明文应用层）且 D064 warm-path 契约要全量重推——拒绝。
- TCP 载体吞吐已达标（130.8 Mbps 跨境实测，bandwidth-remeasure §七）；
  UDP 载体窗口化 1.3-1.7 Mbps < W5 最低档 2 Mbps——UDP 入口 defer
  （D073）。
- 契约对照（报告 §3.5）：D068-D070 逐条零冲突；socks 复用
  measurement 门控属"测量命令"家族自然延伸，需本 ADR 显式点名。

### 决定

1. **supersede D051 的 "no proxy/tunnel behavior" 条款**：显式代理入口
   （SOCKS5 CONNECT 子集，TCP-only，RFC 1928 no-auth 段——认证由猫娘
   Noise 握手前置完成）纳入 research 边界。D051 其余边界（端口段
   40080-40100、单交换 probe 语义、production 不可用）**不变**。
2. 形态：`neko socks-server` / `neko socks-client` 子命令族；客户端
   127.0.0.1-only 监听，每 SOCKS CONNECT 映射为 1 个 Session stream，
   双向泵；服务端白名单出站（见下）。
3. **安全红线（报告 §4 全量）**：server 侧出站**默认 deny 白名单
   fail-closed**（`--allow IP:port` 显式列表，无参数拒启，D067 fail-closed
   先例；域名形态 defer 避免 DNS 依赖面）+ 内网段显式 deny 双保险；
   客户端 127.0.0.1-only；**CONNECT 目标地址不落日志**（只记 allow/deny
   计数）；SOCKS5 解析器过 fuzz-smoke 管线（帧上限 512B）。
4. 门控：`NEKO_MEASUREMENT=1`（D068 先例链）；capabilities JSON 自报告
   `requires` 字段；**不扩 D068 例外集**（socks 初版挂 measurement 门 +
   bytes-total 硬顶 2GiB，W1 档够用；无上限长连接属 release 语义本阶段
   不做）。
5. 同步修订：USAGE 尾行、m5 门注记（release 语义不动——代理入口只在
   research scope）；库层不加 RuntimeEventKind（era4 append-only，D068
   同款处理）；failover r9 契约零触碰（泵活在 session 层之上；断言
   含"迁移期 pump 不误杀会话"）。
6. MVP 出界清单（报告 §5.1）：UDP ASSOCIATE、域名白名单、BIND、多跳、
   透明代理、TUN、CDN 中转、feature gate 物理隔离——全不做。

### 断言影响

新增（MVP 断言套件，报告 §5.1）：SOCKS5 解析 fuzz-smoke、半关闭传播
（HY2 half-close 坑先例）、白名单 fail-closed（无 --allow 拒启）、内网段
deny、迁移期 pump 不误杀、并发上限拒绝、pump 缓冲上限、measurement
门控不可达（默认模式）。既有断言零修改。

### 回滚

- 删 socks 子命令族即完全回滚——协议面零残留，D051 原语义随之恢复。
- 触发（任一）：白名单语义被绕过（fuzz/审计发现）；解析器 panic/
  假成功；measurement 例外逃逸默认模式；目标地址泄露进日志。

<!-- D071-end -->

---

## 2026-10-11 — D072：socks-server 多连接生命周期（preauth 语义不变、持有方式变）

**Status: Accepted**

### 问题

server 单连接即退是 lane-b U5 识别的功能面缺失（`main.rs:710-727`
server 单交换即 return、`periodic.rs:361` 认证即 break、`bulk.rs:178-207`
认证一个出循环），与 W2（6 并发流）/W7（多客户端）结构性矛盾。SOCKS5
入口（D071）每 CONNECT 一 stream、多连接是常态，需要多连接生命周期。

### 选项

1. 改造既有 server/periodic/bulk 循环为 accept 循环 + 并发记账。
2. socks-server 独立命令自带多连接，既有命令零改动。

### 证据

- preauth admission 本就是逐连接记账（`preauth.rs admit_carrier`，
  per-connection 预算，D019 契约）——多连接只需持有方式从单个
  ticket 变 `HashMap<ConnId, Ticket>`，语义无变。
- 选项 1 会把 R9/r9 时序断言面全部拖入变更（failover/periodic 的
  单连接行为是被既有测试冻结的）；选项 2 冲突面最小。

### 决定

1. **socks-server 独立实现多连接生命周期**（选项 2）：accept 循环 +
   每连接 preauth ticket 并存 + 全局并发上限 **16**（multistream
   MAX_STREAMS=16 先例）+ 每连接 pump 缓冲上限 **64KiB 双向**
   （framed.rs 既有量级）。既有 server/periodic/bulk 命令**零改动**。
2. preauth admission 语义（D019 per-connection 预算、reject-and-continue
   形态）**不变**——D019 全量断言为准入硬门。
3. W6/W7 全档压测另立授权（W 表防 DDoS 约束：建连 ≤50/s）——本 ADR
   的并发 16 是 W7 的第一步，不是全档许可。

### 断言影响

新增：并发上限 16 拒绝、每连接 ticket 独立结算、全局预算跨连接聚合、
socks 连接关闭的 ticket 释放、preauth 语义回归（D019 既有断言全绿）。
既有断言零修改（socks-server 是新命令，不触碰既有循环）。

### 回滚

- 删 socks-server 即回滚；既有命令从未被改，无残留。
- 触发：preauth 记账回归（D019 断言红）；并发/资源上限被击穿。

<!-- D072-end -->

---

## 2026-10-11 — D073：UDP 载体代理入口 defer 记录

**Status: Research（deferred）**

UDP 代理入口（SOCKS5 UDP ASSOCIATE 或 QUIC 式载体复用）**显式 defer**，
理由一行入档防止未来重复论证：

1. UDP 窗口化吞吐 1.3-1.7 Mbps（p4d 实测，w=32/w=48 档）低于 W5 最低档
   2 Mbps——载体本身承载不起码率流。
2. replay 窗口是 per-session 单实例 64 宽（`neko-crypto lib.rs:13,607`）
   ——多 stream 共享同一滑窗，每 stream 有效 in-flight 窗口被摊薄，
   D070 的 cwnd≤48 pin（64−16 余量）在多流下进一步收紧，吞吐更差。

**重启条件**（任一满足再议）：D070 后续演进（多流复用/BBR/记录粒度）
使 UDP 载体吞吐 ≥ W5 最低档；或 replay 窗口语义演进为 per-stream。
TCP 载体入口（D071/D072）不受本 defer 影响。

<!-- D073-end -->

---

## 2026-10-12 — D074：bulk UDP 事件循环重构收链 + R1 大记录/多流复用排期裁决

**Status: Accepted**

### 问题

D070 窗口化落地后 mesh 单流 1.30 Mbps（w=32，13980 全 confirm）距 cwnd
数学上限 4.05 有 3× 缺口；D069 R1 懒加载判据勘误后三项全过线（loopback
2215 / XJ 568 > 500，跨境 130.8 > 50），大记录解锁待排期。吞吐归因链
经历一次证伪-反转：Phase 0 曾推断 PTO `max_ack_delay=0` 与 ACK 攒批
40ms 失配，赛希三重证据复核反转——实现是即时逐包 ACK（`bulk_udp.rs`
flush_ack 逐包调用 :406/:460/:529/:538、take_ack(0) :240，
PacketAckTracker 无定时器），参数正确零代码变更。**错误根源是设计-实现
分叉**：D070 决定段「64 记录/40ms 先到」攒批表述从未按 40ms 实现，设计
文本被当成了实现事实。

### 决定

1. **Phase 0' 事件循环重构（已实施收链）**：真限制因子为客户端
   「send-burst→recv-drain」轮次结构（c443fa3 钉死：turns=698，
   窗口级停等形态；idle-break 证伪）。流水线片（c2408e9）把准入循环
   提升为 admit_records() 并从 ACK 分支再调用——每个 retire 帧滑窗后
   替补帧在 drain 内发出，溶解停等。**loopback 13980：34.3s→0.84s
   （41×）、PTO 416→5、丢包矩阵 7/7 绿（269s→104s）、SHA 链不变**；
   **mesh 78ms：1.30→1.32 Mbps（+1.5%）**、retransmits 0、稳态
   telemetry infl=16/unsent=0/bif=20000（窗口打满、ACK 时钟连续）。
   读数：轮次结构是本地路径主导限制（41×），78ms 路径上不是（+1.5%）
   ——**次级因子浮现**。
2. **次级因子分离**：per-record ~227ms（32 outstanding ÷ 141 rec/s，
   远超 78ms 空闲 RTT）→ mesh 隧道路径排队或 ACK 节拍；1.32 vs 4.05
   剩余差距归此。cwnd 数学域在现有记录尺寸下不可达。
3. **R1 大记录（TCP-only，3-4 人日）**：`seal_large/open_large`，N=1
   batch 帧装 ≤28,672B 单元素，复用 batch framing/decode/replay 路径；
   bulk TCP `--record-bytes` 三档 {4096, 14336, 28672}，28KB 档
   NEKO_MEASUREMENT=1 门控；ProcessMessage 旁路（batch 层 18B 头）；
   **PROCESS_FRAME_MAX=4096 与 MAX_RECORD_PLAINTEXT 常量不动**（大记录
   是 batch 域例外）；r9 契约不触碰。**排期论据**：per-record ~227ms
   是「每记录税」，R1 摊薄税基 24.5×（杠杆作用于因子本身），强于多流
   的并行复制；XJ 大文件需求紧迫则 R1 先行。

   > **实测修正（2026-10-13，R1 三层数据）**：mesh 28672 档 1.86
   > （vs 1.32，+41%）、LAN +21-28%；XJ 墙实测为 per-byte 线速，
   > per-record 税仅占残余 10-15%——「24.5× 摊薄」是机制上界非兑现值，
   > 量级预期校准为 +20-40%。排期结论不变（多流 defer 后 R1 为唯一活跃
   > 吞吐线）。附注：1.86 疑似路径钳制下限（见条款 4 括注），双锚恢复
   > 后 28672 档应复测读真值。方法教训：机制上界作排期论据须附预测带
   > 与验证责任（设计 §3.1 已带 ±60% 声明，§3.1bis 漏标，本轮补）。
   >
   > **真值回填（2026-10-13 晚，干净路径复测）**：迁线锚 bjlh↔us-209
   > （165ms，wg-bjrelay 弃用后干净公网）1170 档恢复 15.22 Mbps（历史
   > 15.6 ✓）；28672 档 = **17.87 Mbps（+17.4%）**、14336 = 16.59
   > （+9.0%），SHA 全 confirm——mesh 劣化期数字确认为路径掩蔽，R1
   > 收益判定以干净路径本数为准（真实但温和，落在校准带 +20-40% 下沿
   > 之下，per-byte AEAD 占主导）。详见 limits/2026-10-13-international-
   > matrix-redacted.md。
4. **多流复用（W5 需求驱动时启动，2-3 人日）**：socket-per-stream
   （`--streams {1,2,4,8}`），每流独立 socket/Recovery/Reno/
   SecureSession；**零 wire 改动**；接收端资源 = D070 清单 ×N。
   收益按 **1.32 基线** ×N 重算：N=4 线性 5.28 / 共享排队打折保守
   ×50% ≈ 3——**W5 最低档 2 Mbps 过线保底档为 N=4**。共享资源风险
   （mesh 隧道路径排队/网关 PPS/server 事件循环汇入）实施时逐项观测；
   **N=2 单点先测打折系数（≥70% 线性再扩矩阵）**。

   > **裁决修正（2026-10-13）**：UDP 1.32 与 TCP R1 1.86 同路径同时段
   > 收敛于 ~2 级，而两日前 TCP 15.6/UDP 盲发 4.7——双栈收敛指向路径级
   > 上界。N=2 探针在此假设下产生假绿灯（钳 ~1.9 → 系数 ≈72% ≥ 70%
   > 门），判据失效。**多流 defer**；重启条件 = 双锚重锚（TCP bulk/UDP
   > 盲发原锚，零代码）恢复 10/4 级 且 W5 到，先重锚后探针。
5. **互补声明**：R1 救 TCP/CPU 墙并摊薄 per-record 税基、多流救 UDP/
   吞吐靠并行复制，作用域不相交，两线并行不互斥；UDP 轴不做 R1
   （分片陷阱，D069 已证 24 段@11.67%→5.3% 存活）。
6. **判据回填**：D069 R1 懒加载判据维持原文，落库注记「2026-10-11
   勘误后重读：全过线，R1 解锁」。
7. **socks 泵停等同根（另立 D075 建议）**：W2/W4 2-7KB/s 与 bulk 同
   结构停等已证同根。建议另立 D075 而非并入本 ADR（载体/组件/断言面
   不同；D074 Phase 0' 的 ACK 驱动准入经验作设计输入——「读到即泵」
   形态同构；保持 ADR 单一主题）。

### 教训（入档）

Phase 0 的证伪-反转全链值得留痕：**设计文本与实现的分叉是复审陷阱
——文本引用只配做线索，一致性必须用代码验证**。D070「64 记录/40ms
先到」的攒批表述与即时逐包 ACK 实现分叉，导致 Phase 0 原推断（PTO
参数缺陷）方向性错误；赛希以三重证据（代码路径/PTO 归因/数字自洽
~437 轮拆法 vs 实测 698 turns 勘正为 144ms/turn）反转结论。416 次 PTO
实为轮次间隙伴生（探针被 pre-open 重复门吸收，duplicates_skipped
416 = PTO 416 自洽）。

### 断言

Phase 0' 已达成（实测记录）：turn_count 进 NEKO_UDP_DEBUG 心跳；零丢包
PTO 416→5；loopback 41×。R1/多流断言清单与回滚触发（28KB fuzz 假成功/
panic、大记录渗入 ProcessMessage、N 流 ACK 串扰、资源×N 越顶、多流低于
线性×70% 停线归因）见设计文档（收链版 v3）与实现 PR 描述。

### 回滚

- Phase 0'：重构分支删除即回滚（主循环回到轮次结构，基线 1.30 可复现）。
- R1：删 `--record-bytes` 大档分支即回滚；seal_large 不进默认路径。
- 多流：删 `--streams` 分支即回滚（单流 = 现状默认）。

<!-- D074-end -->

---

## 2026-10-13 — D076：per-connection 入向钳制定案 + W5 多流重启门控通过

**Status: Accepted**

### 问题

美国→中国大陆入向（公网 TCP）单连接塌至 0.1-0.5 Mbps，出向 36-50 Mbps
正常（2026-10-12 国际矩阵，三条美国腿一致）。当时判读「协议层无解」。
两悬案待定：①钳制是路径级（总容量塌）还是 per-connection（单连接被压、
总容量在）？②XJ 下行入向病（0.04-1.93 Mbps）是持续还是窗口性？

### 证据

实验 A（US→CN 多流聚合，us-209→bjlh 公网 iperf3 30s，2026-10-13 晨）：

| N | 聚合接收 | 倍数 |
|---|---|---|
| 1 | 0.49 Mbps | 1× |
| 2 | 3.65 Mbps | 7.4× |
| 4 | **199 Mbps** | 406× |
| 8 | 193 Mbps | 394× |

实验 B（XJ 下行复测，物理口钉路由，curl 64MB）：单流 2.98s 全量 =
**180 Mbps**，4 并发合计 **199.6 Mbps**（昨日 0.04-1.93 → 今日 180；
恢复窗口 2026-10-12 晚–10-13 晨，与矩阵入向塌同窗口，运营商窗口性
拥塞特征）。原始数据：limits/2026-10-13-international-matrix-redacted.md。

### 决定

1. **per-connection 钳制坐实**：单连接被压至 0.5 Mbps 级，路径总容量
   ~200 Mbps 存在，N=4 即饱和（N=8 持平）。矩阵文档「协议层无解」
   修正为「**单连接无解，多流（≥4）有解**」。
2. **W5 多流重启门控通过**：D074 条款 4 的重启条件（双锚重锚恢复）已
   满足（TCP 15.22 / R1 17.87，mesh 劣化期确认为路径掩蔽）；且本实验
   给出明确收益场景——US→CN 方向 N=4 即 400× 级。socks 每 CONNECT
   一连接天然适配多流形态，bulk `--streams`（socket-per-stream，D074
   条款 3）为现成载体。**正式开工排期另立条目，此处只定门控通过+判据
   修正。**
3. **跳变形态为开放问题**：N=2→N=4 非单调跳变（3.65→199）机制未定
   （流数阈值解除钳制 vs 多流 TCP 拥塞协同探测路径容量），留给 W5
   实现时的流数自适应设计做输入。

### 断言

- 实验 A/B 数字可复现（iperf3 -P 与并行 curl，方法见矩阵文档 §5）。
- 「单连接无解，多流有解」判读域：US→CN 公网 TCP、腾讯北京目标类；
  其他方向/目标未测不外推。

### 回滚

纯测量定案 + 判据修正，无代码。若后续复测 N=4 聚合不再呈现 ~200Mbps
级（窗口性钳制完全消退），本条降级为窗口期观察记录，判读不回滚
（per-connection 形态在窗口期内已坐实）。

<!-- D076-end -->

> **因果措辞更正（2026-10-13，D076-C）**：本条「坐实」级因果表述已被
> docs/decisions/d076-causal-correction.md 降级——可辩护结论为「多流恢复
> 已观察，因果机制未解决」（时间窗/路径熵混杂未分离，复检协议见
> docs/experiments/d076-causal-recheck.md）。测量数据与 W5 一期实现不受
> 影响。

---

## 2026-10-14 — D077：W5 多流 bulk 实现与验收（D076 门控后的开工定案）

**Status: Accepted**

### 问题

D076 通过 W5 重启门控（双锚恢复 + per-connection 收益场景明确）。开工范围收紧：固定流数、防过度设计；N=2→N=4 跳变机制（流数阈值 vs 拥塞协同）留二期。

### 决定（设计三决定 + 默认值裁定）

1. **socket-per-stream**：每流独立 TCP 连接/handshake/SecureSession/SessionRuntime，零 wire 改动。每流在外部看就是现有单流 bulk。
2. **全局顺序分片**（非 round-robin）：流 i 拿不相交区间 [i·chunk,(i+1)·chunk)，两侧从 (total,streams) 独立确定性推导，无协商。**wire offset 保持连接本地 0 基**（SessionRuntime 契约零改动），全局记录身份由确定性 payload（`payload_block(global_index)`）承载，服务端按 shard 基数平移校验。客户端按流号顺序 connect+握手 → 到达序=流号=shard 号。
3. **聚合 receipt = 合取**：每流独立 SHA-256 receipt（现有机制不动），任一流死/超时→ok=false 且进程退出（fail-closed 同单流纪律）。
4. **`--streams {1,2,4,8}` 默认 1**（佩丽卡裁定）：锚命令行无参=单流 byte-compatible，多流必须显式——协议变化看得见。rate-limit 语义 per-stream（文档标注，一期不自动分摊）。

### 证据（2026-10-13/14 实测）

- **实现**：commit 66fc70c（bulk.rs multi 路径 + w5_multistream.rs 集成测试）。loopback 五测全绿（flag 域 / N=4 全 confirm + 4 SHA 各异 / streams=1 legacy 形态 / 多流对 legacy server fail-closed）+ shard exact-cover 单测。
- **锚回归**：bjlh→us-209 1170/256MiB = 121.8 Mbps 真值（字段值 14.86，基线 -2.4%，±10% 内），SHA b9487c16 与前日完全一致（确定性分片交叉验证）。
- **N=1 无劣化**：无参路径与 streams=1 输出逐字段等价（测试断言+实跑双验）。
- **fail-closed 实战**：掐断 client 后 server 报 `stream 1 truncated: 20664/100000` 退出。
- **强主证（晨窗，10-14 07:55–08:05）**：us-209→bjlh neko N=4 468MB——两轮全 `all_confirmed=true`（400000 records，4×SHA confirm），**247.3 / 311.4 Mbps 真值位率**（12.0–15.2s 完成）；同窗 iperf3 N=4 参照 314 Mbps（R2 达 98.8%）。NIC 计数器独立验证：8s 窗口 eth0 实收 408.9MB = 408 Mbps。判定 PASS（≥150 ✓；≥75% 参照 ✓）。

### 单位勘误（随 D077 落库）

`goodput_bps` 字段自 D068 起公式即 bytes/elapsed（值=字节/秒），字段名误标 bps，TCP 三载体同病。本 D077 主证期以 NIC 计数器实证并改名 `goodput_Bps`（bulk.rs ×2 + bulk_udp.rs）。历史 TCP 锚数字勘误：15.22→121.8、16.59→132.7、17.87→143.0 Mbps（×8）；全部比值判定不变。UDP 历史档当时已 ×8 换算，不受影响。详见 limits/2026-10-13-international-matrix-redacted.md §3 勘误注。

### 时间窗发现（D076 附录）

US→CN 入向多流聚合晨开午关（10-13 10:55 = 199 → 12:45 = 1.47 → 10-14 07:53 = 314 Mbps，同命令同路径）——与 XJ 窗口性恢复同族。D076 per-connection 判读补窗口性标注：N=4≈200 是晨窗数字非全天候保证；入向吞吐结论须带时间戳。详见 limits 同文件 §3.3。

### 断言

- 分片确定性：双侧独立推导同一分片（单测 exact-cover + 两日 SHA 一致实战）。
- 判定域：US→CN 公网 TCP、腾讯北京目标类、晨窗时段（07:00–11:00 实测有效窗口待扩样）。

### 回滚

删 `--streams` 分支与 multi 函数即回滚单流（=现状默认路径，streams=1 不经过 multi 代码）。

<!-- D077-end -->

---

## 2026-12-21 — D078：会话保留历史有界化——确认前缀回收、已确认发送额度与事件环形缓冲（P1-1）

**Status: Accepted**

### 问题

生产就绪评审（`docs/reviews/independent-prod-readiness-review-01af251-20261221.md`
§5 P1-1）实测：socks 长连接（loopback，双向各 32 MiB，1 KiB 记录）下
`SessionRuntime` 的保留历史随累计字节线性增长，且连接在 2 GiB 处 `TotalLimit`
失败：

- `received: BTreeMap<(StreamId, u64), Vec<u8>>` 为每条收到的记录保留一份
  payload 副本，只在会话终止（cancel / close）时清空；
- `events: Vec<RuntimeEvent>` 每条记录追加 3–4 条事件，无上界（
  `docs/reviews/dev-i4-bnd-algorithmic-boundedness-20260921.md` 已把它标为
  D019 / maintainer gate，「no cap chosen」）；
- `total_bytes` 是生命周期累加器（`queue_send` 与 `receive` 都累加），
  socks 的 `limits()` 用 D068 测量例外值 2 GiB/连接（`SESSION_TOTAL_BYTES`），
  `MAX_CONNS = 16`。

设计提案：`docs/research/session-runtime-retention-proposal-20261221.md`
（选项 A + C2）。管理员 2026-12-21 授权本会话决策并实施本条。

### 决定

默认路径**不改**：不调用新 API 的调用方、`new` / `new_measurement` 构造与校验、
D068 的 64 MiB / 2 GiB 边界断言全部原样。新增一条显式的回收路径：

1. **`SessionRuntime::release_confirmed_prefix(stream, watermark, now_ms)
   -> Result<usize, RuntimeError>`**（接收侧确认前缀回收）
   - 调用方语义：已经向对端发出 DeliveryAck、覆盖到 `watermark` 的接收前缀。
   - 删除 `received` 中 `offset + len <= watermark` 的条目并返回回收字节数；
     回收的字节数从 `total_bytes` 扣除。
   - 记录 `released_receive[stream]` 为**连续回收前缀的末端**（实际被删条目的
     最大 `offset + len`，不是请求的 `watermark`；跨 watermark 的条目保留并继续
     精确比对）：该前缀内后来到达的重复记录仍按幂等重复接受（`DuplicateDedup`
     事件、`Ok(())`），不返回 `Protocol`。代价：已回收前缀不再保存 payload，
     **同 offset 不同内容的冲突在该前缀内不可检出**；未回收前缀的精确冲突检测
     不变。
   - `watermark > next_receive` → `Protocol`；不回退；重复调用幂等（返回 0）。
2. **`SessionRuntime::release_confirmed_send(stream, now_ms) -> Result<usize, RuntimeError>`**
   （发送侧已确认额度回收）
   - 把 `confirmed` 水位相对上次回收的增量从 `total_bytes` 扣除，幂等。
   - `delivery_ack` 本身语义不变（D068 断言原样）。
3. **事件环形缓冲**：`events` 改为固定容量 `EVENT_HISTORY_CAP = 4096` 的环形
   缓冲（满时丢最旧条目），`next_event` 序号继续单调递增，新增
   `events_dropped()` 计数；`events()` / `observable_events()` 接口不变。
   所有把 `events().count()` 当游标的调用点改按 `seq` 判定（`periodic`、
   `multistream` 客户端计数、`process_runner` / `reliable_udp_runtime` 测试）；
   `multistream` 客户端 JSON 追加 `events_dropped` 字段。
4. **socks 显式启用回收**：
   - `read_inbound`：发出 DeliveryAck 并 `pop_receive` 之后调用
     `release_confirmed_prefix(STREAM, inbound.offset + inbound.data.len(), now)`；
     已回收前缀的幂等重复（`DuplicateDedup`）重发 ack 后继续读下一帧，不调
     `pop_receive`；
   - `release()`：`delivery_ack` 成功后调用 `release_confirmed_send(STREAM, now)`。
   此后 `SESSION_TOTAL_BYTES`（2 GiB）是「未回收字节总闸」而不是「连接寿命上限」。

### 证据

- 实现提交：`c3018cc`（两个回收 API + `receive` 已回收前缀幂等重复 + 事件环形 +
  socks 接线 + 5 个单测）、`3000024`（审查跟进：multistream 客户端事件计数改 seq
  游标增量并在 JSON 追加 `events_dropped`、`release_confirmed_prefix` 水位改为
  实际删除前缀末端、socks `read_inbound` 对 `DuplicateDedup` 重发 ack 后继续读
  下一帧、`debug_assert` 不变量）；随后一个 docs 提交回填本条证据并补多流重复
  断言。
- **门禁**：feimo 上 `3000024` 的 `scripts/check.sh` rc=0（52 suite，872 passed，
  0 failed；含 fmt / clippy `-D warnings` / 策略脚本）。
- **正控实测**（`3000024` release 二进制，loopback `socks-server`/`socks-client`，
  `NEKO_MEASUREMENT=1`，1 KiB 记录，双向各 2 GiB / 合计 4096 MiB）：
  - 200.65 s 完成（20.41 MiB/s 合计）；t≈101 s 时合计 2047.09 MiB **越过 2 GiB
    总闸**，无 `TotalLimit`、无报错；
  - VmRSS 每 5 s 采样（797 个传输中采样点）斜率 **srv 0.0 KB/MiB、cli 0.0
    KB/MiB**：srv 3148 → 3356（101 s）→ 3460 KB（末次），cli 3192 → 3420 →
    3528 KB；fd 恒 10（收尾 4）；
  - `pump_summary`（两端 `elapsed_ms=200526`）：`records_admitted=2098746
    records_retired=2098746 max_in_flight=6 app_up_bytes=app_down_bytes=2147483648
    half_close_events=2 backpressure_events=1444070`。
- **负控**（main `53f9f6e` 同 harness，双向各 256 MiB / 合计 512 MiB，1 s 采样）：
  RSS 随总流量线性增长（srv 589.9 / cli 589.1 KB per MiB：127 MiB 时 82 MB，
  257 MiB 时 163 MB，498 MiB 时 315 MB），会话终止后回落 ~3.6 MB——复现评审
  §5 P1-1 的现象。
- **独立审查**（reviewer）：APPROVED，无 blocker；第一轮 1 P1（multistream 计数
  截断）+ 2 P2（跨界 watermark、socks 重复路径）在 `3000024` 闭环，复审通过。
- **独立验证**（艾尔黛拉）：门禁 rc=0、正控/负控实测如上述、文档一致性抽查通过。

### 回滚

删去两个回收 API、`released_receive` / `released_send` 状态与事件环形即可回到
2026-12-21 前的行为；默认路径不经过这些代码。

## 2026-12-22 — D079：reliable-UDP 初始阶段 PTO 重传、服务端乱序 typed 拒绝与保留预认证额度耗尽的有界拒绝（W7 r1 缺陷）

**Status: Accepted**

### 问题

`docs/bench/evidence-gaps-20261222.md` §1.1（W7 r1，main `e3b3dec`）的实测：
`failover --reliable-udp --count 64 --bytes 1170`（无 `--automatic-health-failover`）
在公网一次乱序下，client 10.12 s rc=2
`UDP delivery acknowledgement failed: "UDP delivery acknowledgement timeout"`，
server 25 s `failover timeout`。server 确实收到了两条数据报（没丢），但只 ack 了
offset 0。三条机制：

1. 客户端初始两条可靠记录（record 0/record 1）各 `on_packet_sent` + `send_to`
   一次，随后 `while !outstanding.is_empty()` 等待循环没有 PTO 重传：`due_pto_probe`
   唯一调用点在 `--automatic-health-failover` 的 post-return 块里。
2. 服务端对 `SessionRuntime::receive` 返回 `Protocol`（不连续 offset，即乱序）的
   record 整段跳过：不 `on_packet_received`、不发 packet ACK / DeliveryAck，也没有
   任何诊断，日志无法区分「被拒」和「没收到」。
3. 该流已经过 Noise 认证并做了同 peer 校验，但 retains 的预认证 ticket 只有 4 个
   输入包的额度（同一 ticket 的 hello + Noise-first 已占 2 个），且只有「第一条被
   Session 接受的 record」才释放它；`charge_input` 失败直接 `fail` 整个 server
   进程。加上客户端 PTO 后，一次乱序后的重传就足以把额度打满 → 比原来更糟。
   最后这一点在 `e3b3dec` 上本身就是缺陷：任何已认证的 peer 只要在第 5 个
   post-auth 数据报之前还没被接受过 record（乱序或重复即可），就能让 failover
   server exit 2。所以 B2 不是可选加固，而是本次修复的必要部分。

### 决定

1. **客户端初始阶段 PTO**（`crates/neko-cli/src/main.rs` `failover_client`）

   - `while !outstanding.is_empty()` 的阻塞接收 deadline clamp 到
     `min(application_deadline, recovery_epoch + next_pto_deadline_us(1_000, 0))`
     （与 post-return owner 同一只读查询形状）。`recv_udp_delivery_ack` 内部
     `if now >= deadline` 仍是唯一超时出口，100 ms tick 语义不变。
   - clamp 先于 application deadline 到期时，调用方以 `Instant::now() <
     application_deadline` 判定这是 PTO 唤醒（不是终态超时）：`now_us` 用
     `recovery_epoch.elapsed().as_micros()`（与首次发送同钟）；`due_pto_probe`
     触发后逐帧重新 `seal_unreliable` 取新 PN、`admit_retransmit`（按 re-sealed
     线缆长度过 `can_send`）、`send_to` 失败则 `abandon_retransmit` 且不 emit 正
     证据，成功 emit `r9_udp_pto_fired` / `r9_udp_retransmit_sent`
     （`original_packet_number` = 首发送 PN，`packet_number` = 新 PN，`frame` =
     record offset）。
   - 探针帧只在 `outstanding` 里按 `r.offset == frame.0 && r.data.len() ==
     plaintext.len()` 绑定 record；找不到（已被 DeliveryAck 消费）就跳过，不按位置
     猜、不 unwrap。
   - guard 选「无条件」：`--reliable-udp` 下 rt Some 即生效，不要求
     `--automatic-health-failover`。理由：初始两条记录的 Recovery 归属与 AHF 无关；
     AHF 下保住 UDP 也避免把一次乱序误判成 UDP 健康失败。AHF 的降级分支（
     `r9_udp_ack_deadline_elapsed` + `unacked_retained_records` 排序）、
     `phase_budget` / `replay_deadline` 全部未改；无丢包路径不产生额外发送（carrier
     ACK 归零 in_flight 后 clamp 回到 application deadline）。
   - 已知界（如实记录，别宣称 PTO 救回所有丢包）：`pto_probe()` 在
     `PERSISTENT_CONGESTION_PTO_THRESHOLD = 3` 时把 Reno 窗口塌缩到 2×MSS = 2400。
     1170 B 载荷（1250 B 线缆包）下，2 份副本在飞时 `can_send(1250)` 即拒绝新的
     重传副本（实测最多 2 次 `r9_udp_retransmit_sent`）；`r9_udp_pto_fired` 仍按
     `pto_count` 指数退避继续触发（它推进退避，停掉会让 deadline 停在过去），直到
     application deadline 成为更早的界 → 普通有界失败 rc=2。小载荷（如 16 B /
     96 B 线缆包）下 2×MSS 仍能准入，重传次数由退避与 duration 决定。

2. **服务端乱序 typed 拒绝**（`failover_server`）

   - `SessionRuntime::receive` 返回 Err 时 emit 一条
     `udp_record_rejected`：`stream` / `offset` / `len` / `expected` /
     `reason`。`expected` 是新增只读访问器 `SessionRuntime::next_receive(stream)`
     给出的下一个连续 offset；`reason` 区分 `Protocol`（乱序/不连续）与其他 Err。
   - 被拒的数据报仍然不 `on_packet_received`、不发 packet ACK / DeliveryAck；
     Ok 分支的既有诊断（`udp_datagram_received`、`udp_retained_input_charged` 等）
     与语义未动；非 `--reliable-udp` 路径行为不变。

3. **保留预认证额度耗尽 = 有界拒绝（reviewer B2 选 (b)）**

   - `charge_input(admission, n, 4096)` 失败时：释放该 retained owner
     （`handshake_admission.take()` + `preauth.release`）、清 `handshake_cache`
     （与第一条被接受 Data 的清理完全相同；否则之后的 cached-Noise 重试会走
     `unwrap_or_else(fail)` 再次杀进程）、emit
     `udp_preauth_input_budget_exhausted`、`continue`（丢弃本数据报）。
     该释放走的是既有路径：`preauth.release` 在 `usage.states == 0` 时
     `sources.remove` 会带走该 source 的累计计数（`input_bytes` /
     `input_packets` / `work_units` / `response_*`）——与「第一条被接受 Data」
     触发的既有 release 完全相同，不是新面；本分支没有新增、重置或退还任何额度。
   - 不选 (a) 扩额度：那要新增/修改安全 policy 数值（`PreauthLimits::default()`
     是全局共用），超出本修复边界。
   - 不做任何 `rollback_input` / 退款：同一已认证 datagram 可重放，退款会制造白嫖
     或重置预算的路径，直接击穿 RSEC-001。
   - 为什么最小且不可滥用：该分支在 `if let Some((ref mut ss, peer)) = secure`
     内，是已通过 Noise 认证且同 peer 校验的对端。真正预认证流量（hello、Noise
     first、重复 Noise、任何 garbage）仍在同一 ticket 的 4 包额度内计费、且失败
     即 terminal（`reject_state`）——额度上限与 fail-closed 性质不变。这里只是把
     「已认证流量的额度耗尽」由「杀进程」改为「拒绝本包 + 释放 owner」。释放后的
     后续数据报与「第一条被接受 Data 之后」处于同一状态（不计费、直接
     `open_unreliable`），这不是新能力：这类对端本来发一条按序 Data 就能让 owner
     释放。
   - 代价：额度耗尽那一刻的那一条数据报被丢弃，客户端靠下一次 PTO 重传恢复（至多
     多等一个 PTO 退避窗口）。

### 证据

- 提交：`f78222e`（客户端初始阶段 PTO、服务端 typed 拒绝与 B2 (b)、
  `SessionRuntime::next_receive`、2 个 loopback relay 进程测试）、`b7806d5`（本条
  条目 + `docs/status.md` RSEC-001 事实补充）、`9c05fc4`（默认路径无新事件回归 +
  USAGE），`b64e368`（reviewer 跟进：B2 正控测试、relay 按密封长度判定 record +
  `finish_server_with_stderr`、reorder/loss/no-loss 测试收口、USAGE 措辞）。
- **负控**（`e3b3dec` 源码 + 同一最终测试代码，feimo）：
  - `reliable_udp_initial_record_reorder_recovers_via_initial_pto` FAIL —— client
    rc=2 `UDP delivery acknowledgement failed: "UDP delivery acknowledgement timeout"`；
  - `reliable_udp_initial_record_loss_stays_bounded_failure` FAIL —— 初始阶段 0 次
    `r9_udp_pto_fired`；
  - `reliable_udp_initial_record_reorder_over_preauth_budget_stays_alive` FAIL ——
    server exit 2，stderr `neko: pre-auth retained-owner input rejected`。
- **正控**（`b64e368`，feimo）：三个新测试 PASS，双方 rc 0。
  - reorder：server 恰好一条 `udp_record_rejected`（`offset`:1170、`expected`:0、
    `reason`:`Protocol`）；该数据报无 packet ACK / DeliveryAck
    （`udp_packet_ack_sent` 与 `udp_delivery_ack_sent` 各 3 条，对应 offset 0、
    重传的 1170、未跟踪的 2340）；client `r9_udp_pto_fired` +
    `r9_udp_retransmit_sent`（`frame`:1170、新 PN），`confirmed_records:3` /
    0 duplicate / 0 lost。
  - loss（A4）：client 在 `--duration` 处 rc=2（elapsed ≥ 3 s），
    `r9_udp_pto_fired` ≥ 3；`r9_udp_retransmit_sent` **恰好 2** 条（PTO 1、2 各重发
    一次 frame 1170，PN 2/3；PTO 3 把 cwnd 塌缩到 2400 后 `can_send(1250)` 拒绝）。
  - budget（B2）：server `udp_retained_input_charged` ×2 → `udp_record_rejected`
    （offset 1170）→ `udp_preauth_input_budget_exhausted
    {"ciphertext_bytes":1250,"released":true}`（第 5 个 post-auth 包，即 record 0
    被丢弃）→ 之后每条被接受 record 一条 packet ACK + DeliveryAck（seq 0/1/2）→
    `tcp_delivery_ack_sent offset:2340` → `failover_server_ok session=7001 records=3
    application_bytes_total=3510`；client `r9_udp_pto_fired
    {"deadline_us":1000034,"fired_at_us":1006396,"pto_count":1}` →
    `r9_udp_retransmit_sent {"packet_number":2,"original_packet_number":0,"frame":0}`
    与 `{"packet_number":3,"original_packet_number":1,"frame":1170}` →
    `failover_accounting confirmed_records:3` / 0 duplicate。转发的重复 record 1 是
    同一 AEAD 序号，`open_unreliable` 在解码前由 replay window 拒掉（作为第 4 个
    输入包计费，但不产生 `udp_record_rejected`）。
  - no-loss（A5）：`reliable_udp_failover_settles_packet_acks_to_zero_in_flight`
    断言无 `r9_udp_pto_fired` / `r9_udp_retransmit_sent`（连续 3 次通过）。
  - 稳定性：三个新测试各连续 3 轮全绿（每轮合计 ~19.3 s）。
- 正控原始诊断（reorder，feimo）：server `udp_retained_input_charged` ×2 →
  `udp_record_rejected {"stream":1,"offset":1170,"len":1170,"expected":0,"reason":"Protocol"}`
  → `udp_delivery_ack_sent seq:0`（offset 0 先被确认）→ `seq:1`（重传副本）→
  `tcp_delivery_ack_sent offset:2340`；client `r9_udp_pto_fired
  {"deadline_us":6110,"fired_at_us":7523,"pto_count":1}` → `r9_udp_retransmit_sent
  {"packet_number":2,"original_packet_number":1,"frame":1170}` →
  `failover_accounting confirmed_records:3` / 0 duplicate。
- 测试内 loopback UDP relay（无生产 seam）：按**密封长度**（`--bytes 1170` ⇒ 1250 B）
  识别 record 数据报，按 record 序号交换 / 重复 / 丢弃；握手数据报（hello、Noise
  first、慢机重试）不参与编号。
- **门禁**（feimo，`b64e368` 树，`PYTHONDONTWRITEBYTECODE=1 bash scripts/check.sh`）：
  **rc=0**，52 suite / 876 passed / 0 failed（含 fmt、clippy `-D warnings`、preauth
  responder inventory 10 surfaces / 8 admission sites、治理与证据脚本）。随后只有一
  个纯 docs 提交回填这条记录与上述证据，并在该树上复跑 docs 校验脚本。
- 未改任何既有断言：`cargo test -p neko-cli --test probe reliable_udp` **26/26**
  （过滤口径：20 个既有 `reliable_udp_*` + 2 个 `lab_reliable_udp_*` + 3 个新增
  `reliable_udp_initial_*` + 1 个 `default_failover_path_emits_no_reliable_udp_events`）；
  `neko-cli --test preauth_rejection` 4/4，`neko-cli --bin` 123/123，
  `neko-session` 96/96，clippy `-D warnings` 干净。既有测试零删改：本分支对
  `probe.rs` 相对 `e3b3dec` 只有新增行（824 added / 0 deleted）。
- `USAGE` 契约：`--reliable-udp` 下 server `--duration` 必须晚于 client 结束——
  non-AHF（不含 `--migration-back`）> client duration + replay ~80 ms/每条剩余记录
  + 握手；带 `--automatic-health-failover` ≥ 2×client + ~3–4 s；默认对称 duration
  下服务端先到期。`--migration-back`（AHF）下 settle 初始 `drained_after_zero` 为
  true、in_flight 归零即退，不等满 deadline，是「任何 count 都失败」的反例。

### 回滚

删去客户端初始循环的 clamp + PTO 臂、服务端 `rejected_reason` /
`udp_record_rejected` 与额度耗尽释放分支即可回到 `e3b3dec` 行为；非
`--reliable-udp` 路径不经过这些代码。

## 2026-12-23 — D080：v1 规范冻结（候选）——规范面、冻结点与不涵盖的东西

**Status: Accepted（候选冻结；授权来源 = maintainer 2026-12-22「我全部给你授权 …
下一个目标就是发布」）**

**这是什么。** 把 `docs/specs/nekomusume-session-v0.md` 的「暂定」升级为
`docs/specs/nekomusume-v1.md` 的 **v1 冻结候选**：逐条标 **[N]**（normative，
冻结）/ **[I]**（informative）/ **[NC]**（v1 不承诺），并给出冻结点、冻结范围与
差异台账（`docs/specs/v1-freeze-gaps.md`）。冻结 = v1 的字节文法与语义**不再改**；
任何 **[N]** 条款的改动需要新的编号决定 + 新版本（v1.1…）。

**这不是什么（诚实边界）。** 这是内部冻结 + 内部 reviewer 复核，**不是外部安全审计、
不是安全批准、不是发布决定、不是生产就绪、不是可达性/性能结论**，也不声称与任何
旧冻结版本互通（不存在旧冻结版本）。`docs/status.md` 的 N0 向量
（`RELEASE_CANDIDATE=false` / `PRODUCTION_READY=false` / `FREEZE=false` /
`RELEASED=false`）与 `reachability`、`production` 两行的 `blocked` **一律不变**；
唯一的语料级 `freeze=true` 仍是 42 条 canonical vector corpus（`canonical-vectors-v1.md`）。

**冻结点。** 源码树 `a52986c`（已合并 D079 的 `fix/reliable-udp-initial-reorder`）
+ 添加 `docs/specs/nekomusume-v1.md` 的提交。

**冻结的规范面（v1 `[N]` 条款，详见 v1 文档）**：

- 外层 NK record（`NK || 0x00 || type || flags=0 || u32be len || payload ≤4096`）、
  `varint`（canonical LEB128）、Frame list 语法（type 低位 ignorable、0xf0..=0xff
  reserved、64 frame ×1024 B，含 `Datagram` 0x0c）。
- N1 版本协商（`N1` hello/response、≤16 版本、最高共同版本、binding transcript
  字节）。
- Noise `Noise_IK_25519_ChaChaPoly_SHA256`、prologue 构成与 binding 嵌入、
  26 字节 `RecordContext`、record 封套
  `sequence:u64be || AEAD(context || plaintext)`、replay window 64、
  `key_phase` 0→1 单次更新、unreliable datagram 1200/1250、batch ≤64 /
  `MAX_BATCH_PLAINTEXT = 65535−26`、`seal_large ≤28672`。
- `ProcessMessage` 字节文法（`NK || 0x01 || kind 1..7`，各 kind 精确长度）——
  **这是活路径实际使用的应用文法**；Frame list 语法「已定义但当前无活路径使用」。
- Session 语义（stream/offset、delivery evidence、epoch 单调、RuntimeLimits 默认与
  硬上限、D078 保留有界性 `EVENT_HISTORY_CAP=4096`）。
- Carrier：UDP 数据报（一字报一 record，**packet number = 封套前 8 字节 sequence**，
  活路径不加额外 header）、reliable-UDP 恢复（ACK payload 字节文法、threshold 3 /
  9/8、PTO 公式、Reno 10/2 MSS、4096/65536 等状态上限）、TCP 4 字节 BE 长度帧、
  failover/readiness（3 次 probe、1 s/3 s 界）、migration-back 非自动、resume
  binding、endpoint-rebind、multistream、预认证额度（8192 B/4 包/2048 B/4 响应包
  及 process 级默认值）。PLPMTUD 的 probe 文法与 MTU 常量（`PLPMTUD_MAX_MTU=1500`、
  1422/1402）按 2026-12-23 范围决定列为 opt-in research、不是 v1 绑定面；其「未认证
  ICMP 不作 trust 输入」仍是 `[N]`。
- 错误与拒绝语义（统一 `SessionRejected`、拒绝非变更、超限先于 open/replay、
  3 次 malformed 后 fail-closed）。

**不涵盖（v1 `[NC]` / §12）**：ICMP/raw-IP/GRE/ESP/SCTP/DCCP carrier（见 D081 与
`docs/notes/icmp-carrier-feasibility-20261223.md`）、流量拟态、FEC 启用、并发多路径、
0-RTT、UDP carrier proxy 入口与任何超出研究级 socks 入口的 proxy/tunnel 形态、NAT
穿透/发现、**failover 路径的 NAT 映射变更/endpoint promotion**（只在 experimental 的
`endpoint-rebind` 命令里实现，是 v1 之后 roadmap item）、key rotation 超过一次
phase、持久化与重启恢复、性能/公平性/Hysteria2 比较、特权端口与端口 hopping、与旧
冻结版本互通、research-only 命令（`lab`、`bulk-*`、`scheduler-fairness`、`workload`、
`key-update`、`NEKO_MEASUREMENT=1` 放宽）与 PLPMTUD 作为绑定面。任何「安全审计通过」
「生产就绪」的措辞都不由本决定产生。

**2026-12-23 范围决定（maintainer 授权、协调会话拍板）。** 管理员 2026-12-23
「V1 我也不知道，你们自己安排吧」→ 由 69247 拍板并写进 v1 §1.7–§1.9、§2.5、
§9.6.2、§9.8、§9.12、§10、§12：

- **进 v1 正式面**：failover 传输核心（UDP 主 / TCP 备、warm/cold 切换、Session
  resume、`--reliable-udp` 显式 opt-in）、periodic（TCP 长会话）、**IPv4 + IPv6**、
  endpoint-rebind（**experimental 标签保留**）、multistream（experimental 标签保留）、
  socks 入口（**research-scope entry** 标签）、以及按现状候选值作为 v1 默认的限额
  （1170 / 30 s / 600 s 等）。
- **留 research、不进 v1 绑定面**：`lab`、`bulk-*`、`NEKO_MEASUREMENT=1` 放宽、
  `scheduler-fairness` / `workload` / `key-update` fixtures、PLPMTUD（opt-in 可留）。
- **明确 disabled / 不进 v1**：并发多路径、ICMP carrier 作为 v1 默认能力（memo）。
- **"存活" 定位（maintainer 2026-12-23「这个东西讲的就是存活，所以我才把 ICMP 加进去，
  只要能活着，那就真的能传输」）**：存活是 Nekomusume 的核心目标 → 多 carrier 是这条
  路的必然（UDP 主 / TCP 备 / ICMP 最后手段）；v1 的「存活」= 同一会话跨 UDP↔TCP
  存活（已实现、已实测，v1 §1.11、§1.8）。**ICMP 是 Tier-1「最后手段」carrier，列入
  v1 之后的 roadmap（opt-in、实验级、显式 flag、默认关闭，不占 v1 发布阻断项）**；
  ICMP 若做也走同一套认证（D067「未认证 ICMP 不作 trust 输入」仍成立，见 memo）。
  **failover 路径的 endpoint promotion 同为 v1 之后 roadmap**（§1.11、§9.6.2）。
- **网络不改（maintainer「别把我网络关了就行」）**：v1 只做自己的 socket 绑定与显式
  入站放行/端口转发；**不修改使用者的生产网络配置**（不碰路由/DNS/DHCP/NAT 规则/
  firewall/qdisc），不做透明代理，不劫持全局流量；Nekomusume 是使用者主动连出去
  + 自己开一个 listener，不是接管整机网络（v1 §1.10、D081）。
- **差异化只有一条**：会话级跨传输存活（UDP↔TCP 切换）。**NAT 映射变更目前在 failover
  路径没有接上**（只有 experimental 的 `endpoint-rebind` 命令有）——v1 §1.8 与
  §9.6.2 如实写「failover 路径的 endpoint promotion 是 v1 之后 roadmap item」，
  endpoint-rebind 的脚本证据**不**写成 failover 的 NAT 能力。

**既有 spec 文本的处理。** `docs/spec/m0-wire-format.md`、`m2-*.md`、`m3-*.md`、
`m4-*.md`、`m5-release-readiness-gate.md`、`docs/specs/nekomusume-session-v0.md`
**正文不改**（是历史证据）；本文件与 v1 `[N]` 冲突时以 v1 为准，逐条对照写在 v1 §14
与 `docs/specs/v1-freeze-gaps.md`。`m5` gate 的 `Status: blocked` 未动。

**canonical vectors。** 冻结**引用**现有 42 条 / 10 域语料
（`fixtures/canonical-vectors.v1.json`，`corpus_sha256=f12030c5…`，内容寻址）——
**不改任何一行**（改一行就是新身份）。覆盖情况与缺口见 gaps §7：`ack` /
`reliable_udp` / `datagram` / `key_update` / `carrier_transition` 五个域目前是
`state_only`（无字节向量），wire ACK payload、packet header、`ProcessMessage`
7 kinds、negotiation binding 的字节向量作为**独立 v2 候选向量集**提议，不并入
v1 corpus。

**证据。** 本决定只改文档：`docs/specs/nekomusume-v1.md`（新增）、
`docs/specs/v1-freeze-gaps.md`（新增）、`docs/notes/icmp-carrier-feasibility-20261223.md`
（新增）、`docs/decisions.md`（D080/D081）、`docs/status.md`（仅加「提议」段，不改表）。
`docs/specs/v1-freeze-gaps.md` 的差异逐条对照 `crates/neko-wire`、`neko-session`、
`neko-crypto`、`neko-reliable`、`neko-carrier`、`neko-cli` 源码。

**门禁（docs-only，无 `crates/` 改动）。** 本分支不触碰任何 `.rs` / `Cargo.*` /
`fixtures/`：`git diff a52986c..HEAD --stat` 只有 5 个文档文件；`a52986c`（PR #26）
的 cargo 门禁仍是对应代码树的有效门禁，未重跑（feimo 上与另一 lane 并行，不并发跑
cargo test）。文档校验在 feimo 上逐条执行并全部通过（`check-governance-status.sh`、
`check-era4-closure.py`、`check-evidence-manifests.py`、
`check-preauth-responder-inventory.py`、`check-status-evidence.sh`、
`check-status-coverage.sh`、`check-shell-syntax.sh`、`check-observability-contract.sh`、
`check-markdown-links.sh`、`check-release-boundaries.sh`、
`check-era4-protocol-release.sh`、`check-era3-capabilities.sh`、`check-plan-sync.sh`、
`check-decision-index.sh`（79 条）、`validate-canonical-vectors.py`（42 条 / 10 域 /
freeze=true）、`generate-canonical-review.py --check`）。

**回滚。** 删除新增的三份文档与 D080/D081 两条记录、撤回 `status.md` 的提议段即可
回到 `a52986c` 的文档状态；无代码依赖，无行为变化。

## 2026-12-23 — D081：v1 端口与封装决定（原生 UDP/TCP 专属端口，不套协议）

**Status: Accepted**

**封装：不套协议。** Nekomusume v1 直接跑在自己的 UDP / TCP 端口上：加密 record 就是
UDP 数据报载荷或 TCP 长度帧载荷（v1 §2.1）。v1 不把流量放进 TLS / QUIC / HTTP/1.1 /
HTTP/2 / HTTP/3 / WebSocket，也不封装在别的协议（GRE / ESP / IP-in-IP / 第三方隧道）里。
这条是规范面要求（v1 §2.1 **[N]**），不是未来计划。

**网络不改（v1 安全承诺 / 非行为）。** 实验只增加显式的入站端口转发/放行（针对它自己的
listener），**不修改使用者的生产网络配置**：不碰路由、DNS、DHCP、NAT 规则、firewall 或
qdisc，不做透明代理，不劫持全局流量（v1 §1.10 **[N]**）。Nekomusume 是用它的人主动连
出去 + 自己开一个 listener，不是接管整机网络。管理员原话「别把我网络关了就行」
（2026-12-23）。如果某实验需要更多，那就在 v1 范围之外。

**端口计划（要求：别协议套协议 + 顺延端口开单独的）。**

- **保留 v1 默认端口对**：`--udp-port 40081`、`--tcp-port 40080`（与当前实现默认一致，
  不发明新数字）。
- **放开为任意非特权端口**：`--udp-port` / `--tcp-port` 接受 `1024..=65535`；
  `<1024`（特权端口）需每次显式授权（`docs/standing-vps-lab-authorization.md` §5 已有
  该条），v1 默认不允许。两端的端口由带外约定，v1 规范本身不约束端口号。
- **现状限制**：`40080..=40100` 是研究期硬编码，位于 `crates/neko-cli/src/main.rs`
  的 5 处校验（`553-554` 端口范围与 `MAX_PORT`、`1965` failover、`3615` client、
  `5509` probe）与 capabilities 报告的 3 处（`123`、`169`、`178`）；默认值在
  `1959-1962`、`3609-3612`、`5506`、`5895`。`docs/spec/m5-release-readiness-gate.md`
  与 `docs/status.md` 的 cli 行也写着 40080–40100。
- **本分支不改代码**（docs only）。实现改动另开一个 fix 分支/PR：把 5 处校验改为
  「非特权端口即可」，capabilities 的 `port_min/port_max` 改为 `1024/65535`，
  同步更新 `m5` 句与 `status.md` cli 行的「1-1200 bytes / 1-30s duration」口径
  （见 gaps D1 #33/#34/#36）；测试需覆盖：非特权高位端口可用、`<1024` 拒绝、
  默认端口不变、研究范围 40080–40100 仍可用。
- **顺延端口 / 多端口并行（仅设计提议，不实现）**：需要多端口时，从同一默认对顺延
  （例如一对 `(udp, tcp)` 保持相差 1），由调用方显式选一对端口并在两端同时配置；
  v1 不定义自动端口探测、端口 hopping 或多端口负载均衡（v1 §12 **[NC]**）。

**ICMP：不作为 v1 默认 carrier，列入 v1 之后 roadmap（Tier-1 最后手段、opt-in、默认
关闭）。** 定位（maintainer 2026-12-23）：存活是核心目标 → 多 carrier 是必然（UDP 主 /
TCP 备 / ICMP 最后手段）；v1 的「存活」= 同一会话跨 UDP↔TCP（已实现、已实测）。可行性、
权限（CAP_NET_RAW / `ping_group_range`）、限速/丢弃、middlebox、MTU、被当隧道盯上的
风险与最小 spike 方案见 `docs/notes/icmp-carrier-feasibility-20261223.md`；不占 v1 发布
阻断项；D067「未认证 ICMP 不作 trust 输入」继续有效——ICMP 若做也走同一套认证。

**回滚。** 本决定本身不改代码与端口行为；回滚 = 删除本条与 v1 §2.3 的端口段落。

## 2026-12-23 — D082：UDP 预认证按 carrier 档案 + 有界握手重试 + reliable-UDP 丢包结算（F1/F2/F3）

**Status: Accepted（实现见 `fix/reliable-udp-loss-settlement`）**

**问题（G11 / G5 探针，base `3ed0d94`）。** reliable-UDP failover 在自然网络
条件下失败，失败点是**协议参数 / 重试节奏**与客户端 Noise 接收的**帧校验缺失**，
不涉及 wire 或会话语义：

1. **延迟**：客户端握手每 100 ms 重发一次（每 phase 至多 20 次），单程 100–200 ms
   路径上每个 flight 被收费 2–3 次；对端 UDP 预认证票据每票只有 4 个输入包
   （hello + Noise-first 就占 2 个），握手期第 5 个输入包 `charge_input` 失败 →
   ticket 立即终止、`secure`/`handshake_cache`/guard 一起清空；客户端仍可能收到
   在途的 Noise response 并本地完成握手，但随后的 Data 既无 ACK 也无重试，最终
   `UDP delivery acknowledgement timeout`。同一条 4 输入票还带 1000 ms idle：
   一次重传间隔（450 ms）内的两次连续丢失就足以让 ticket 过期
   （`udp_preprogress_expired`）。
2. **丢包**：20% 双向丢包（seed 11/5 等）在握手期即把 4 输入票耗尽，客户端以
   `UDP Noise timeout` 失败。
3. **结算**：初始循环把两条 reliable-owned record 的逻辑 `DeliveryAck` 收齐后
   退出；settlement 循环的阻塞接收 deadline 直接等于 `settle_deadline`
   （`application_deadline`）。服务端 `Carrier packet ACK` 丢失一个 / 一次 ⇒
   `rt.in_flight() > 0` 一直等到 deadline 才醒，结果落成
   `r9_udp_settlement_incomplete` 并 `fail` —— 即使在
   `--automatic-health-failover` 下也不交给 health/failover。
4. **客户端 Noise 接收循环不校验帧（delay50 形态）**：`3ed0d94` 的
   `failover_client` 与 `fresh_udp_handshake_recovery` 在 Noise 阶段对
   `recv_from` 只判 `peer == target`，把**收到的第一个数据报**直接当作 Noise
   response 交给 `InitiatorHandshake::finish(self)` —— `finish` 消费 `self`，
   失败不可重试。抖动下迟到的重发协商 selection（服务端对重复 hello 回的字节
   就是缓存的同一 selection）在 Noise 阶段到达时被当成 Noise response →
   `finish` 失败 → 直接 `fail("UDP authentication failed")`，真正的 Noise
   response 随后到达时已无 initiator 状态可用（见 `udp_client_handshake` 的
   文档注释，main.rs:3736-3754）。

**决定（三条；不改 wire/协议/`RuntimeLimits`/`delivery_ack` 语义；
**TCP 面**与进程级 / 默认限额不变，**UDP 面**按 carrier 档案 —— 全部 3 个
UDP admission site：`server --transport udp`、`failover-server`、
`endpoint-rebind-server`）。**

### F1：有界 UDP 客户端握手 + UDP 预认证档案

- **客户端**：`failover_client` 与 `fresh_udp_handshake_recovery` 共用一个
  `udp_client_handshake` helper：**450 ms 常数重发**（不递增），整次握手（协商 +
  Noise 两阶段，从第一份 hello 发送前起算）共用 **4000 ms deadline**；
  `fresh_udp_handshake_recovery` 把调用方预算的剩余部分纳入 `min(now + 4000 ms,
  now + budget)`，短 `--duration` 不会被固定 4000 ms 顶穿。Noise 接收循环先过滤：
  与已接受协商响应字节相同的迟重发 selection 直接跳过；其它帧交给
  `InitiatorHandshake::try_finish`（snow 0.10 在 `read_message` 失败时恢复
  symmetric-state checkpoint，被拒帧不终结 initiator 状态），拒绝则忽略并继续
  等真响应（覆盖上面第 4 类：迟重发 selection 被跳过、其它非 Noise 帧被
  `try_finish` 拒绝后忽略），不再 `fail("UDP authentication failed")`。每次
  重发仍是一份正常的 hello / Noise-first 数据报；接收帧长按原 `fresh` 路径的
  上限筛（协商 `MAX_NEGOTIATION_FRAME`、Noise response 1024）。
- **服务端（按 carrier 的预认证档案）**：
  - `PreauthLimits::UDP_RETRY`：每票 `max_input_packets = 12`、
    `max_response_packets = 12`；字节天花板不变（输入 8192、响应 2048，3×
    放大不变）。`PreauthLimits::default()` 仍为 4/4（TCP 面）。
  - **作用域（per-carrier，不是 failover 专用）**：`admit_carrier(CarrierKind::Udp, …)`
    在 `preauth.rs` 统一套用 `PreauthCarrierProfile::UDP` + `UDP_RETRY`，所以
    全部 3 个 UDP admission site 生效 —— `server --transport udp`（main.rs:1033）、
    `failover-server`（:2452）、`endpoint-rebind-server`（:6011）。三个 UDP 面
    共用同一套有界握手/重发节奏，UDP 各面都受益；TCP 面（`server` /
    `periodic-server` / failover TCP accept）与进程级 / 默认限额不变。
  - `PreauthCarrierProfile::UDP`：`idle_timeout_ms = 2000`（4 × 450 ms = 1800 ms
    的连续丢失仍留在 idle 窗内）、`max_lifetime_ms = 5000`（不变）、
    `response_packets_per_source = 12`。档案落在 5 个 site：`live()` 的
    idle/lifetime、`charge_response_checked` 的 idle/lifetime、同函数的
    per-source 响应包数（`charge_response_checked`，crates/neko-crypto/src/lib.rs:2717 一带）、
    `expire_states` 的 idle/lifetime，以及 `admit_state_with_profile` 的默认
    （无档案 `admit_state` 仍 1000 ms idle）。档案校验：
    `0 < profile.idle ≤ profile.max_lifetime ≤ ProcessPreauthLimits::max_lifetime_ms`，
    `1 ≤ response_packets_per_source ≤ max_response_packets_per_window`；
    越界 fail-closed。**进程级 per-source / window 上限共享且不变**。
  - `--test-udp-preauth-idle-ms <1..=5000>`：failover-server 的测试专用有界
    seam，只降 UDP 档案的 idle 窗（pending ticket 与 post-auth 的 retained
    ticket 是同一 `ProcessPreauthState`，一个覆盖同时管住两者）；省略即 2000 ms。
    既有两个 pre-progress 过期回归（1200 / 1500 ms 首 Data 延迟）显式传 1000，
    即把 D082 前的 1000 ms 边界变成显式、可重复的测试前提。
  - 重复判定（`datagram == pending_state.hello`、cached Noise 重发）保持在
    `charge_input` **之后**：字节相同的重放每次仍计 1 输入（被响应时再计 1 响应），
    只省分类/加密工作，不免费、不退费、不绕过预算。同源重放 12 次后第 13 个
    `charge_input` 被拒且票终态（unit：`udp_same_source_replay_is_charged_and_terminalized_after_twelve`）。
- **为什么是 12**：450 ms 重发 + 4000 ms 两阶段共享 deadline，逐毫秒模拟
  的最大 flight 数是 **10**（phase 1 1 个 + phase 2 9 个，或 2 + 8 等）；正常
  2 个数据报完成，丢 2×selection + 2×noise 的确定性回归是 3 hello + 3
  Noise-first = 6 个；12 覆盖它并留余量，且仍 ≤ 一票在 idle 窗内可收费的保守
  上界。不发明其它新上限：D082 的新数字只有 12、450/4000 ms、2000 ms idle
  （均为既有 4 包/1000 ms 边界的常数倍；字节上限与放大倍率一字不变）。

### F2：settlement 阶段接上 PTO

- `r9_udp_fire_pto` helper 统一「due PTO → `r9_udp_pto_fired`（`seq=0`、
  `deadline_us/fired_at_us/pto_count` 不变）→ 按 FrameId offset + payload 长度
  绑定记录 → 新鲜 PN 重新 seal → `admit_retransmit` → `send_to` → 成功后发
  `r9_udp_retransmit_sent`」。初始循环与 settlement 循环共用它（初始传入仍
  outstanding 的集合，settlement 时 `outstanding` 已空、传 `records`，由 probe
  的 FrameId + 长度唯一绑定）。
- settlement 的阻塞等待采用和初始循环相同的 PTO clamp：`wait_deadline =
  min(settle_deadline, epoch + next_pto_deadline_us)`；只有
  `Err("UDP delivery acknowledgement timeout") if now < settle_deadline` 进入
  PTO 分支，其他 `Err` 保持 `break`。`drained_after_zero`、`settle_deadline =
  application_deadline`、H-R9-034 final drain 均不动（in_flight == 0 时
  `next_pto_deadline_us` 为 `None`，clamp 自然回落 `settle_deadline`）。

### F3：AHF × reliable-UDP 结算未完成降级到 health/failover（仅 AHF）

- `r9_udp_settlement_incomplete` 照旧 emit。**非 AHF 仍 `fail`
  （fail-closed）**；仅 `--automatic-health-failover` 下不再 terminal：
  `records[0..2]` 中 `offset >= delivery.confirmed_watermark(StreamId(1))`
  且不在 `unacked_retained_records`（按 stream+offset 去重）者补入同一集合，
  再走既有 `track_uncertain` → warm/cold promotion → TCP replay 路径。
  在 settlement 点 `pending_acks` 被 M-R9-008 强制为空，`offset >= watermark`
  与 `confirmed_acks` 等价。H-R9-010 注释改写：保留集只按 uncertain 记账、绝不算
  settled，服务端 SessionRuntime 精确重复去重保证 UDP 已送达的 record 只计一次。
- 未改：health 窗口的 permitted-progress 只认 `records[1]` 的 DeliveryAck
  （F4，既有行为）；结算前 M-R9-008 不变量；`--automatic-health-failover` 之外的
  controlled-stop 路径。

**证据（feimo，`CARGO_TARGET_DIR=/media/tmzn/DATA5/neko-target`）。** 新增/改动的
回归见 `crates/neko-cli/tests/probe.rs`（`reliable_udp_handshake_survives_loopback_delay`
100+150 ms、`…_deterministic_response_drops` 丢 2×selection + 2×noise、`…_lossy_loopback`
20% 双向 × 3 seeds、`…_settlement_pto_recovers_lost_carrier_packet_acks` 丢 s2c 第
1/3 个 post-auth 帧、`…_incomplete_settlement_fails_over_under_ahf`；
`…_initial_record_reorder_over_preauth_budget_stays_alive` 改为第 12 个仍收、第
13 个才 `udp_preauth_input_budget_exhausted`；两个 pre-progress 过期回归显式
`--test-udp-preauth-idle-ms 1000`）与 `crates/neko-crypto/src/lib.rs` /
`crates/neko-cli/src/preauth.rs` 的单测（`PreauthLimits::UDP_RETRY` 12/12、
`PreauthCarrierProfile::UDP` 2000/5000/12、TCP 1000/4 对照、`try_finish` 垃圾
read → 真 msg2 Ok → transport 互通）。

负控（feimo，`3ed0d94` + 同一新测试代码）：`/home/tmzn/d082-neg.log`
（sha256 `07fc47b695e2eef4aef06e7376d140fc7e97de1b69d9d26105f0fdd876b43962`）——
delay / drop2 / ahf / ackdrop 4 条 FAIL、loss(seed 5) 当时选的三 seed 未覆盖；
`/home/tmzn/d082-neg2.log`（sha256 `95d6627e99cc07b9fd869019e74d2004babd90836cd23eb21b574edfe5bc81b6`）
—— 重挑 seed 后 seed 5 FAIL（3 个 hello 后 `UDP Noise timeout`），因此把它钉进
测试；`/home/tmzn/d082-tests.log`（sha256 `f5888276145b55c8348e6d6535fdfe4ea5454225609d6044f12d3b2849ede281`）
—— 中间失败记录：`8362029` 之前的 relay 把 20% 丢包施加到整个数据期，
seed 12 在数据期丢 `DeliveryAck` 后失败（初始循环在 Carrier packet ACK 已退掉
包后没有逻辑层的重传定时器，不是 F1 握手范围）；之后改为 handshake-only loss
（两条握手回包都转发过即停），seed 5/11/12 在修复分支上 3/3 稳定 PASS。同源
计费边界单测在 `3ed0d94` 上失败。

**不涵盖。** P1-1 的 `SessionRuntime` 历史有界化（D078，另一分支）；wire/协议
字段、`RuntimeLimits`、`delivery_ack` 语义不变；`pad` / ICMP / 其它 carrier 不变；
F4（health 窗口 permitted-progress 的 `records[1]` 认定）不动。

**回滚。** 三条相对独立：F2/F3 在 `main.rs` 客户端；F1 客户端在
`udp_client_handshake`、服务端在 `preauth.rs`/`neko-crypto` 的 profile 与
`PreauthLimits::UDP_RETRY`。撤回本分支（或分段 revert 对应 commit）即回到
`3ed0d94` 的 4 输入票 / 100 ms 重试 / 无 settlement PTO / 结算未完成必须 fail。

## 2026-12-23 — D083：v1 发布姿态（research/alpha；maintainer 授权委托 2026-12-23）

**Status: Accepted（授权来源 = maintainer 2026-12-23「V1 我也不知道，你们自己安排吧」
「我全部给你授权」「下一个目标就是发布」；由协调会话按授权起草并拍板）**

**这是什么。** 给 `docs/reviews/release-v1-gap-list-20261223.md` 的四个「待管理员决策」
（G4 外部独立安全审计、G8 发布默认限额、G9 发布物、G10 IPv6）以及 G7（HY2 对照）与
G5（72 h soak 授权）一个明确裁定：**v1 以 research / alpha 姿态发布**——发布的是
「内部冻结规范（D080）+ 内部 reviewer 自我挑战 + 自有主机实测 + 可复现 archive」，
**不是**外部审计通过、**不是**生产就绪、**不**宣称性能优越。本决定记录裁定本身；
实际执行发布（tag / 发布物 / `docs/status.md` flag 的最终修改）由后续 G13 收尾提交
完成，届时另附证据。

**这不是什么（诚实边界）。**

- 本仓库的所有评审——包括文件名带 `independent` 的——都是**内部自我挑战**，
  不能替代外部独立安全审计（`docs/reviews/independent-prod-readiness-review-01af251-20261221.md`
  首页即自述「本文件不构成独立安全评审」）。v1 不做外部审计（见 G4），因此 **v1 的
  密码学/协议实现只经过内部 review**；这是发布姿态的一部分，不是可以省略的脚注。
- **不改变** `docs/status.md` 的 N0 向量（`RELEASE_CANDIDATE=false`、
  `PRODUCTION_READY=false`、`FREEZE=false`、`RELEASED=false`、
  `IMPLEMENTATION_COMPLETE=true`、`CANONICAL_CORPUS_V1_FROZEN=true`）以及
  `reachability` / `production` 两行的 `blocked`；
  `docs/spec/m5-release-readiness-gate.md` 的 `Status: blocked` 不动。
  本决定只在 `docs/status.md` 的「提议」段加一段 D083 指针（不改表、不改 flag）。
- 不把 `docs/decisions.md` 的既有条目（D080 的冻结候选、D081 的端口/封装、D082 的
  reliable-UDP 自然丢包修复与 UDP pre-auth profile）改写；D082 与 D083 同批并存。
- 对「research/alpha 发布」不赋予任何「安全」「生产」含义：`implemented` 仍是
  「仓库有证据且被运行」，`candidate` 仍是「有可执行/可文档候选、语义未冻结或未批准」
  （`docs/status.md` 状态词汇表原文）。

**裁定来源。** 管理员 2026-12-23 口头授权（原话见上）→ 协调会话（Session 69247）
拍板 → 本条目与 `docs/bench/hy2-20261223.md`、
`docs/standing-vps-lab-authorization.md` §9 由 reviewer 会话（catgirl）按拍板起草。

---

### G4 — v1 不做外部独立安全审计（deferred 到 post-v1）

- **裁定**：外部独立安全审计**不是** v1 的发布前置条件；v1 **不做**外部审计。本仓库
  全部评审（`docs/release-security-review-packet.md` 自述「not an audit… not security
  approval」；独立评审文档首页的自述同上）都是内部自我挑战。
- **如实写**：任何人把「内部评审通过」当作「安全批准」都是误读；v1 的发布说明与
  README 不得暗示审计通过。**风险**：v1 的 `neko-crypto`（Noise IK、AEAD 封套、
  prologue/binding）、`neko-wire`、pre-auth 限额与 Session 语义只经过内部 review 与
  loopback/自有主机实测；没有第三方对实现做审计。
- **后续**：外部审计列入 **post-v1**（见 §不承诺），若做，其结论与否决权不被本决定
  预先限定；届时另行记录。

### G8 — v1 发布默认限额 = 现状候选值；D019 保留策略仍 blocked

- **裁定**：v1 的**发布默认限额 = 当前候选值**，不新增数值决定、不调参：
  - `PreauthLimits::default()` = 输入 8192 B / **4** 包、响应 2048 B / **4** 包，以及
    D082 的 UDP per-carrier profile（**以 D082 条目为准**；当前方案为 UDP 输入/响应
    各 12 包、`idle_timeout_ms=2000`、`max_lifetime_ms=5000`；TCP 走默认 4/4 + idle 1000 ms）；process 级默认值
    （`ProcessPreauthLimits::default()`：8 states/源、1024 全局、每窗口 8192 包 /
    8 MiB 等）不变；
  - socks 入口（research-scope entry）：`MAX_CONNS=16`、`SESSION_TOTAL_BYTES=2 GiB`、
    `IDLE_CAP=600 s`；
  - 端口 `1024..=65535`（D081），默认 UDP 40081 / TCP 40080；`count <= 64`（periodic
    `<= 600`）、exchange duration `<= 30 s`、periodic/workload duration `<= 600 s`、
    `bytes <= 1200`（frame-wrapped / periodic 记录 `<= 1170`）；
  - `NEKO_MEASUREMENT=1` 的放宽仍是 **research-only**，不属于 v1 的承诺面（v1 §1.7、
    §12 [NC]）。
- **D019 保留策略**：`docs/status.md` 的 RSEC-001 仍是
  `SOURCE_RETENTION_POLICY_BLOCKED`（预认证源元组的终态保留策略是 maintainer 的
  安全策略决定）；adversarial-load suitability 仍 open。**本决定不假装它们已解决**：
  v1 不宣称生产就绪，发布的是 research 版；这些是「v1 发布版本里的事实」而不是
  「已批准的生产策略」。
- **重要的措辞约定**：v1 的所有对外文字不得把上述候选值写成「已批准的发布策略」；
  它们只是 v1 树在当前提交上的默认值。
- 数值本身（4/4 vs 12/12、idle 1000 vs 2000）属 D082 的变更，不在本决定重述理由。

### G9 — v1 发布物 = 现有可复现 archive + SBOM / aarch64（在途；做不完则如实写）

- **裁定**：v1 的发布物 = 现有可复现 archive（`docs/release-engineering.md`：
  `x86_64-unknown-linux-gnu`，`SOURCE_DATE_EPOCH` + `*.build.json`，同工具链两次构建
  同哈希）+ **SBOM** 与 **aarch64** 构建（赛希后续提交；**以发布时实际有的为准**）。
- **如实写**：若到发布时 aarch64 / SBOM 未完成，发布说明就写「x86_64 可复现已验证；
  aarch64 未构建；SBOM 未附」——不得声明未验证的东西。签名/密钥保管仍是管理员面
  （`docs/standing-vps-lab-authorization.md` §5 未变），若发布时未签名就写「未签名」。
- **已满足的部分**（照 `docs/reviews/release-v1-gap-list-20261223.md` G9 行）：可复现
  archive、安装/升级/回滚 rehearsal（`91a735c→dc90c5f→91a735c`、`7cebe6b` 生命周期）、
  `scripts/release/*` 门禁脚本。
- **未做/未决**：aarch64 跨构建与执行证据、跨环境可复现（不同 rustc/容器）、state
  schema 迁移策略（无状态迁移）、service-manager 沙箱——发布时如实列为未做。
- **后续 pointer（不改上文）：** G9 落地后，aarch64 交叉构建 + qemu-user 执行、SBOM
  （`docs/release/nekomusume-0.1.0.cdx.json`）与可复现元数据证据见
  `docs/release/g9-evidence.json` 与 `docs/release-engineering.md` § “G9 v1
  release-engineering evidence (2026-12-23)”（PR #35 → `65070bf`）。

### G10 — IPv6：v1 范围含 IPv4 + IPv6；有第一条真路径的矩阵实测

- v1 scope 决定（D080/V1-1.7）已把 IPv4 + IPv6 都列入 v1 正式面。
- **已有（仓库内证据）**：`docs/bench/ipv6-20261223.md`——`main` `3ed0d94`（二进制
  sha256 `dc8f4d5c…`）上 lh-120 ↔ nekokb 的 IPv6 `failover` 矩阵（ping6 ~39.6 ms，
  UDP 40093 / TCP 40095 v6-only）：**A 方向（lh-120 server / nekokb client）4/4 PASS**
  （非 `--reliable-udp` ×2、`--reliable-udp` ×2；rc 0/0、16 records / 18720 B、
  dup/lost 0，`tcp_resumed` 在 v6 上走通）；证据 = `ss` 只绑 `[v6]` + 两侧
  `/proc/net/snmp6` 计数差 + 诊断事件。**B 方向（nekokb server）环境不可测**：
  IPv6/UDP 入 nekokb 被环境丢弃（ICMPv6 通、TCPv6 :22 通、`ip6tables` 全 ACCEPT、
  nekokb snmp6 零变化、python UDP 探针也超时）——非 neko-cli。
  另有一条更早的实测（`a52986c` 二进制，5 轮 rc=0/0）在 feimo
  `/home/tmzn/review/nat-20261223/ipv6/REPORT.md`。
- **未做 / 未验**：**iKuai/worker 侧 IPv6 入站未验**；IPv6 上的 AHF / 丢包 / 自然损耗
  failover 未测；**未测 IPv6 NAT（NAT66）/ 前缀变更**；只测了 `failover` 命令
  （server/client --transport、periodic、multistream、socks 等未测）；每模式 n=2。
- 因此 v1 对 IPv6 的声明是「**范围包含、有一条真路径的 failover 矩阵实测（一个方向
  4/4，另一个方向环境不可测）**」，不是「IPv6 全表面已验证」，也不是「IPv6 任意
  方向都可达」。

### G7 — HY2 对照入仓库

- `feimo:/home/tmzn/review/hy2-20261223/REPORT.md` 落成 `docs/bench/hy2-20261223.md`
  （同一 32 ms 路径、1200 B echo、5 interleaved pairs：hy2 v2.9.3 median 350 ms /
  neko `f7bd8ed` 470 ms，10/10 成功；result.json SHA-256 `1d51e6cf…`）。
- 该文档必须与其**解释边界**一起引用：计时是进程 elapsed（含各自进程启动 + 握手），
  neko 侧含已知 Nagle/delayed-ACK 伪影，两侧非同构比较，n=5 时 p95=最大值；不是性能
  优劣声明；与 2026-10-01 的历史对照端点/路径不同不可直接比数（方向一致）。

### G5 — 72 h soak 授权

- 授权成文见 `docs/standing-vps-lab-authorization.md` **§9 Amendment 2026-12-23**：
  单次 72 h soak（rafa→自有 VPS，`periodic-server/client --port 40096 --bytes 384
  --count 43200 --duration 86400 --interval-ms 2000`，`NEKO_MEASUREMENT=1`，3 段 × 24 h）。
  **这是一次性专项豁免，不修改 §3 的默认边界**。截至本决定还没有完整 72 h 结果；结果出来后另记证据。
- **G6（真实 NAT）**：已有 `docs/bench/nat-20261223.md` 的实测（NAT 确认、端口保持、
  reliable-udp 在 NAT 后 3 轮 rc=0、回环 rebind 模拟；cone/symmetric 判不了）；
  本文不追加裁定。
- **G11（自然丢包 / 真黑洞）**：已有 G11 实测与 D082 的修复（在途）；本文不追加裁定；
  其缺口状态以 gap list 与后续证据为准。
- **G13（发布收尾）**：见上「本决定不执行发布」。

---

### 不承诺（post-v1，与 v1 §12 [NC] 一致，并新增一条）

1. 外部独立安全审计（G4）——post-v1；v1 不做，也不宣称。
2. 生产就绪 / 生产部署 / 服务等级——v1 不宣称（`PRODUCTION_READY=false`、
   `production` 行 `blocked` 不变）。
3. 性能优越性（对 Hysteria2 或任何实现）——HY2 对照只给有界边界内的数字与边界本身。
4. 与旧冻结版本互通（不存在旧冻结版本）、NAT 穿透、failover 路径的 endpoint
   promotion、ICMP carrier 作为 v1 默认、并发多路径、0-RTT、FEC 启用、持久化/重启
   恢复、流量拟态（D080 §12 原文）。
5. 对未列出的表面/平台/路径的「已验证」——未测即未测，照实写。

### 证据（docs-only，无 `crates/` 改动）

- 新增：`docs/bench/hy2-20261223.md`；`docs/decisions.md` D083（本条）；
  `docs/standing-vps-lab-authorization.md` §9（+ §5 的指针注）。
  `docs/bench/ipv6-20261223.md` 是另一分支/PR（`docs/ipv6-20261223`，同批）的
  新文件；D083 的 G10 段引用它。
- 修改：`docs/status.md`（仅「提议」段加 D083 指针一段，不改表、不改 flag）。
- 引用：`docs/reviews/release-v1-gap-list-20261223.md`（G4/G7/G8/G9/G10/G5）、
  `docs/specs/nekomusume-v1.md`（§1.7–§1.11、§12）、D080、D081、D082、
  `docs/bench/evidence-gaps-20261222.md`、`docs/release-engineering.md`。
- 门禁：`scripts/check-governance-status.sh`、`check-release-boundaries.sh`、
  `check-decision-index.sh`、`check-markdown-links.sh`、`check-plan-sync.sh`、
  `check-status-evidence.sh`、`check-status-coverage.sh` 等 docs 门禁（在提交前逐条跑过）。

**回滚。** 删除本条、`docs/bench/hy2-20261223.md`、`standing-vps-lab-authorization.md`
§9（与 §5 的指针注）、`status.md` 的 D083 指针即可回到 `d1dbcaa` 的文档状态；无代码
依赖、无行为变化。

---

## 2026-12-26 — D084：v1.0 发布声明（G13 收尾）

**Status: Accepted（maintainer 授权委托 2026-12-23；按 D083 与 G13 收尾清单由协调会话拍板）**

**这是什么。** G13 收尾把 v1.0 research/alpha 发布落成仓库事实：发布 tag 为 `v1.0`，
打在本决定所在发布声明 PR 合入 `main` 后的 merge commit T 上（T 的 committer time
即 `SOURCE_DATE_EPOCH`，决定两个 target 的 archive sha256；tag 不移动）。T 的
`docs/status.md` N0 向量**只翻 `RELEASED`：`false` → `true`**；其余不变
（`IMPLEMENTATION_COMPLETE=true`、`RELEASE_CANDIDATE=false`、
`PRODUCTION_READY=false`、`FREEZE=false`、`CANONICAL_CORPUS_V1_FROZEN=true`），
`reachability` / `production` 两行仍 `blocked`，`docs/spec/m5-release-readiness-gate.md`
仍 `Status: blocked`。

**发布物。** 从 tag 树（T）用 `scripts/release/build-package.sh` 重建
`x86_64-unknown-linux-gnu` 与 `aarch64-unknown-linux-gnu`（交叉编译）两个 archive，
随附 2 个 `*.build.json`（写在 archive 同目录，不在归档内；归档内含 `SHA256SUMS`）；
aarch64 只在 `qemu-aarch64-static` 下执行，未在 aarch64 硬件运行；unsigned（校验和
不是签名；签名/密钥保管/发布渠道仍归管理员）；SBOM
`docs/release/nekomusume-0.1.0.cdx.json`。GitHub Release 的 body 是 tag 树中的
`docs/release/v1.0-release-notes.md`，附件 2 archive + 2 build.json。tag 之后由单独
的证据提交 T2 写入 `docs/release/v1.0-build-evidence.json`（`built_commit` = T 的 40 位
SHA、`source_date_epoch` = T 的 `%ct`、两 target archive/binary sha256、smoke、qemu
注、SBOM sha256、unsigned）。

**72 h soak（G5）的过程。** attempt 1 被 `pkill` 误杀；attempt 2 在 8 h 05 m
（2026-12-24 02:00:19）因 periodic client 握手后读轮询未恢复的 bug 中止（`periodic
Session disconnected`；修复 PR #38 → `5c624c5`，回归测试
`periodic_session_late_ack_is_missing_not_a_disconnect`）；attempt 3 自 2026-12-24 02:40
起跑（`5c624c5`、driver v4、`--ack-timeout-ms 10000`——既有 flag；attempt 2 用默认
1000 ms），3 × 24 h，预计 2026-12-27 ~02:42 完成。结果与边界以
`docs/bench/soak-20261223.md` 与 `docs/reviews/release-v1-gap-list-20261223.md` §6 为准
（DRAFT-SOAK：本决定与 release notes 在 soak 完成后填最终结果）。

**边界（照 D083，未变）。** research/alpha；不是 RC、不是协议冻结、不是生产就绪、
没有外部独立安全审计；不宣称性能优越或公开可达。**D080 的 status 提议段仍是
proposal**——本决定不把 D080 提议落表（`docs/status.md` 的 G1/G12 proposal 段不动）。

**改了什么（docs-only + 两个门禁脚本的 expected）。**

- `docs/status.md`：N0 向量 `RELEASED` 一行改为声明（唯一翻的 flag）；底部新增
  「v1.0 release declaration (G13, D084)」段；历史段中的旧向量不逐句改。
- `scripts/check-governance-status.sh`：N0 期望向量 `RELEASED=false` → `RELEASED=true`；
  `scripts/check-governance-status-test.sh`：对应 mutation 方向翻转。其余不动。
- `docs/release/v1.0-release-notes.md`：填占位（提交句、soak 句）、N0 措辞改为
  「只翻 `RELEASED=true`」、Evidence trail 补 `docs/bench/soak-20261223.md` 等。
- `README.md` 状态句；`docs/release-security-review-packet.md` 的 flag 句；
  `docs/spec/m5-release-readiness-gate.md` 顶部 pointer（`Status: blocked` 保持）。
- `docs/reviews/release-v1-gap-list-20261223.md`：G13 条目注明已由 G13 收尾闭合。

**证据。** `docs/release/v1.0-release-notes.md`；`docs/release/g9-evidence.json`；
`docs/bench/soak-20261223.md`、`docs/bench/g11-natural-loss-20261223.md`、
`docs/bench/ipv6-20261223.md`、`docs/bench/hy2-20261223.md`、
`docs/bench/nat-20261223.md`；`docs/release/v1.0-build-evidence.json`（T2）。
