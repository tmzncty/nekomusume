#!/usr/bin/env python3
"""Exercise a trusted local neko-cli in disposable Linux network namespaces."""
import hashlib
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time


def run(*argv):
    return sp.check_output(argv, text=True, timeout=5).strip()


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def event(output, name):
    matches = [json.loads(line) for line in output.splitlines() if f'"event":"{name}"' in line]
    require(len(matches) == 1, f"expected one {name} event")
    return matches[0]


def setup(peer, ipv6):
    local_ns = os.readlink("/proc/self/ns/net")
    remote_ns = f"/proc/{peer.pid}/ns/net"
    deadline = time.monotonic() + 2
    while os.readlink(remote_ns) == local_ns:
        require(time.monotonic() < deadline, "peer namespace unavailable")
        time.sleep(0.01)
    remote = ["nsenter", "-t", str(peer.pid), "-n"]
    run("ip", "link", "add", "neko-a", "type", "veth", "peer", "name", "neko-b")
    run("ip", "link", "set", "dev", "neko-b", "netns", str(peer.pid))
    hosts = ["fd00:771::1", "fd00:771::2"] if ipv6 else ["10.203.0.1", "10.203.0.2"]
    for prefix, name, ip in zip([[], remote], ["neko-a", "neko-b"], hosts):
        run(*prefix, "ip", "link", "set", "lo", "up")
        run(*prefix, "ip", "link", "set", name, "up")
        run(*prefix, "ip", "addr", "add", ip + ("/64" if ipv6 else "/30"),
            "dev", name, *(["nodad"] if ipv6 else []))
    return remote, hosts[1]


def trial(binary, case):
    # Even a direct call must enter a fresh network namespace before ip or
    # iptables. No host interfaces, routes, named namespaces or sudo.
    os.unshare(os.CLONE_NEWNET)
    with tempfile.TemporaryDirectory() as td:
        os.environ["XTABLES_LOCKFILE"] = td + "/lock"
        peer = sp.Popen(["unshare", "-n", "sleep", "35"])
        server = None
        try:
            ipv6 = case == "ipv6-cessation"
            remote, host = setup(peer, ipv6)
            address = f"[{host}]" if ipv6 else host
            fault = []
            if ipv6:
                fault = ["--cease-udp-replies-after", "1"]
            else:
                # INPUT drops silently. OUTPUT rejection can instead generate
                # a synchronous send error, which is a different experiment.
                side = remote if case == "data" else []
                direction = "--dport" if side else "--sport"
                rule = [*side, "iptables", "-A", "INPUT", "-p", "udp", direction, "40081"]
                if case == "all-acks":
                    # Only allow negotiation and Noise responses.
                    run(*rule, "-m", "limit", "--limit", "1/hour", "--limit-burst", "2", "-j", "ACCEPT")
                    run(*rule, "-j", "DROP")
                else:
                    run(*rule, "-m", "statistic", "--mode", "nth", "--every", "4",
                        "--packet", "3", "-j", "DROP")

            si, ci = td + "/server", td + "/client"
            sk, ck = [run(binary, "keygen", "--identity", p).split("=")[-1] for p in (si, ci)]
            common = ["--count", "3", "--bytes", "16", "--diagnostic",
                      "--experiment-id", "isolated-linux"]
            # File-backed output avoids a pipe blocking one endpoint. The
            # readiness marker is emitted only after both sockets are bound.
            log = Path(td) / "server.log"
            with log.open("w") as stdout:
                server = sp.Popen([
                    *remote, binary, "failover-server", "--identity", si, "--client-key", ck,
                    "--duration", "15", "--udp-bind", address + ":40081",
                    "--tcp-bind", address + ":40080", *common, *fault,
                ], stdout=stdout, stderr=sp.DEVNULL)
            deadline = time.monotonic() + 3
            while b'"event":"start"' not in log.read_bytes():
                require(server.poll() is None and time.monotonic() < deadline, "server startup failed")
                time.sleep(0.01)
            client = sp.run([
                binary, "failover-client", "--identity", ci, "--server-key", sk,
                "--duration", "6", "--addr", host, "--automatic-health-failover", *common,
            ], text=True, capture_output=True, timeout=14)
            require(client.returncode == 0, f"{case} client failed")
            require(server.wait(timeout=16) == 0, f"{case} server failed")
            dropped = None
            if not ipv6:
                rules = run(*side, "iptables", "-L", "INPUT", "-nvx")
                dropped = sum(int(line.split()[0]) for line in rules.splitlines() if "DROP" in line)
                require(dropped == (2 if case == "all-acks" else 1), "unexpected kernel drop count")
            require("udp_health_failed session=7001 generation=1 threshold=3" in client.stdout,
                    "health threshold missing")
            timing = event(client.stdout, "failover_timing")
            require(timing["fallback_class"] == "warm" and
                    timing["readiness_satisfied_us"] <= timing["failure_decided_at_us"] <=
                    timing["new_active_at_us"] <= timing["first_resumed_ack_at_us"],
                    "warm promotion sequence missing")
            counts = event(client.stdout, "failover_accounting")
            expected_udp = 0 if case == "all-acks" else 1
            for key, n in [("udp_confirmed", expected_udp), ("uncertain", 3 - expected_udp),
                           ("replayed", 3 - expected_udp), ("confirmed", 3)]:
                require(counts[key + "_records"] == n and counts[key + "_bytes"] == n * 16,
                        f"{key} accounting mismatch")
            expected = "failover_server_ok session=7001 records=3 application_bytes_total=48 bytes_hex="
            require(expected + "78" * 48 + " " in log.read_text(), "server payload mismatch")
            return dict(case=case, kernel_drops=dropped, confirmed_bytes=48,
                        tcp_replays=counts["replayed_records"],
                        decision_us=timing["failure_decided_at_us"],
                        first_resumed_ack_us=timing["first_resumed_ack_at_us"])
        finally:
            for child in (server, peer):
                if child is not None:
                    if child.poll() is None:
                        child.kill()
                    child.wait(timeout=3)


if __name__ == "__main__":
    if len(sys.argv) != 2 or not hasattr(os, "unshare"):
        sys.exit("Use Linux and Python 3.12+ under unshare -Urn with one local binary path")
    binary = str(Path(sys.argv[1]).resolve(strict=True))
    os.environ.pop("NEKO_MEASUREMENT", None)
    results = [trial(binary, case) for case in ("data", "ack", "all-acks", "ipv6-cessation")]
    print(json.dumps(dict(scope="isolated-linux", cases=results,
                          binary_sha256=hashlib.sha256(Path(binary).read_bytes()).hexdigest())))
