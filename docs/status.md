# Nekomusume implementation status

**Status source:** This table is the single repository status source for the G0 governance baseline. It describes only evidence present at the exact commit carrying this file; it is not a protocol or security approval.

**Baseline:** `candidate/g0-governance-status-repair6` at the administrator authorization amendment; status remains evidence-at-commit, not security approval.

| ID | Area | Status | Evidence | Boundary / next gate |
|---|---|---|---|---|
| G0 | governance and security release gate | candidate | `docs/adr/m1-g0-research-authorization.md` | Research implementation authorized in bounded local/loopback scope; no security approval, protocol freeze, public exposure, or production claim |
| workspace | Rust workspace and crate boundaries | implemented | `Cargo.toml` | Research engineering baseline only |
| wire-codec | deterministic bounded wire codec | candidate | `crates/neko-wire/src/lib.rs` | Candidate format; exhaustive short-prefix/overflow regression and panic-free fuzz-smoke evidence; no frozen interoperability contract |
| session-model | in-memory Session delivery state | candidate | `crates/neko-session/src/lib.rs` | Candidate model; bounded ledger question reviewed, complete Session/release validation not established |
| carrier-model | Carrier/Path state and loopback carrier slices | candidate | `crates/neko-carrier/src/lib.rs` | Candidate state model plus bounded loopback UDP/TCP/failover evidence; no public or production carrier |
| cli | bounded authenticated probe CLI | candidate | `crates/neko-cli/src/main.rs` | Current-tree reproducible package, isolated authenticated TCP/UDP package smokes, the exact-tree self-owned VPS package smoke, the completed exact-tree installed-package lifecycle observation, and the distinct-version A/B/A package rehearsal are recorded in `docs/package-operator-current-tree-f19ad28-20260909.md` and `docs/package-operator-vps-a9928c8-20260909.md`; generic TCP/UDP probes and the controlled failover/resume runner perform canonical bounded version negotiation before fresh Noise, bind the exact transcript before data/resume admission, and authenticate exact-semantic Session `DeliveryAck`; deterministic tests cover first selection and first Noise-response loss without state reset; configurable 1024-65535 ports (defaults UDP 40081 / TCP 40080, D081), 1-1200 bytes, 1-30s duration; the automatic threshold seam has separate bounded **warm** and preserved opt-in **cold** modes: warm TCP is negotiated, Noise-authenticated, resume-bound, resource-admitted and marked warm only after three consecutive, distinct, successfully decrypted exact-tuple peer responses whose admission is derived from bounded live runtime state before controlled UDP failure, with no TCP application data before atomic promotion; accepted exact-`25e0daa` evidence includes a controlled application-level UDP reply-cessation warm fallback (3/3 records, 48 application bytes, two uncertain/replayed, duplicate 0, lost 0, approximately 434 ms failure-decision-to-first-resumed-data), but this is not natural degradation/PTO-blackhole evidence and there is no proxy/tunnel or production listener |
| normative-spec | Session v0 normative entry point | provisional | `docs/specs/nekomusume-session-v0.md` | Provisional and not frozen |
| crypto-handshake | authenticated handshake and AEAD | candidate | `crates/neko-crypto/src/lib.rs` | Bounded Noise IK research implementation with trust/authz, context binding, nonce/replay and synchronized key-phase tests; no security approval or public/production use |
| preauth-admission | runtime pre-auth accounting | candidate | `docs/adr/m1-g0-preauth-resource-budget.md` | Bounded research implementation may proceed; candidate values and fail-closed tests remain required |
| live-udp | UDP socket carrier | candidate | `docs/research/reviewer-primary-a-udp-lifecycle-20260901.md` | Authenticated encrypted loopback plus bounded self-owned cross-host IPv4 UDP exchange and a 14/14 alternating replacement lifecycle sample; generic post-auth data wait uses a bounded application deadline; no public/general reachability or production listener |
| unreliable-datagram | bounded authenticated unreliable datagram | candidate | `docs/spec/m2-unreliable-datagram.md` | Authenticated bounded datagrams; no retransmission or Session delivery evidence |
| 0rtt | 0-RTT governance gate | candidate | `docs/spec/m4-0rtt-gate.md` | Explicitly rejected pending replay-safe resumption, persistence/rollback, authorization and review evidence; no early data |
| fec | bounded systematic XOR FEC candidate | candidate | `docs/spec/m2-fec.md` | Single-loss block recovery and bounded failure tests; no evidence-based enablement or performance claim |
| plpmtud | bounded packetization-layer PMTU discovery state | candidate | `docs/spec/m2-plpmtud.md` | Explicit probe ACK/generation binding, bounded search/retry/fallback tests; no live/public probe or ICMP trust |
| reliable-udp | bounded UDP packet recovery state | candidate | `crates/neko-reliable/src/lib.rs` | Deterministic packet/ACK/RTT/loss/PTO/frame-retransmit/Reno/pacing model; no live service or Session-delivery promotion |
| benchmark-fixture | deterministic and privileged isolated benchmark harness | candidate | `scripts/bench/run-netns.sh` | Cleanup-safe netns/veth/netem matrix plus machine-readable summaries; no WAN/HY2 result or performance superiority claim |
| concurrent-multipath | concurrent UDP+TCP and heterogeneous aggregation gate | candidate | `docs/spec/m4-concurrent-multipath-gate.md` | Explicitly disabled pending DSN/reordering/congestion-coupling design and controlled benefit evidence; no striping |
| manager | bounded multi-stream scheduler and Carrier Manager | candidate | `crates/neko-carrier/src/lib.rs` | Fair round-robin, stream/session limits, health score, hysteresis and validated migration-back gate tests; no production manager |
| live-tcp | TCP carrier and resume | candidate | `docs/research/reviewer-followup-b1-b4-vps-20260901.md` | Encrypted loopback plus bounded self-owned cross-host negotiated/authenticated TCP, exact-semantic authenticated DeliveryAck controlled-stop resume, and replacement alternating lifecycle evidence exist; no natural/automatic threshold-driven degradation or production listener |
| reachability | bounded probe / public-network experiments | blocked | `docs/vps-experiment-2026-08-29.md` | Standing authorization permits bounded self-owned VPS TCP/UDP execution; public/general reachability evidence, required environments, sustained release evidence, third-party targets, security/release approval and production exposure remain blocked; no public listener |
| production | production deployment/readiness | blocked | `docs/spec/m5-release-readiness-gate.md` | Research-only repository; WAN/reachability, independent review and release evidence absent; no production or security approval |


> **HY2 harness state:** deterministic local regression coverage retains typed failure evidence and verifies ordered cleanup. The earlier exact-`f1cb9af` preflight history remains retained. At exact `bc38d06`, exactly one changed-hypothesis invocation passed explicit SSH preflight and prepared its payload, then ended `BLOCKED_HARNESS` during setup because `run_client` expanded `impl` before assignment under `set -u` at line 186. It produced zero samples and no comparison. The validator-valid result artifact has SHA-256 `596ad4b73058143db1918613dd970e44e8e6bf3a1b89602ac0012f911b6d2653`. Its recorded cleanup failed (`remote_listeners_remaining=1`, `remote_process_groups_reaped=false`, remote temp-path removal unknown); independent manual post-run cleanup subsequently verified no experiment ports, processes, or temporary paths remained. No performance conclusion changed. At exact `3d54585`, exactly one later invocation after green exact-head CI prepared the payload and retained a valid two-record prefix: `nekomusume-1` succeeded and `hy2-1` ended `client_exit`; overall status is `BLOCKED_HARNESS` at `hy2-1-failed`. There are no complete pairs or comparative summary. The validator-valid result SHA-256 is `dc7d4a0887ebc5617dbc34b5146563af7178445ea2ba05d30da05276f4558602` under `artifacts/hy2-owned-lab/3d54585-hy2-client-exit/`. Automatic cleanup failed solely because `remote_process_groups_reaped=false`; listeners were zero, remote temporary-path removal and local cleanup succeeded. Separate later serialized double-end postchecks found no experiment ports, processes, or temporary paths, without rewriting the artifact.

**2026-10-01 (85461 direction):** HY2 local prerequisites are complete — the
`hy2-1` client_exit root cause is attributed (half-close forwarding defect in
hysteria v2.9.3, `8280c87`) and the 85461 methodology decision (a) is
implemented (pre-read half-close dropped from the fair-pair echo client,
`b622c52`). The changed-hypothesis VPS rerun is **deferred: vps-104 has
expired and must not be used or connected to**; this line waits for the
administrator to provide a new VPS. No further VPS call until then.

> **Exact `9fd2411` repeated warm-failover attempt:** exactly one cross-host live invocation produced a schema-valid typed negative after 9,758 ms: launcher exit 1, 0/6 completed cycles, and cycle 1 `invalid_cycle_evidence` because the collector returned nonzero without a valid stdout row. The retained minimal artifact is `artifacts/repeated-warm-failover/9fd2411-typed-negative/result.json` (SHA-256 `4744a3b407537f0e442668f1c05f05e5218ad74bfc410e098a8fd89a8bca9f59`). The failure is bounded to orchestration/evidence collection; the discarded collector stderr prevents a truthful deeper classification. Exact binary identity matched at both endpoint descriptors and final residue was zero, but there is no completed live cycle row and therefore no new WAN failover, runtime-correctness, or reachability claim. The separate six-row `dry.json` is synthetic preflight, lacks `endpoint_provenance`, and is not live evidence. No retry occurred.


## Status vocabulary

- **implemented** — repository evidence exists and is exercised, without implying protocol/security readiness.
- **candidate** — executable or documented candidate exists, but semantics are not frozen or approved.
- **provisional** — a planning/specification entry point exists and remains explicitly non-normative/non-frozen.
- **absent** — no implementation evidence exists in this repository.
- **blocked** — deliberately prohibited by the current governance boundary until named gates and review pass.

A status change must update this table and the evidence links in the same commit. `implemented` never means “production-ready”, “secure”, “interoperable”, or “publicly deployable”.

## N0 governance decision vector

These flags are independent governance facts for this exact commit. They must not
be collapsed into one readiness bit:

- `IMPLEMENTATION_COMPLETE=true` — The bounded research implementation slice recorded above is complete for this baseline.
- `RELEASE_CANDIDATE=false` — RC status is not granted; the release-readiness and independent-review gates remain incomplete.
- `PRODUCTION_READY=false` — Production readiness is not granted; production remains blocked.
- `FREEZE=false` — No protocol or release freeze is declared.
- `RELEASED=true` — The v1.0 research/alpha release is declared at the commit carrying this file (G13, D084; see “v1.0 release declaration (G13, D084)” below); the release object is the tag `v1.0`, which points at the merge commit of the release-declaration PR on `main`. This is the only N0 flag changed by the release.
- `CANONICAL_CORPUS_V1_FROZEN=true` — N9 freezes exactly the 42-vector, 10-domain corpus identity in `fixtures/canonical-vectors.v1.json`; this does not freeze Noise, ciphertext, carrier packetization, failover/resume, or the global protocol.

`PRODUCTION_AUTHORIZATION` is **not** an RC prerequisite. It is a separate,
later production gate: its absence does not explain or prevent the RC decision;
the RC remains `false` because the independent release-readiness criteria are
incomplete. Conversely, `IMPLEMENTATION_COMPLETE=true` does not imply RC,
release, freeze, reachability, security approval, or production readiness.
The `reachability` and `production` rows above remain `blocked`.

### D064 local readiness repair (2026-09-02)

The bounded failover responder requires exactly three authenticated, ordered,
current-tuple readiness requests with live `admitted=true` before it emits
`tcp_resource_admitted` or reads application data. After negotiation, Noise
authentication and resume validation, challenge 1 starts a three-second whole
sequence budget; each request/response read and write is independently capped at
one second and also by the remaining sequence and experiment budgets. Process
tests prove three 400 ms responses succeed, an individual response above one
second and cumulative work above three seconds fail closed, and all prior wrong
tuple, unadmitted, replay, tamper and incomplete-proof failures remain before
admission, warm transition, promotion or data. Exactly three valid observations
emit one warm transition. This is local implementation evidence only; it does
not add current-head VPS evidence or change any release, freeze, production or
canonical-corpus flag.

### Periodic setup deadline separation (2026-09-02)

`periodic-client` now exposes `--setup-timeout-ms` with a 5000 ms default and a
10000 ms maximum. Its setup budget begins before TCP connect and covers connect,
canonical negotiation and Noise authentication; `--ack-timeout-ms` remains only
the per-record authenticated `DeliveryAck` deadline. The server applies the same
finite setup limit from accept, additionally bounded by workload duration.
Process tests prove setup slower than the ACK timeout can succeed, delayed ACKs
still fail independently, setup expiry admits zero records, and malformed setup
never authenticates. Reconnect, wire and Session delivery semantics are
unchanged.

### Reviewer 3978f3f Follow-up A-C evidence reconciliation (2026-09-02)

The reviewed tree remains green under its local and CI gates, but the three
self-owned-lab follow-ups add blockers rather than positive release evidence:

- **A — no current-head warm result.** The changed-path D064 run reached two
  authenticated admitted readiness responses, then challenge 3 failed closed
  (`readiness response timeout or malformed frame` / `bad readiness frame`).
  The redacted raw JSONL is retained at
  `artifacts/reviewer-3978f3f-primary-a/`; provenance, hashes and cleanup are in
  `docs/research/reviewer-3978f3f-primary-a-d064-vps-20260901.md`. Older cold,
  periodic and negative rows remain historical exact-commit evidence.
- **B — no five-minute sample.** The server authenticated, but the client failed
  to receive the handshake response before any periodic application record;
  therefore application bytes were zero and no confirmation-latency sample
  exists. See
  `docs/research/reviewer-3978f3f-followup-b-periodic-vps-20260902.md`.
- **C — adapter present, comparison absent.** The owned-lab fair-pair adapter and
  exact-payload seam are implemented and pass the full repository gate. The
  owned-lab adapter now requires and remotely validates a distinct dedicated
  HY2 bind address and cannot generate a wildcard listener. The temporary HY2
  QUIC/UDP path timed out before its forwarding listener became
  ready, so there are no paired samples, comparative statistics or superiority
  claim. See
  `docs/research/reviewer-3978f3f-followup-c-hy2-owned-lab-20260902.md` and
  `docs/research/reviewer-followup-c-equal-application-prerequisite-20260901.md`.

All three attempts record successful cleanup. These historical negative results remain valid.

### Accepted 25e0daa and f1cb9af Follow-up E reconciliation (2026-09-03)

- Exact `25e0daa` adds one controlled application-level UDP reply-cessation
  warm-fallback result: 3/3 records and 48 application bytes completed; two
  records were uncertain/replayed, duplicate and lost counts were both 0, and
  failure-decision-to-first-resumed-data was approximately 434 ms. This is not
  natural degradation or PTO-blackhole evidence.
- Exact `25e0daa` also adds one approximately five-minute periodic direct-path
  sample: 60 x 32-byte records, 60/60 confirmed, with no missing, duplicate, or
  conflicting record. It is one bounded sample, not a reliability rate.
- At exact `f1cb9af`, the HY2 run is `BLOCKED_HARNESS` at preflight SSH
  authentication. It produced no payload, samples, paired statistics, or
  comparison. The one-invocation control was violated: the harness was invoked
  twice, and both attempts ended identically with preflight RC2 because the SSH
  preflight user contract was not explicit and the configured alias resolved
  to `tmzn`; no root assumption is valid. An unchanged retry is prohibited, but
  one retry with a substantive changed hypothesis is allowed. No HY2 comparison
  may be claimed.
- At exact `bc38d06`, exactly one substantive changed-hypothesis harness
  invocation passed explicit SSH preflight and prepared the 1200-byte payload,
  then ended `BLOCKED_HARNESS` during setup because `run_client` expanded
  `impl` before assignment under `set -u` at line 186. It produced zero samples,
  paired statistics, or comparison. The validator-valid result artifact SHA-256
  is `596ad4b73058143db1918613dd970e44e8e6bf3a1b89602ac0012f911b6d2653`.
  Artifact-recorded cleanup failed with one remote listener remaining, remote
  process groups not reaped, and remote temp-path removal unknown. Independent
  manual post-run cleanup subsequently verified no experiment ports, processes,
  or temporary paths remained; that later observation does not rewrite the
  artifact cleanup fields.
- At exact `3d54585`, exactly one invocation after green exact-head CI prepared
  the payload and retained a valid two-record prefix: `nekomusume-1` succeeded,
  then `hy2-1` failed with `client_exit`; the overall result is `BLOCKED_HARNESS`
  at `hy2-1-failed`. There are no complete pairs, paired statistics, or
  comparative summary. The tracked validator-valid result SHA-256 is
  `dc7d4a0887ebc5617dbc34b5146563af7178445ea2ba05d30da05276f4558602`.
  Automatic cleanup failed solely because `remote_process_groups_reaped=false`;
  listeners were zero, remote temporary-path removal and local cleanup succeeded.
  Separate later serialized double-end postchecks found no experiment ports,
  processes, or temporary paths; they do not rewrite the artifact cleanup fields.

IPv6 remains environment-blocked.
The bounded release-evidence matrix stays open; `RELEASE_CANDIDATE=false`,
`FREEZE=false`, `PRODUCTION_READY=false`, and `RELEASED=false`. The frozen N9
canonical corpus is untouched, and none of these self-owned-path results is
public/general WAN evidence.

### Exact-07545f0 Follow-up D evidence boundary (2026-09-03)

Commit `07545f049790a088bfa655aff4995ab9d6e8fc29` is the provenance-binding
repair. GitHub Actions run `33755759414` completed successfully for that exact
head; both stable and fuzz jobs were green. The run is repository CI evidence,
not live-network, security-review, or release evidence.

### Final periodic current-line boundary

The exact-`60cd40d` `start_timeout` remains a separate historical pre-application negative. Exact `85346ce` retains the sole changed-hypothesis periodic follow-up from exact `00ac2c1`: `ssh_transport_exit` 255, no readiness, no client launch, no application traffic or metrics, and verified-zero local/remote cleanup. Per the additive R-009 erratum, the immutable result's legacy `protocol_entered=true` proves only local capture attachment; remote executor acceptance was not proved. The lane is `BLOCKED_ORCHESTRATION_CURRENT_LINE_PERIODIC`, not Session runtime or reliability evidence.

The retained release-evidence rows are reconciled as follows:

- The accepted exact-`25e0daa` D064 controlled warm fallback and its single
  approximately five-minute periodic sample remain the only positive rows here;
  both are **ALREADY_SUFFICIENT** for their bounded single-sample questions, not
  reliability rates or natural-degradation evidence. Historical negative rows
  remain immutable.
- Exact `1bf848d` made one repeated-warm-failover outer invocation. It retained
  zero cycle rows and stopped at cycle 1 with typed
  `invalid_cycle_evidence` / `collector returned nonzero without a valid row`.
  Its batch JSON SHA-256 is
  `5ca57b92571690f11157d636d03df554935ced3eda23e312c534020c1ddcf13e`.
  This is a collector/orchestration negative, not a runtime failover failure.
- Exact `07545f0` made exactly one later outer invocation, but exited 127 at the
  shell argument boundary before the Python batch runner or any cycle collector
  ran. Stdout was empty; sanitized stderr was
  `env: ‘failover-server,’: No such file or directory` with SHA-256
  `a81c2170e75f57c36490be59a43f0ac5cb342f8b70341d5efb9a6814564bdeaa`.
  Completed cycles were zero and no batch artifact or cycle row exists. In
  particular, no `followup-b-07545f0-20260903T125159Z` artifact or
  `1bf896b...` artifact hash is accepted. This is orchestration-only evidence;
  it says nothing about runtime failover. Separate post-attempt observations
  verified zero experiment processes/listeners, absent deployment/identity temp
  paths, and a clean worktree.
- Exact `c4786dc8570dc176fc47251f955979dff7de4b58` made one periodic
  orchestrator invocation and zero `periodic-client` invocations. It stopped
  before retained server-readiness or application evidence: zero attempted and
  confirmed records/bytes. The redacted result JSON at external evidence id
  `c4786dc-followup-c-periodic-480s-once` has SHA-256
  `bcd8f5582a221b4192fd561301f1e5799996d1a51de673dc05f184d4ba044d71`.
  This is a typed pre-application orchestration negative, not a Session runtime
  failure. Separate direct post-exit observations verified zero local/remote
  experiment processes, listeners, and runtime temp paths.

- NAT / source-endpoint change — `ALREADY_SUFFICIENT_FOR_BOUNDED_QUESTION`: exact `a8f49fc` repairs the authenticated promotion barrier and candidate semantics, has green exact-head CI, and provides one fresh bounded self-owned source-port-change observation in `docs/notes/endpoint-rebind-vps-a8f49fc-20260908.md`. It proves one same-Session carrier/source-binding generation change under a fixed crypto record context only—not general NAT traversal, cryptographic path-generation migration, roaming reliability, public reachability or production readiness. Exact `c81fa73` remains superseded candidate provenance.
- migration-back — `ALREADY_SUFFICIENT_FOR_BOUNDED_QUESTION`: exact `5d6582c` provides a fail-closed opt-in live socket path, positive and tampered real-process proofs, and one bounded self-owned VPS observation retained in `docs/notes/migration-back-vps-5d6582c-20260908.md`. It proves one scripted application-level recovery only, not natural recovery, reliability, public reachability or production readiness.
- live key update — `ALREADY_SUFFICIENT_FOR_BOUNDED_QUESTION`: exact `2f4f59a` provides the fixed synchronized periodic TCP runtime and mismatch negative; evidence commit `69d0ed9` retains one bounded self-owned VPS observation (`periodic-key-update-vps-2f4f59a`) with 3/3 authenticated records and phase-1 events. This does not claim dynamic negotiation, arbitrary peer-initiated rekey, reliability, public reachability, production readiness or a rekey policy.
- live PMTUD — `PARTIAL_EVIDENCE_SELF_OWNED`: the one changed-hypothesis real-path survey on `tmzn-hk` (run `hk-survey-20260930A`, plan `docs/notes/plpmtud-hk-survey-plan-20260930.md`, executed note below) is complete: 2 of 5 cells converged exactly (8/8 acked, confirmed == oracle 1500 through different tunnels), 1 stayed deadline-bounded under real WAN loss with zero false successes, 2 ended `BLOCKED_ENVIRONMENT` before the probe stage (public-cell port-level silent drop; small-MTU link outage during the window). Supporting local evidence unchanged: opt-in `--plpmtud` probe/ACK wire path with CLI flag and runtime seam (D067), local netns+tc matrix at exact `0dc938d`/`0522e14` (48+18 cells, zero false successes, explicit convergence events). Still missing for the stronger claim: a live small-MTU blackhole path (the natural candidate link was down during the survey window; the below-base EMSGSIZE shape is fixed and verified host-locally at the exact commit of this row, but no live small-MTU sample exists yet), and the probe-frequency/token-bucket policy values remain undecided (measured facts recorded in D067; no value chosen). Evidence: `docs/notes/plpmtud-hk-survey-executed-20260930.md`.
- IPv6 — `BLOCKED_ENVIRONMENT`: no real owned IPv6 endpoint/path is currently available; historical probes do not supply the missing current environment.
- HY2 fair pair — `BLOCKED_IMPLEMENTATION`: the `13da094` negative (valid prefix `nekomusume-1` success, then `hy2-1` `client_exit` with zero HY2 application bytes, result SHA-256 `dffab760a660b3ce9addcbd13bedb15f0b0a8f58624088da000c178de0de14cb`, artifact `artifacts/hy2-owned-lab/13da094-hy2-diagnostic-attempt/`) is now locally attributed: the echo client's pre-read half-close triggers an upstream hysteria v2.9.3 client-forwarding defect (`app/internal/forwarding/tcp.go` at tag `app/v2.9.3`, commit `2d973f9`: either-direction `io.Copy` exit tears down both directions, so a FIN preceding the return-path data discards the echo), reproduced with the pinned binary on a local minimal topology (immediate half-close -> 0 of 1200 bytes; delayed half-close or none -> 1200 bytes), and the harness's diagnostic-capture gap (the echo client's stderr never reached the bundle, stranding the category at `unknown`) is repaired at exact `8280c87` (classified phrases + merged diagnostics + validator `payload` category; gate `check-gate-8280c87-20260930.md`). The 85461-decided methodology repair — dropping the pre-read half-close from the fair-pair echo client (send, receive the full bounded response, then close) — is implemented at exact `b622c52acba7` with paired local validation (hysteria side completes the full 1200-byte exchange where the old posture returned zero bytes; the framed nekomusume client is unaffected and succeeds unchanged); no VPS call was consumed for the attribution. There remains no complete pair, summary, or performance claim; the next fair-pair attempt with the repaired workload is the changed-hypothesis invocation. Evidence: `docs/notes/hy2-hy2-1-client-exit-rootcause-20260930.md`.
- repeated warm failover — `BLOCKED_ORCHESTRATION_CURRENT_LINE`: exact `f17b648`, after the final startup-poll attribution and cleanup-precedence repairs plus green exact-head CI, consumed exactly one post-fix self-owned outer invocation. It stopped before cycle 1 with `completed_cycles=0`, `invalid_cycle_evidence`, and primary `diagnostic_category=startup_setup` (sanitized diagnostic SHA-256 `5867711ad01f5cc505e982f9b5956b4b05d08758c2071f4fe6d5a6edaec4d101`, 160 bytes). A separate serialized post-run check found zero listeners/processes and the deployment was removed. This repeats the same evidence boundary as exact `9a94922`; it is not a root cause, no cycle/runtime/failover conclusion follows, and no same-class retry is permitted without a new material hypothesis. Evidence: `docs/notes/repeated-warm-failover-f17b648-postfix-negative.md`. Exact `2b784a3`/`3aa4828` and `9a94922` remain unchanged historical evidence.

There is no remaining unimplemented `READY_LIVE` row; live key update, migration-back, and the exact-`a8f49fc` bounded same-Session source-port-change row are sufficient for their declared self-owned questions. The repeated-failover diagnostic seam is complete; its current same-class WAN line is frozen unless a concrete material setup hypothesis emerges. The bounded release matrix therefore remains open, with
`RELEASE_CANDIDATE=false`, `FREEZE=false`, `PRODUCTION_READY=false`, and
`RELEASED=false`.

### 2026-09-04 exact-a117086 corrected structured six-cycle outcome

The sole authorized live outer invocation at exact `a117086fa69553a36021137900b6052050624a8b` is retained at `artifacts/repeated-warm-failover/a117086-typed-negative/`. It exited 1 after 2,303 ms with 0/6 completed cycles and a typed batch-level `invalid_cycle_evidence` at cycle 1 (`collector returned nonzero without a valid row`), result SHA-256 `71ab1cab9828f72f1b1e044bbbef5d39178ac0af9ea1a022916e872e3b5c63b6`. Invocation count is exactly 1; no retry. Synthetic preflight is separate and not live evidence. No full cycle, valid prefix, runtime failover conclusion, WAN/reachability claim, or unsupported deeper root cause is asserted. Per-cycle endpoint provenance, resources, accounting, timing, and exits are not collected because no row exists; remote resources remain `not_collected_remote`. Separate post-run cleanup process/listener/temporary-path postchecks were zero; these are not artifact-carried row fields. Historical `c156868` negative remains preserved.

### Exact-`c6ab8fd` Follow-up B evidence boundary (2026-09-04)

Exactly one live repeated-warm-failover invocation was retained at
`artifacts/repeated-warm-failover/c6ab8fd-typed-negative/`; retry count was 0.
The schema-valid result is a typed negative: 0/6 cycles, cycle 1
`invalid_cycle_evidence`, collector exit 2, and no valid stdout row. The private
0600 diagnostic's sanitized literal summary is `live failover collector: missing
JSON event: start`; it remains outside Git. This proves only the immediate
orchestration/evidence-collection seam. Whether the missing event reflects
remote server event absence, output framing, or early exit is indeterminate;
no deeper cause is claimed. With zero cycle rows, endpoint provenance,
resources, accounting, timing, exits, and cleanup fields cannot be positively
proved. External zero cleanup is a separate post-run observation. No runtime
failover, WAN/public reachability, or production claim follows. Prior artifacts
remain preserved and `docs/CHATGPT_HANDOFF.md` was not modified.


### HY2 current-line closure (2026-09-04)

The exact `61a6490` post-B C follow-up consumed exactly one new outer wrapper invocation and stopped at local port-range preflight (exit 2). It produced zero VPS deployments, samples, result artifact, comparative statistics, or runtime evidence. The historical bed2940 invocation remains separate (outer=1, local `NEKO_BIN` non-executable); both VPS counts are zero, cleanup residue is zero, and the existing Hysteria service was not touched. The current HY2 line is `BLOCKED_ORCHESTRATION_CURRENT_LINE_HY2`; no historical artifact is rewritten and governance/release flags remain unchanged.


### Release-evidence closure index (2026-09-04)

At the reviewed tree, every Era-4 ledger row has one closed classification in `docs/era4-ledger-2026-08-30.json`: `ALREADY_SUFFICIENT_FOR_BOUNDED_QUESTION`, `OPEN_READY`, `BLOCKED_DEPENDENCY`, `BLOCKED_IMPLEMENTATION`, `BLOCKED_ENVIRONMENT`, `BLOCKED_ORCHESTRATION_CURRENT_LINE`, or `GOVERNANCE_GATE`.

- `ALREADY_SUFFICIENT_FOR_BOUNDED_QUESTION`: A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, T. B is limited to the exact-`525b61b` frozen 42-vector/10-domain corpus, real implementation oracles, candidate wire/compatibility tests, and isolated decode fuzz smoke; it does not establish previous/current interoperability because no prior frozen release exists. C is limited to exact-`531e0bc` bounded candidate state/evidence semantics: queued `Unsent -> InFlight` bytes retain assignment-time context until explicit confirmation, while advanced duplicate/overlap rollback and confirmation/watermark atomicity remain tested; it is not complete Session validation. K is limited to exact `5d6582c` scripted migration-back evidence; N is limited to the existing nine-scenario privileged ICMP/netem harness and is not Nekomusume performance; O aggregates only already-answered bounded self-owned VPS questions and does not create a new live opportunity. Do not re-run these rows merely because broader testing is possible.
- `OPEN_READY`: none. A row reopens only for a newly demonstrated concrete contradiction or missing named failure mode; this does not change policy/environment/governance-blocked rows. Each carries a specific unresolved question, `evidence_needed`, `next_action`, dependency statement, and local execution scope; this is an opportunity classification, not authorization or a release claim.
- `BLOCKED_DEPENDENCY`: none after K/N/O current-fact reconciliation. Removing an obsolete dependency explanation does not promote P/Q/S/U/V/W through their independent governance/orchestration/implementation gates.
- `BLOCKED_IMPLEMENTATION`: none. R (PLPMTUD integration) completed its local implementation queue at exact `e5fd13e` (gate `check-gate-e5fd13e-20261001.md`, 758 passed: opt-in probe socket seam, deterministic local verification, the EMSGSIZE no-progress repair, CONFIRMED-state raise including the verification probe at `confirmed == max_mtu`, and black-hole fallback with live shrinkage discovery 1500->1300); NAT/source-endpoint change is `ALREADY_SUFFICIENT_FOR_BOUNDED_QUESTION` at exact `a8f49fc` for one same-Session source-port observation under a fixed crypto record context; exact `c81fa73` remains superseded candidate evidence; K (migration-back) is `ALREADY_SUFFICIENT_FOR_BOUNDED_QUESTION` at exact `5d6582c`; live key update is `ALREADY_SUFFICIENT_FOR_BOUNDED_QUESTION` at exact `2f4f59a`/`69d0ed9`.
- RSEC-001 — `ENGINEERING_CONTROLS_REVIEWED / SOURCE_RETENTION_POLICY_BLOCKED`: exact `6952fa9` review confirms non-policy source tuple projection, charge-before-parse and exact-response charging, all 7 inventoried responder surfaces / 6 admission sites, sibling-scoped pending-owner proof, atomic rollback/terminalization, source/global concurrency, expiry/release/error cleanup, bounded response deadlines and aggregate-only diagnostics. Adversarial-load suitability remains open. D019 terminal source retention after the last live state remains a maintainer/security-policy checkpoint; the release/reopen test demonstrates that conflict and is not compliance. RSEC-001 is not closed; public-listener, RC, production and release claims remain blocked. Factual 2026-10-07 addendum: the P0 admission-reject process-exit defect (review-2026-10-07 lane-a F1) is fixed (this commit) — the three TCP servers and the `server` UDP path now reject-admit/close/continue (failover_server's established shape); red→green process-level regressions in `crates/neko-cli/tests/preauth_rejection.rs`; gate record follows in docs/provenance/. This changes no policy, limit, or flag above. Factual 2026-12-22 addendum (D079, W7 r1): failover_server now emits a typed `udp_record_rejected` diagnostic (offset/expected/reason) for an authenticated Data record its Session receive window refuses, and its retained pre-auth owner's input-budget exhaustion is a bounded rejection of that datagram (release the retained owner once, clear the cached first-Noise response, continue) instead of a responder process exit; the ticket's four-packet allowance, the process-level per-source caps, charge-before-work ordering and the fail-closed ticket terminalization are unchanged; no budget is refunded or reset - the retained owner is released through the existing release path (when `usage.states == 0` the `sources` entry and its accumulated counters are dropped, exactly as the existing release after the first accepted Data already does), so this is not a new surface. Factual 2026-12-23 addendum (D082, `fix/reliable-udp-loss-settlement`): the 2026-12-22 phrase `the ticket's four-packet allowance` is CORRECTED for the UDP failover carrier - D082 gives UDP tickets a per-carrier pre-auth profile (`PreauthLimits::UDP_RETRY`: 12 input / 12 response packets per ticket, byte ceilings unchanged at 8192 in / 2048 out, 3x amplification bound unchanged; `PreauthCarrierProfile::UDP`: idle 2000 ms, lifetime 5000 ms, 12 response packets per source), while TCP and every other surface keep `PreauthLimits::default()` 4 / 4 packets, idle 1000 ms and 4 per-source response packets. The same-source replay billing is unchanged (every byte-identical hello / cached first-Noise replay is charged one input and, when answered, one response; the 13th UDP input is refused with a terminal ticket; no refund or reset), the process-level per-source and window caps are shared and unchanged, and the fail-closed ticket terminalization is unchanged; the `udp_preauth_input_budget_exhausted` boundary for the retained UDP owner is now the 13th input (12 accepted). This widens only the UDP per-ticket packet allowance (4 -> 12) and the UDP state idle window (1000 -> 2000 ms); `--test-udp-preauth-idle-ms` is a bounded (1..=5000 ms) test-only seam that can only lower the UDP idle window back to the pre-D082 1000 ms boundary and cannot raise any ceiling.
- `BLOCKED_ENVIRONMENT`: IPv6 (no real owned IPv6 path) only. **HY2 fair pair is no longer blocked**: the changed-hypothesis rerun completed 2026-10-01 (HK -> 23.147.120.24, real public path; complete validated pair — 10/10 samples, 0 failures, hy2 median 1100 ms / nekomusume 2150 ms on the no-half-close workload; evidence `docs/notes/hy2-fair-pair-complete-7680a40-20261001.md` + `artifacts/hy2-owned-lab/7680a40-hy2-fair-pair-rerun/`). The run exposed and closed a latent validator defect (exact-dict exit check unreachable by the real sampler shape since 09-03; first complete run hit it — fixed and gated). **R (PLPMTUD) is no longer environment-blocked**: the changed-hypothesis owned-VPS run completed 2026-10-01 (HK client -> 23.147.120.24, real public path, RTT ~213 ms; six sessions, all converged `confirmed_mtu=1500`; A-arm verification raises 8/8 acked; evidence `docs/notes/plpmtud-vps-run-374a6daf-20261001.md` + `artifacts/plpmtud-vps/374a6daf-hk23-run/`). Two run-enabling defects were found and fixed en route (RTT-blind server handshake wait; post-convergence linger past the deadline) — both gated. Live key-update/NAT rows unchanged.
- `BLOCKED_ORCHESTRATION_CURRENT_LINE`: periodic, repeated warm failover, and HY2; the exact `61a6490` HY2 follow-up consumed one outer invocation and stopped at local port-range preflight (exit 2), with no VPS deployment, samples, result, metrics, or runtime evidence.
- `GOVERNANCE_GATE`: P, S, U, V, W. Release item 3 remains unchecked; natural loss remains unchecked; governance flags remain false/closed as previously recorded.

The historical bed2940 outer invocation (local `NEKO_BIN` preflight) and the exact `61a6490` C outer invocation (local port-range preflight) remain separate, with zero VPS deployments and zero cleanup residue. No historical artifact is rewritten, and no private endpoint, credential, or topology is recorded here.

### R-MBOX deterministic impairment fixture reconciliation (2026-09-25)

Factual reconciliation of the R-MBOX-REORDER-DELAY / R-MBOX-MTU /
R-MBOX-CLEAN-RECOVERY slices into the release-evidence record. Facts only:
no policy, classification, or release flag changed (`RELEASE_CANDIDATE=false`,
`PRODUCTION_READY=false`, `FREEZE=false`, `RELEASED=false` unchanged).

Exact current `FaultInjectCarrier` (`crates/neko-carrier/src/lib.rs`) seam
capabilities, each pinned by focused deterministic regressions at the
reachable gate SHAs `21c1a61` / `f8d6ab4` / `1cc267e` (provenance notes
`docs/notes/check-gate-21c1a61-20260925.md`, `-f8d6ab4-20260925.md`,
`-1cc267e-20260925.md`; 96/96 neko-carrier lib tests):

- `loss_percent` (seeded), `blackhole_after`, `close_after`, `one_way`
  (alternating-send suppression): pre-existing, unchanged.
- `reorder` (new): bounded one-record pending slot; a surviving record is
  withheld and released after the NEXT surviving record (adjacent-pair
  swap); `pending_len` is the bounded-slot observable.
- `duplicate` (new): exactly two consecutive copies per surviving record at
  the delivery point.
- `delay_ms`: pre-existing send-time sleep, now covered by a lower-bound
  test (2×2ms ≥ 4ms) with no wall-clock upper bound.
- `max_payload_bytes` (new): strict-exceeds oversized drop; drop-only — no
  fragmentation, no PTB/ICMP feedback, no interface-MTU change, no PLPMTUD
  policy, no wire-framing change.
- `loss_window` (new): bounded transient burst `[start, end)` followed by a
  clean path from index `end`; the end-to-end regression drives the existing
  `track_uncertain` / `confirm` / PTO-threshold failover / `tcp_resend` /
  exact-duplicate `receive` recovery chain with no duplicate Session
  delivery.

Evidence boundary, stated precisely (H-I4-121/122/123 lesson): all of the
above are deterministic in-memory Carrier-seam fixtures. They are not
network-topology models, not directional path models, not WAN/middlebox
observations, not performance evidence, and not release claims. Drop-class
sends (loss/blackhole/close/one_way/oversized/window) never enter the
reorder buffer and never release a withheld record. No production
retransmission/timer/readiness/hysteresis/congestion/capacity policy was
invented; H-I4-119 (core ACK-PTO semantics) and D019 remain untouched.
`READY_LIVE: none` is unchanged.

Era-4 ledger track M (`deterministic fault and regression harness`)
classification remains `ALREADY_SUFFICIENT_FOR_BOUNDED_QUESTION`; only its
`classification_basis` text was refreshed to record the new fixture
capabilities and gate SHAs. No other ledger row, policy note, or governance
flag was modified.

### v1 specification freeze candidate — proposed status changes (D080/D081, awaiting reviewer)

**Proposal only. No status-table state, vocabulary, N0 flag, or boundary row is
changed by this commit.** The table above still reflects `a52986c`; this
section lists the changes proposed for the reviewer to accept or amend, so the
final status edit can be made in a reviewed follow-up commit. (Written as a
list rather than a table so the status-row parsers do not read proposals as
status rows.)

Constraints the proposal respects:

- the status vocabulary is exactly `implemented` / `candidate` / `provisional`
  / `absent` / `blocked` (`scripts/check-status-evidence.sh`); there is no
  `frozen-v1` token, and adding one would change the vocabulary and the checker
  in a separate governance commit;
- the N0 vector is untouched: `RELEASE_CANDIDATE=false`,
  `PRODUCTION_READY=false`, `FREEZE=false`, `RELEASED=false`,
  `IMPLEMENTATION_COMPLETE=true`, `CANONICAL_CORPUS_V1_FROZEN=true`;
- `reachability` and `production` stay `blocked`; `docs/spec/m5-release-readiness-gate.md`
  keeps `Status: blocked`.

Proposed edits (state column unchanged unless noted):

- `normative-spec` — evidence becomes `docs/specs/nekomusume-v1.md`; state
  `provisional` -> `candidate` (proposed; the vocabulary has no `frozen-v1`
  token); boundary: v1 normative freeze candidate per D080, the clauses marked
  [N] are frozen for v1 at the freeze point `a52986c` + this commit; internal
  reviewer review only — not an external security audit, not a release, not a
  reachability or production approval; `nekomusume-session-v0.md` remains as
  history.
- `wire-codec` — add to boundary: v1 [N] grammar frozen (V1-7); the frame-list
  grammar is defined with no live user (V1-7.2); no interoperability or
  security claim.
- `crypto-handshake` — add to boundary: v1 [N] Noise IK prologue/binding,
  26-byte RecordContext, record layout, replay window 64 and single key-phase
  step (V1-5); no security approval.
- `session-model` — add to boundary: v1 [N] ProcessMessage grammar and
  delivery-evidence rules (V1-6, V1-8); D068/D078 limits are the stated
  defaults; no complete Session validation claim.
- `carrier-model` — add to boundary: v1 [N] carrier semantics (V1-9): UDP
  datagram, reliable-UDP recovery, TCP 4-byte frame, readiness, migration-back,
  resume, endpoint rebind, multistream, PLPMTUD; failover timing thresholds
  stay informative.
- `reliable-udp` — add to boundary: v1 [N] ACK payload bytes and recovery
  constants (V1-9.2); the packet number is the sealed record sequence (no extra
  header on the live path).
- `plpmtud` — add to boundary: v1 [N] PLPMTUD_MAX_MTU 1500 / probe plaintext
  1422 (v4) 1402 (v6); unauthenticated ICMP remains untrusted.
- `cli` — fix the limit sentence: echo 1-1200 bytes, frame-wrapped commands and
  periodic records 1-1170, exchange duration 1-30 s, workload/periodic 1-600 s
  (gaps #33/#34); ports 1024-65535 are the D081 range — the follow-up code
  change has landed (defaults unchanged: UDP 40081 / TCP 40080).
- `reachability`, `production` — unchanged, `blocked`.

Rows with no proposal (`G0`, `workspace`, `preauth-admission`, `live-udp`,
`unreliable-datagram`, `0rtt`, `fec`, `benchmark-fixture`,
`concurrent-multipath`, `manager`, `live-tcp`) keep their current state and
boundary text; v1 §12 [NC] records FEC, concurrent multipath, 0-RTT and the
research-scope SOCKS5 entry as v1 non-commitments.

Also proposed: no `icmp-carrier` row is added — ICMP stays out of the v1
contract (D080 §12, D081, `docs/notes/icmp-carrier-feasibility-20261223.md`).

Scope decision note (maintainer 2026-12-23, written into v1 spec §1.7–§1.9 and
referenced from D080; no table row changes): v1 formal surface = failover core
(UDP primary / TCP fallback, warm+cold switch, session resume, `--reliable-udp`
opt-in), periodic, IPv4 + IPv6, endpoint-rebind (experimental label retained),
multistream (experimental label retained), socks entry (research-scope entry),
and the current candidate limits as v1 defaults (1170 / 30 s / 600 s).
Research-only, not v1-bound: `lab`, `bulk-*`, `NEKO_MEASUREMENT=1` relaxations,
`scheduler-fairness`, `workload`, `key-update`, PLPMTUD (opt-in). Disabled / not
v1: concurrent multipath, ICMP carrier. Differentiation = session-level survival
across carrier change (UDP↔TCP); NAT mapping change is **not** wired into the
failover path (only the experimental `endpoint-rebind` command) and failover
endpoint promotion is a post-v1 roadmap item. Maintainer positioning
2026-12-23 ("这个东西讲的就是存活，所以我才把 ICMP 加进去"): survival is the core
goal, multi-carrier (UDP / TCP / ICMP last resort) is the road; ICMP is a
post-v1 opt-in Tier-1 last-resort roadmap item (not a v1 default, not a release
blocker), and v1 adds the no-host-network-reconfiguration commitment
(`V1-1.10`). No status row changes for these either.

### v1 release posture — D083 pointer (proposal only; no table row or flag change)

**Proposal only. No status-table state, vocabulary, N0 flag, or boundary row is
changed by this commit.** `docs/decisions.md` **D083** (maintainer authorization
2026-12-23, delegated to the coordinating session) records the v1 release
posture as **research/alpha**:

- **G4** — no external independent security audit for v1; every review in this
  repository is internal self-challenge; external audit is deferred to post-v1
  and is listed under "not promised";
- **G8** — v1 defaults are the current candidate values (`PreauthLimits::default()`
  4/4 + the D082 UDP per-carrier profile; socks 16 conns / 2 GiB / 600 s; ports
  1024-65535, defaults UDP 40081 / TCP 40080; count <= 64; duration <= 30 s);
  `NEKO_MEASUREMENT=1` stays research-only; RSEC-001 stays
  `SOURCE_RETENTION_POLICY_BLOCKED`; the research release makes no
  production-readiness claim;
- **G9** — v1 artifact = existing reproducible archive + SBOM / aarch64
  (follow-up; if unfinished at release time the release note says so literally);
- **G10** — IPv6 is in the v1 scope; one real IPv6 path is measured
  (lh-120 <-> nekokb, 2026-12-23, `docs/bench/ipv6-20261223.md`: matrix on
  `3ed0d94`, A direction 4/4 PASS, B direction environment-blocked; not
  NAT66, not loss-injected);
- **G7** — HY2 comparison recorded at `docs/bench/hy2-20261223.md` with its
  interpretation boundary (process elapsed includes startup+handshake, neko has
  the Nagle/delayed-ACK artifact, non-isomorphic, n=5 p95=max, no superiority
  claim); **G5** — 72 h soak waiver is `docs/standing-vps-lab-authorization.md` §9.

Unchanged: `RELEASE_CANDIDATE=false`, `PRODUCTION_READY=false`, `FREEZE=false`,
`RELEASED=false`, `IMPLEMENTATION_COMPLETE=true`,
`CANONICAL_CORPUS_V1_FROZEN=true`; `reachability` and `production` stay
`blocked`; `docs/spec/m5-release-readiness-gate.md` keeps `Status: blocked`.
D083 records the posture and does not execute the release (tag / artifact /
final flag edit is the G13 close-out commit).

### v1 G9 release-engineering pointer (proposal only; no table row or flag change)

**Proposal only.** The internal parts of G9 are recorded in
`docs/release-engineering.md` § “G9 v1 release-engineering evidence
(2026-12-23)” and `docs/release/g9-evidence.json`: aarch64-unknown-linux-gnu
cross-build (cross-compiled on x86_64, package integrity smoke plus
qemu-aarch64-static execution only — not native aarch64 hardware), the
deterministic CycloneDX 1.5 SBOM `docs/release/nekomusume-0.1.0.cdx.json`,
two-build reproducibility metadata at the recorded commit, the no-persistent-state
posture (v1 has no state-schema migration), and the unsigned-artifact status.
Signing-key custody and the publication workflow remain the administrator's
decision. No flag, row, or boundary changes: `RELEASE_CANDIDATE=false`,
`PRODUCTION_READY=false`, `reachability` / `production` stay `blocked`.

### v1 G11 natural-loss pointer (proposal only; no table row or flag change)

**Proposal only.** `docs/bench/g11-natural-loss-20261223.md` records the G11
evidence (loss / delay / blackout shapes over the rafa -> VPS path, injected by
the loopback `impair-proxy` / drop relay), and
`docs/reviews/release-v1-gap-list-20261223.md` §5 carries the status/pointer
update. At `3ed0d94` the shapes found F1/F2/F3 (fixed by D082, PR #34 ->
`4db4177`) and F4 (by-design); the `4db4177` retest (binary `56b335d4...`)
passes F1 5/5, F2 2 positive + a non-AHF negative control (rc=2, as designed),
and F3 4/4 (including the F4 by-design baseline). Boundaries stated in the
document: the loss is injected, not natural public loss; n=1 per shape; the F4
shape degradation remains (the AHF x reliable-udp baseline still fails over to
TCP at the 3 health windows); `udp_noise_response_ignored` occurred 0/12
rounds (covered by probe tests); NAT rebinding is out of scope
(`docs/bench/nat-20261223.md`). No flag, row, or boundary changes:
`RELEASE_CANDIDATE=false`, `PRODUCTION_READY=false`, `FREEZE=false`,
`RELEASED=false`, `reachability` / `production` stay `blocked`.

### v1.0 release declaration (G13, D084)

**Declared at the commit carrying this file** — the merge commit on `main` of the
v1.0 release-declaration PR (T); the `v1.0` tag points at T and does not move.
This is the only N0 vector change: `RELEASED` moves from `false` to `true`.
`IMPLEMENTATION_COMPLETE=true`, `RELEASE_CANDIDATE=false`,
`PRODUCTION_READY=false`, `FREEZE=false` and `CANONICAL_CORPUS_V1_FROZEN=true`
are unchanged; `reachability` and `production` stay `blocked`;
`docs/spec/m5-release-readiness-gate.md` keeps `Status: blocked`. D080's
status-proposal paragraph remains a proposal (not converted into a flag change
by the release).

- Release identity: tag `v1.0` (research/alpha) at T; release notes
  `docs/release/v1.0-release-notes.md` (also the GitHub Release body); decision
  D084 in `docs/decisions.md`.
- Artifacts: x86_64 and cross-compiled aarch64 archives rebuilt from the tag
  tree with `SOURCE_DATE_EPOCH` = T's commit time, unsigned (checksums are not
  signatures); each archive carries `SHA256SUMS`, and the accompanying
  `*.build.json` is written next to the archive; aarch64 is executed only under
  `qemu-aarch64-static` (never on aarch64 hardware); SBOM
  `docs/release/nekomusume-0.1.0.cdx.json`.
- Evidence pointers: `docs/release/v1.0-release-notes.md` (evidence trail),
  `docs/release/g9-evidence.json`, `docs/release-engineering.md` § G9,
  `docs/bench/g11-natural-loss-20261223.md`, `docs/bench/ipv6-20261223.md`,
  `docs/bench/hy2-20261223.md`, `docs/bench/nat-20261223.md`,
  `docs/bench/soak-20261223.md`, `docs/reviews/release-v1-gap-list-20261223.md`.
- Follow-up evidence (T2): `docs/release/v1.0-build-evidence.json` is committed
  after the tag in an evidence-only commit with `built_commit` = T, T's
  committer time as `source_date_epoch`, both targets' archive/binary sha256,
  smoke and qemu notes, the SBOM sha256, and the unsigned status.
- Boundaries unchanged: research/alpha; not an RC; no protocol freeze; not
  production-ready; no external security audit.
