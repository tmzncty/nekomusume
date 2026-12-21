# UDP to warm TCP on isolated Linux networks

The regression checks whether a bounded Session finishes on TCP when a UDP
datagram or delivery acknowledgement goes missing. It uses two disposable
network namespaces, a virtual Ethernet pair and one local binary. It never
needs a VPS, a host firewall change or an existing identity.

## Reproduce

Run from a clean checkout with Rust stable, Linux user and network namespaces,
Python 3.12+, util-linux, iproute2, IPv6 and IPv4 iptables with the statistic
and limit matches. The command uses a trusted binary built from the checkout.
Do not substitute an unverified download.

```sh
cargo test --locked -p neko-cli --test probe warm_failover_survives_datagram_loss_on_both_ip_families
cargo build --locked --release -p neko-cli
unshare -Urn python3 scripts/bench/isolated-warm-failover.py target/release/neko-cli
```

The Rust regression uses an independent loopback relay. It discards an
encrypted data datagram on IPv4 and IPv6. A third run withholds delivery
acknowledgements. Neither application receives a fault flag in those tests.

The Python runner creates a fresh network for each case and prints a single
JSON result after all four pass. It discards temporary identities and logs.
To verify a locally built package, pass the extracted `bin/neko-cli` path
instead. An environment lacking namespace or packet-filter support should
report the setup failure. Do not run the firewall rules on the host.

## What failed and what changed

In an external ACK-loss trial the receiver reported success after only
32 of 48 bytes. The sender had retained record zero because the UDP ACK
never arrived. The receiver had counted its own ACK send as proof that
the sender would skip that record on TCP. It stopped after two replays.

The receiver now checks the first authenticated TCP byte offset, then
requires contiguous replay through the agreed end of the range. The same
Session runtime handles duplicates. A reserved migration-back record stays
outside this range. The receiver checks delivered bytes before reporting
success. The sender checks its confirmed watermark and counts actual UDP
confirmations separately from TCP replay. The wire format is unchanged.

TCP negotiation uses a bounded setup phase shared by the warm and cold paths.
The client uses separate budgets for the UDP acknowledgement wait, TCP setup
and TCP replay. Its duration option is not an end-to-end wall-clock bound.
A cold fallback can start after the UDP wait and health windows have elapsed.
The server needs an enclosing deadline long enough for the entire trial.

## Package observations

An x86-64 Linux package from `9ef9d014ce8eef5fe1df00cb8135e285962fc863`
was built with Rust 1.100.1. The extracted binary SHA-256 was
`8a8a7e0d9d6c32903f90e3599f84d0554055068c92c649d12e567edf67bb1ca4`.
Rebuilding from `01af251` with rustc 1.98.0 produced archive SHA-256
`e7284681f6e2d3ce26311215937c2c7dd628cedb0c4f32ac6e9bf3196954dba4` and
binary SHA-256 `a9abe059d0858a1866e7bf9ad714146f6ffc9bcf0b630299f6e4896c6e937f89`;
the archive hash also matches the package reproducibility self-check. The
binary hash differs from the 1.100.1 build because of the toolchain, not
because reproducibility failed — compare hashes only within one toolchain.
Three trials per case used UDP 40081, TCP 40080, a 6-second client duration,
a 15-second server duration, three 16-byte synthetic records and automatic
warm failover. The packaged binary completed all 12 trials. Each receiver
reported the expected 48 bytes. The checked-in runner also passed a separate
four-case run against that binary.

| Fault | Kernel drops per trial | UDP confirmed | TCP replays | Median start to decision | Median decision to first resumed ACK |
| --- | ---: | ---: | ---: | ---: | ---: |
| IPv4 data loss | 1 | 1 | 2 | 3547 ms | 44 ms |
| IPv4 second delivery ACK lost | 1 | 1 | 2 | 3558 ms | 44 ms |
| IPv4 all application ACKs lost | 2 | 0 | 3 | 9446 ms | 44 ms |
| IPv6 application replies cease after one ACK | — | 1 | 2 | 3554 ms | 45 ms |

The IPv4 cases drop incoming packets in the receiving namespace. The last
case uses the server's explicit reply-cessation option. For external loss the
server's default `controlled_udp_stop` label describes its configured mode.
Use the client's health events, promotion timing, ACK counts, kernel counters
and the receiver's byte check together to identify what happened.

The synthetic records have identical contents. These observations cover
counts, ordered offsets and the final byte sequence for this fixture.
They do not establish arbitrary application delivery, healthy-path longevity,
NAT changes, Internet latency, recovery from a host restart, independent
security review or [release readiness](../spec/m5-release-readiness-gate.md).
