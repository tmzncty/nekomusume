#!/usr/bin/env python3
"""Generate a deterministic CycloneDX 1.5 SBOM for the locked workspace.

The component list and dependency graph come from `cargo metadata --locked`
(offline after `Cargo.lock` is present), so the SBOM names exactly the
versions pinned in `Cargo.lock`. No timestamps, host paths, tool paths or
serial numbers are emitted: regenerating on any machine with the same
`Cargo.lock` produces byte-identical output.

Usage:
  scripts/release/generate-sbom.py --output docs/release/nekomusume-0.1.0.cdx.json
  scripts/release/generate-sbom.py --check docs/release/nekomusume-0.1.0.cdx.json
"""
import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def cargo_metadata():
    cmd = ["cargo", "metadata", "--locked", "--format-version", "1"]
    proc = subprocess.run(
        cmd, cwd=str(ROOT), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True
    )
    if proc.returncode != 0:
        sys.stderr.write(proc.stderr)
        raise SystemExit("cargo metadata --locked failed")
    return json.loads(proc.stdout)


def purl(package):
    return f"pkg:cargo/{package['name']}@{package['version']}"


def build_sbom(metadata):
    packages = metadata["packages"]
    workspace_ids = set(metadata["workspace_members"])
    by_id = {package["id"]: package for package in packages}

    def package_ref(package):
        return purl(package)

    components = []
    for package in sorted(
        packages, key=lambda p: (p["name"], p["version"], p.get("source") or "")
    ):
        component = {
            "type": "library",
            "bom-ref": package_ref(package),
            "name": package["name"],
            "version": package["version"],
        }
        if package["id"] in workspace_ids:
            component["group"] = "nekomusume-workspace"
        elif package.get("source"):
            source = package["source"]
            if source.startswith("registry+"):
                component["scope"] = "required"
            elif source.startswith("git+"):
                component["scope"] = "required"
                component["externalReferences"] = [
                    {"type": "vcs", "url": source[len("git+"):].split("#", 1)[0]}
                ]
        license_text = package.get("license")
        if license_text:
            # Raw crate Cargo.toml string; kept verbatim in `license.name`
            # rather than claiming SPDX-expression validity.
            component["licenses"] = [{"license": {"name": license_text}}]
        components.append(component)

    added = set()
    dependencies = []
    resolve = metadata.get("resolve") or {}
    for node in sorted(resolve.get("nodes", []), key=lambda n: package_ref(by_id[n["id"]])):
        package = by_id[node["id"]]
        ref = package_ref(package)
        if ref in added:
            continue
        added.add(ref)
        depends_on = []
        for dep in node.get("deps", []):
            dep_package = by_id[dep["pkg"]]
            depends_on.append(package_ref(dep_package))
        dependencies.append(
            {
                "ref": ref,
                "dependsOn": sorted(set(depends_on)),
            }
        )
    dependencies.sort(key=lambda d: d["ref"])

    cli = next(p for p in packages if p["name"] == "neko-cli")
    bom = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "tools": {
                "components": [
                    {
                        "type": "application",
                        "name": "nekomusume-generate-sbom",
                        "version": "1",
                    }
                ]
            },
            "component": {
                "type": "application",
                "bom-ref": "nekomusume-workspace",
                "group": "nekomusume-workspace",
                "name": "nekomusume",
                "version": cli["version"],
            },
            "properties": [
                {"name": "nekomusume:sbom:source", "value": "cargo metadata --locked --format-version 1"},
                {"name": "nekomusume:sbom:scope", "value": "Cargo.lock dependency graph (workspace members + registry crates)"},
            ],
        },
        "components": components,
        "dependencies": dependencies,
    }
    return bom


def render(sbom):
    return json.dumps(sbom, indent=2, ensure_ascii=True) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", "-o")
    parser.add_argument("--check", metavar="FILE")
    args = parser.parse_args()
    if not args.output and not args.check:
        parser.error("one of --output or --check is required")
    text = render(build_sbom(cargo_metadata()))
    if args.check:
        target = Path(args.check)
        if not target.is_file():
            raise SystemExit(f"SBOM file missing: {target}")
        if target.read_text(encoding="utf-8") != text:
            raise SystemExit(
                f"SBOM file is stale, regenerate with --output {target}: {target}"
            )
        print(f"sbom check passed: {len(json.loads(text)['components'])} components")
    if args.output:
        out = Path(args.output)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(text, encoding="utf-8", newline="\n")
        print(f"sbom written: {out}")


if __name__ == "__main__":
    main()
