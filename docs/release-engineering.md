# Era-4 K: bounded packaging and release engineering

**Status:** first packaging slice only. This is not RC, security approval, public-listener approval, or the production gate. The release gate in `docs/spec/m5-release-readiness-gate.md` remains blocked.

## Supported package targets

The package contract declares Linux GNU targets `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`. This slice builds and executes the package smoke only on the native VPS target recorded in `docs/release/first-build-evidence.json`. The aarch64 declaration means the archive layout is supported; cross-build and execution evidence is still required before distributing an aarch64 artifact. Other targets fail closed.

Requirements are Rust/Cargo from the locked workspace plus GNU `tar`, `gzip`, and `sha256sum`. Build from a clean, exact commit:

```sh
BUILD_OUTPUT=$(mktemp -d)
trap 'rm -rf "$BUILD_OUTPUT"' EXIT
SOURCE_DATE_EPOCH=$(git show -s --format=%ct HEAD) OUT="$BUILD_OUTPUT/dist-a" scripts/release/build-package.sh
SOURCE_DATE_EPOCH=$(git show -s --format=%ct HEAD) OUT="$BUILD_OUTPUT/dist-b" scripts/release/build-package.sh
sha256sum "$BUILD_OUTPUT"/dist-a/*.tar.gz "$BUILD_OUTPUT"/dist-b/*.tar.gz
```

Before querying build metadata or creating output, the script rejects staged changes, unstaged tracked changes, and non-ignored untracked files, so emitted `git_commit` provenance names source state equal to HEAD. Ignored generated paths such as `target/` and repository-root `dist/` do not make a clean checkout unbuildable. The script then uses `Cargo.lock`, disables incremental compilation, normalizes archive order/owner/group/mtime, suppresses gzip timestamps, and emits `*.build.json`. Equal archive hashes are evidence for the same source, toolchain, target and environment—not a promise across different compiler/linker versions.

## Package smoke and permissions

```sh
scripts/release/smoke-package.sh dist-a/nekomusume-*.tar.gz
```

The smoke validates the complete expected archive shape before extraction, rejects absolute/traversal paths and non-regular members (including links and special files), extracts without archive ownership or permission inheritance, verifies `SHA256SUMS`, requires mode `0755` for the executable and `0644` for documentation, then runs secret-free `capabilities --json` when target equals host. Synthetic adversarial archive regressions are wired into `scripts/check.sh`. On Unix, the CLI creates identities atomically as new regular files with exact mode `0600` before private bytes are written, independent of caller umask; existing identities are opened with no-follow/close-on-exec flags and validated/read through the same descriptor. Reload accepts only regular owner-only files and rejects insecure paths without modifying them; the advertised multistream command now reuses the same descriptor-bound existing-identity reader and continues to require an existing identity rather than generating one. Exact multistream path/config validation is retained in [`local-multistream-identity-1648dfd-20260909.md`](local-multistream-identity-1648dfd-20260909.md). Server/client, failover/endpoint-rebind, and periodic server/client deterministic trust, bind/address, and payload configuration is validated before automatic identity creation, so such rejected commands leave a nonexistent identity path absent; network bind/connect failure remains a separate runtime boundary. The cross-command ordering repair and focused ordinary/failover/endpoint-rebind rejection matrix are anchored by exact `aefd49f` developer-local validation. The canonical `failover --role server|client` entry point reuses the existing bounded failover implementations; its positive loopback route and packaged invalid-role side-effect check are retained in [`local-canonical-failover-f2d2e8c-20260909.md`](local-canonical-failover-f2d2e8c-20260909.md). Operators must never package, copy, log, or overwrite an existing identity. Exact-tree path validation is retained in [`local-identity-security-0e664d6-20260909.md`](local-identity-security-0e664d6-20260909.md); the prior native packaged smoke remains in [`local-identity-security-749976f-20260909.md`](local-identity-security-749976f-20260909.md).

Current deterministic CLI tests cover externally emitted signal-driven `READY -> DRAINING -> STOPPED` lifecycle and same-address rebind after shutdown for bounded TCP and UDP servers at exact `7cebe6b`. The prior exact-`14be1c8` installed-package attempt remains an incomplete orchestration negative; the single changed-hypothesis exact-`7cebe6b` VPS invocation is separately anchored by its sanitized result and provenance erratum.

## Install, upgrade, rollback

Use a dedicated unprivileged service account and a root-owned installation directory. Keep identity/state outside the archive (for example `/var/lib/nekomusume`, directory `0700`, identity `0600`). Never place identities below `/opt/nekomusume/releases`.

```sh
# after package smoke; VERSION names the extracted archive directory
sudo install -d -o root -g root -m 0755 /opt/nekomusume/releases
sudo cp -a --no-preserve=ownership "$VERSION" /opt/nekomusume/releases/
sudo chown -R root:root /opt/nekomusume/releases/"$VERSION"
sudo find /opt/nekomusume/releases/"$VERSION" -type d -exec chmod 0755 {} +
sudo find /opt/nekomusume/releases/"$VERSION" -type f -exec chmod 0644 {} +
sudo chmod 0755 /opt/nekomusume/releases/"$VERSION"/bin/neko-cli
sudo ln -sfn /opt/nekomusume/releases/"$VERSION" /opt/nekomusume/current
```

For upgrade, fully smoke the new archive, install it as a new immutable version directory, stop the bounded process if one was explicitly started, save `readlink /opt/nekomusume/current`, atomically switch the symlink, and run `capabilities --json`. Do not migrate or regenerate identity files during package upgrade.

For rollback, stop the explicitly managed process, atomically point `current` to the saved prior release directory, and rerun capabilities/package smoke. If state format ever changes, a separately reviewed backward-compatibility and backup procedure is required; this slice defines no state migration. Remove an old release only after rollback observation, and never recursively remove the external state/identity path.

## Current-tree revalidation

Exact `b1b2552` aligns help, human capabilities and JSON capabilities with the canonical executable inventory, keeps failover aliases explicit, and removes a fixed-port collision from the stable local gate. Its complete local exact-tree chain passed stable checks, clean-tree validation, reproducibility, and native x86_64 package execution. See [`local-package-smoke-b1b2552-20260909.md`](local-package-smoke-b1b2552-20260909.md); exact `5e68ad6` remains coarser historical evidence. This is developer local release-tool evidence, not independent review or release approval.

Exact `f19ad28` was rebuilt twice with identical archive identity and exercised through isolated authenticated TCP/UDP package smokes plus a same-tree immutable-directory symlink switch/rollback. See [`package-operator-current-tree-f19ad28-20260909.md`](package-operator-current-tree-f19ad28-20260909.md). This supplements rather than replaces the historical distinct-version N5 A→B→A evidence.

Exact `a9928c8` was then installed in a dedicated temporary path on the self-owned VPS and exercised once over authenticated TCP and once over authenticated UDP, with installed-binary hash verification and verified remote cleanup. See [`package-operator-vps-a9928c8-20260909.md`](package-operator-vps-a9928c8-20260909.md). This remains bounded self-owned VPS evidence, not public reachability, release, or production evidence.

A separate bounded rehearsal used genuinely different exact-tree packages in the sequence `91a735c -> dc90c5f -> 91a735c`, retained external temporary identity/state for the bounded probe contract, returned the selected release to A, and verified cleanup. See [`package-operator-distinct-version-91a735c-dc90c5f-20260909.md`](package-operator-distinct-version-91a735c-dc90c5f-20260909.md). It does not establish arbitrary state-schema compatibility or production upgrade policy.

## G9 v1 release-engineering evidence (2026-12-23, D083 G9 follow-up)

This section is the internal part of the G9 gap in
[`docs/reviews/release-v1-gap-list-20261223.md`](reviews/release-v1-gap-list-20261223.md)
("rollback / reproducible metadata"). Exact hashes, tool versions and
per-artifact command results are recorded in
[`docs/release/g9-evidence.json`](release/g9-evidence.json); that file is the
machine-readable record, this section is its reader summary. Everything here
is internal self-challenge and developer-local evidence, not independent
review, not a release approval, and not a production claim.

### aarch64-unknown-linux-gnu: cross-compiled, qemu-user executed only

- **How it is built.** On the x86_64 host: `rustup target add
  aarch64-unknown-linux-gnu`, Debian/Ubuntu `gcc-aarch64-linux-gnu` (linker)
  and `qemu-user-static` (execution), then the unchanged
  `scripts/release/build-package.sh` with
  `TARGET=aarch64-unknown-linux-gnu` and
  `CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc`. No
  source or script change is needed for the cross build; `check-clean-source.sh`
  still gates on an exact clean commit.
- **What is claimed.** The archive has the exact v1 package layout and the
  same mode/checksum smoke as x86_64 (`scripts/release/smoke-package.sh` runs
  its full integrity and permission validation and then stops with
  `integrity/mode smoke passed; execution skipped for target=aarch64-unknown-linux-gnu
  host=x86_64-unknown-linux-gnu` because target != host). The extracted binary
  is an `ELF 64-bit LSB pie executable, ARM aarch64`; under
  `qemu-aarch64-static -L /usr/aarch64-linux-gnu` it runs
  `capabilities --json` (`"schema":"nekomusume.capabilities.v1"`,
  `"target_arch":"aarch64"`, `"secret_free":true`) and the bounded loopback
  fixture `lab --scenario reliable-udp --rounds 4 --json` (`"ok":true`).
- **What is NOT claimed.** The aarch64 artifact was **not executed on aarch64
  hardware**; qemu-user-static is user-mode instruction emulation, not a
  kernel/architecture conformance test, not a performance measurement, and not
  a WAN or real-network result. Cross-compiled from the same exact commit and
  toolchain as the x86_64 package; reproducibility across different
  compiler/linker versions remains open (see below).

### SBOM

- **Generator.** `scripts/release/generate-sbom.py` reads
  `cargo metadata --locked --format-version 1` and emits deterministic
  CycloneDX 1.5 JSON: every package pinned in `Cargo.lock` (workspace members
  and registry crates) with name, version, purl `pkg:cargo/<name>@<version>`,
  the crate's verbatim `Cargo.toml` license string under `license.name`, and
  the resolved `dependsOn` graph. No timestamp, host path, serial number or
  tool path is emitted, so regeneration on another machine is byte-identical
  (checked with `--check` on a second host; wired into `scripts/check.sh`).
- **Committed artifact.** `docs/release/nekomusume-0.1.0.cdx.json`
  (79 components, CycloneDX 1.5, sha256
  `38e731292161c3f175fbbc6042fb24f6fce4af9d69f3bb0bf7a7d630e813bc56`; the same
  sha256 was produced on two hosts). Regenerate/verify:

```sh
python3 scripts/release/generate-sbom.py --output docs/release/nekomusume-0.1.0.cdx.json
python3 scripts/release/generate-sbom.py --check  docs/release/nekomusume-0.1.0.cdx.json
```

- **Boundary.** The SBOM describes the locked crate graph; it does not
  enumerate OS/system libraries linked dynamically against glibc, and it is
  not a vulnerability scan or a CVE attestation.

### Reproducible metadata

At recorded commit `f6b0406` (`SOURCE_DATE_EPOCH=1798041215`, rustc 1.98.0
`88d9e12ae`, aarch64 linker `aarch64-linux-gnu-gcc` 13.3.0, GNU tar 1.35,
gzip 1.12) each target was built twice from the same clean tree:

| target | archive sha256 | binary sha256 | two builds equal |
|---|---|---|---|
| x86_64-unknown-linux-gnu | `d07400343b35ce417e954df02ba6851d4e0e97e1546d47f5ee14d1b269046efe` | `6b6812c47e5ac7d2967fd8078fef089f43bd3a9a3f3877a2fa6586b6fcb2d99f` | yes |
| aarch64-unknown-linux-gnu | `aefb57cf3c5c97c7bc1768a37669a76485100fdcab7438785ee69d8c16bffe5a` | `a70a746b2c3d3920ebb99f62375b0b85ea945e8d8243a6a941c77fcd9c098d63` | yes |

- `scripts/release/reproducibility-test.sh` on that commit:
  `package-reproducibility-ok archive_sha256=d0740034…` (two clean
  `build-package.sh` runs, equal hash, partial-tar/regression checks passed).
- Both `*.build.json` files record `schema: nekomusume.release-build-evidence.v1`,
  `git_commit`, `source_date_epoch`, `archive_sha256`, `binary_sha256`, and the
  claim string "bounded research package; not an RC; production remains blocked".
- Equal hashes are evidence for the same source, toolchain, target and
  environment only; cross-environment (different rustc/container) reproducibility
  and pinned compiler/linker provenance remain open.

### state-schema migration

**v1 has no persistent state and therefore no state-schema migration.** The
only on-disk data the CLI owns is identity key files (created atomically,
mode 0600, owner-only, never packaged); upgrade and rollback replace an
immutable version directory plus an atomic `current` symlink switch and
explicitly do not migrate, transform, or regenerate identity files. There is
no database, journal, or session state carried across binary versions, so no
migration or backward-compatibility procedure exists for v1.

### Signing and publication

**v1 artifacts are unsigned.** SHA256SUMS in the archive and the evidence
`*.build.json` are integrity checksums, not signatures: anyone who can rewrite
the archive can rewrite them. Signing-key custody, the signing step and the
publication channel remain the administrator's decision (D083 / G9 pending
maintainer decision); the operator does not self-sign or represent checksums
as signatures.

## Honest remaining K

- aarch64: cross-build + package integrity smoke + qemu-user-static execution
  evidence is recorded above (G9, 2026-12-23); execution on native aarch64
  hardware, and aarch64 real-network/loss results, remain open;
- pinned compiler/linker/container provenance and cross-environment reproducibility;
- signed checksums, signing-key custody, and publication workflow (administrator decision);
- installed-package VPS SIGTERM, listener release, and same-port restart/rebind evidence is recorded for exact `7cebe6b`: the changed-hypothesis run completed the bounded TCP and UDP lifecycle with ordered `READY -> DRAINING -> STOPPED`, same-port authenticated restart exchanges, and verified cleanup; this remains operator evidence, not daemon/service-manager, release, or production approval;
- service-manager sandboxing, least-privilege runtime profile, upgrade/state compatibility tests;
- independent security/release review and all blocked M5 WAN/production gates.
