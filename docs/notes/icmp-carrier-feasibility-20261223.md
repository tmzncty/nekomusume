# ICMP carrier feasibility — one-page memo (2026-12-23)

**Question (maintainer): can ICMP actually carry data? And why is it in the
picture at all?**

**Position (maintainer, 2026-12-23): "这个东西讲的就是存活，所以我才把 ICMP 加进去，
只要能活着，那就真的能传输。"**

Survival is Nekomusume's core goal, and multi-carrier is the necessary shape of
that road: **UDP primary, TCP fallback, ICMP as the last resort**. ICMP is
therefore not ruled out by ambition — it is a **Tier-1 "last-resort" carrier on
the post-v1 roadmap: opt-in, experimental, explicit flag, disabled by default**.
It is not a v1 default capability and not a v1 release blocker. Adopting ICMP as
a v1 default is still not recommended today, for the concrete reasons below
(privileges, rate limiting/drops, middleboxes, MTU, tunnel detection) — those
facts are unchanged and stated as facts.

## 1. Technical feasibility (yes, with conditions)

- **ICMP Echo request/reply** (IPv4 type 8/0, IPv6 type 128/129) carries an
  arbitrary payload, and the responder echoes it back. Two peers that can ping
  each other can therefore exchange opaque bytes as request payloads and reply
  payloads. This is the classic "ICMP tunnel": a real, long-known technique.
- **Privileges are the first constraint.**
  - Linux raw socket (`AF_INET`, `SOCK_RAW`, `IPPROTO_ICMP`) requires
    `CAP_NET_RAW` (normally root).
  - Linux unprivileged "ping socket" (`SOCK_DGRAM`, `IPPROTO_ICMP`) is gated by
    `net.ipv4.ping_group_range`; on many distributions the default range is
    empty (disabled) and has to be changed by an administrator. The kernel
    rewrites the ICMP identifier, and the socket is restricted to Echo
    request/reply, so it cannot receive other ICMP types.
  - Windows requires administrator rights for raw sockets; the supported API is
    `IcmpSendEcho`-style, not a general socket.
  - So "ICMP carrier" is a privileged or administrator-configured feature on
    the desktops/servers this project runs on — not a drop-in fallback.
- **Payload size is MTU-bound, like any IP payload.** An Echo payload is what
  remains after the IP + ICMP headers; the practical usable size is around the
  path MTU and drops sharply when a middlebox fragments or drops large ICMP.
  There is no gain over UDP in payload budget.
- **No reliability, no ordering, no congestion control.** ICMP provides none
  of them; a Session over ICMP would still need the same recovery and
  congestion machinery as UDP, plus its own framing on top of the Echo payload.

## 2. Real-world constraints

- **Rate limiting and filtering.** Many networks and providers rate-limit or
  drop ICMP Echo (frequently to a few packets per second, sometimes to zero).
  A carrier that needs sustained packet-per-second throughput is a poor fit.
  As a *last resort* that carries low-volume liveness/control traffic when UDP
  and TCP are both gone, a low rate limit is less fatal — but it is still a
  throughput ceiling, not a free path.
- **Middlebox and policy behaviour.** ICMP is often treated as diagnostic
  traffic by firewalls, NAT and polices; behaviour varies by hop and can change
  over time. NAT mapping for ICMP is identifier-based, not port-based, which is
  its own mapping/reachability problem.
- **MTU / PMTU interaction.** ICMP is also the mechanism used to report
  "fragmentation needed" / "packet too big". Sending data as ICMP while relying
  on ICMP for PMTU feedback mixes data and signalling; the project already has
  a firm rule here: **unauthenticated ICMP is not a trust input** (D067 —
  PLPMTUD raises the confirmed MTU only on an authenticated probe ACK, never on
  ICMP).
- **Detection.** ICMP echo with large or non-trivial payloads is a well-known
  tunnelling signature. It is exactly the kind of traffic appearance this
  project has said it will not optimise for before a reproducible failure class
  requires it (`docs/carrier-architecture.md` §8.2).
- **Nothing in this repository tests any of it.** There is no ICMP socket,
  parser, framing or evidence in `crates/`; the only ICMP-related evidence is
  the isolated netns ICMP netem scenario and the D067 rule that ICMP is not a
  trust input.

## 3. Repository and governance state

- `docs/carrier-architecture.md` lists ICMP Echo as a **Tier 1 experimental /
  last-resort** research entry, not a commitment.
- `docs/standing-vps-lab-authorization.md` §5 lists "把 ICMP/ICMPv6 当作自定义
  carrier、raw-socket carrier 或其他需要特殊 capability 的实验" as requiring a
  new explicit authorization; ordinary `ping` reachability reads are diagnostic
  metadata only.
- D067 (`docs/decisions.md`): PLPMTUD never trusts unauthenticated ICMP.
- Maintainer 2026-12-23 positioning: survival is the core goal, therefore
  multi-carrier (UDP / TCP / ICMP last resort) is the road; ICMP sits on the
  post-v1 roadmap as an opt-in experimental tier-1 last-resort carrier, default
  off, not a v1 default and not a v1 release blocker.
- D067 stands: if an ICMP carrier is built, the ICMP payload must carry the
  same authenticated record (`V1-5`) — ICMP is a transport, never a way around
  authentication, and unauthenticated ICMP is never a trust input.

## 4. Minimal spike plan (post-v1, opt-in, bounded — not implemented here)

A bounded feasibility spike, deliberately smaller than a carrier:

1. **Topology:** one host loopback/netns first, then two owned endpoints (own
   VPS) under the standing authorization with the ICMP-specific explicit
   authorization added; no third-party targets.
2. **Wire:** ICMP Echo request carries a payload that is exactly one sealed
   record (`V1-5.4`); the reply carries one sealed record in the same way. No
   new unauthenticated path; the record's own Noise authentication and replay
   window apply unchanged. D067 stays: ICMP fields (identifier, sequence, TTL,
   PTB) are never trust inputs.
3. **Privilege paths, both measured:**
   a. `CAP_NET_RAW` raw socket (`SOCK_RAW`, `IPPROTO_ICMP`);
   b. unprivileged ping socket (`SOCK_DGRAM`, `IPPROTO_ICMP`) with
      `net.ipv4.ping_group_range` configured by the administrator (record the
      kernel-rewritten identifier behaviour).
4. **Shape:** explicit opt-in flag (default off), bounded counts/duration and
   bounded payload size (Echo payload ≤ record budget, path-MTU-aware), one
   owner, no daemon, no listener beyond the bounded run.
5. **Evidence to record:** reachability per family (IPv4/IPv6), payload ceiling,
   sustained rate vs ICMP rate limit, middlebox observations, privilege mode
   used, and cleanup residue. Separate from the v1 gate.
6. **Exit rule:** if the spike shows a usable bounded last-resort path, a new
   numbered decision decides whether it becomes an experimental carrier.

## 5. Recommendation

1. **v1: not a default carrier, not a binding surface.** No v1 clause, no
   conformance requirement, no release blocker. v1's "survival" = the same
   Session surviving a carrier change (UDP ↔ TCP), which is implemented and
   measured (`V1-9.4`; the claim is `V1-1.8`). ICMP and failover-path endpoint promotion are both
   post-v1 roadmap items (ICMP here; endpoint promotion in `V1-9.6.2`).
2. **Post-v1 roadmap: ICMP as Tier-1 last-resort carrier** — opt-in,
   experimental, explicit flag, default off — via the bounded spike above and a
   new numbered decision before any code.
3. **Never** use ICMP-derived information (PTB, echo replies, TTL) as a trust
   input for MTU, path validation, or delivery evidence (D067 stands), and
   never let ICMP bypass the authenticated record.
4. **No host network reconfiguration** (maintainer: "别把我网络关了就行"):
   an ICMP (or any) experiment adds only an explicit inbound port-forward/allow
   for its own listener; it does not modify the user's production network
   configuration — no route/DNS/DHCP/NAT rule changes, no transparent proxy, no
   global traffic hijack (`V1-1.10`, D081).
