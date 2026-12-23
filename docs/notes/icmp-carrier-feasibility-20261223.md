# ICMP carrier feasibility — one-page memo (2026-12-23)

**Question (maintainer): can ICMP actually carry data?**

**Conclusion: yes technically, but v1 does not adopt it as a carrier.** It stays
outside the v1 contract (D080 §12, D081), may be explored later as an explicit
opt-in experimental spike, and is not a release blocker.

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
- Maintainer 2026-12-22 authorized the v1 freeze work generally. That
  authorization does not turn ICMP into a v1 feature; a separate explicit
  decision would be needed before any ICMP carrier spike.

## 4. Recommendation

1. **Not a v1 carrier.** No v1 clause, no conformance requirement, no release
   blocker. Recorded as a v1 non-commitment (D080 §12, D081).
2. **If investigated later, an explicit opt-in experimental spike only**, with
   these preconditions before any code:
   - a new numbered decision naming the privilege model (root/`CAP_NET_RAW` or
     `ping_group_range`), the platforms (Linux only at first) and the scope
     (own endpoints only, bounded, loopback/netns first);
   - the ICMP payload must carry the same authenticated record (§5 of the v1
     specification) — no new unauthenticated path, no trust in ICMP fields;
   - a stated assumption that the network may drop or rate-limit ICMP, and a
     fail-closed behaviour when it does;
   - its own evidence record (reachability, payload ceiling, sustained rate,
     middlebox behaviour), separate from the v1 gate.
3. **Never** use ICMP-derived information (PTB, echo replies, TTL) as a trust
   input for MTU, path validation, or delivery evidence (D067 stands).
