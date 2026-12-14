#!/usr/bin/env python3
"""Offline SBOM generator for Portico Rust (stdlib only).

Reads Cargo.lock, enriches every package with the licence declared by the crate
manifest already unpacked in the local registry cache, and writes a CycloneDX
1.5 JSON document. Nothing is fetched: only files inside the build's own
CARGO_HOME are read, so the result is reproducible on an isolated machine.

Usage:
    python tools/sbom.py --lock Cargo.lock --cargo-home .cargo-local --out docs/SBOM.cdx.json
"""

from __future__ import annotations

import argparse
import io
import json
import sys
import tarfile
import tomllib
from pathlib import Path


def load_lock(path: Path) -> list[dict]:
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    packages = data.get("package", [])
    if not packages:
        raise SystemExit("Cargo.lock has no [[package]] entries")
    return packages


def declared_license(package: dict, workspace_license: str | None = None) -> str | None:
    value = package.get("license")
    if isinstance(value, dict) and value.get("workspace"):
        return workspace_license
    if value:
        return str(value)
    if package.get("license-file"):
        return "file:" + str(package["license-file"])
    return None


def workspace_license(workspace_root: Path) -> str | None:
    try:
        root = tomllib.loads((workspace_root / "Cargo.toml").read_text(encoding="utf-8"))
    except (tomllib.TOMLDecodeError, OSError):
        return None
    return ((root.get("workspace") or {}).get("package") or {}).get("license")


def manifest_package(manifest: Path) -> dict:
    try:
        return tomllib.loads(manifest.read_text(encoding="utf-8", errors="replace")).get("package") or {}
    except (tomllib.TOMLDecodeError, OSError):
        return {}


def archive_package(archive: Path) -> dict:
    try:
        with tarfile.open(archive, "r:gz") as tar:
            member = next(
                (m for m in tar.getmembers() if m.name.count("/") == 1 and m.name.endswith("/Cargo.toml")),
                None,
            )
            if member is None:
                return {}
            raw = tar.extractfile(member)
            if raw is None:
                return {}
            with io.TextIOWrapper(raw, encoding="utf-8", errors="replace") as fh:
                return tomllib.loads(fh.read()).get("package") or {}
    except (tarfile.TarError, tomllib.TOMLDecodeError, OSError):
        return {}


def licence_index(cargo_home: Path, workspace_root: Path) -> dict[tuple[str, str], str]:
    """Maps (name, version) to the licence declared by its own manifest."""
    index: dict[tuple[str, str], str] = {}
    ws_license = workspace_license(workspace_root)

    def remember(package: dict, licence: str | None) -> None:
        name, version = package.get("name"), package.get("version")
        if name and version:
            index.setdefault((name, str(version)), licence or "UNKNOWN")

    # Workspace members carry no `source` in the lock, so read their manifests.
    for manifest in sorted(workspace_root.glob("crates/*/Cargo.toml")):
        package = manifest_package(manifest)
        remember(package, declared_license(package, ws_license))
    # Unpacked registry sources.
    for registry in (cargo_home / "registry" / "src").glob("*"):
        for crate in registry.glob("*"):
            manifest = crate / "Cargo.toml"
            if manifest.is_file():
                package = manifest_package(manifest)
                remember(package, declared_license(package, ws_license))
    # Archives of crates resolved for other targets but never unpacked here.
    for registry in (cargo_home / "registry" / "cache").glob("*"):
        for archive in registry.glob("*.crate"):
            name, _, version = archive.name.removesuffix(".crate").rpartition("-")
            if not name or not version or (name, version) in index:
                continue
            package = archive_package(archive)
            if package:
                remember(package, declared_license(package, ws_license))
    return index


def build(lock: Path, cargo_home: Path, workspace_root: Path) -> tuple[dict, dict]:
    packages = load_lock(lock)
    licences = licence_index(cargo_home, workspace_root)
    components = []
    missing = []
    for p in packages:
        name, version = p["name"], p["version"]
        component: dict = {
            "type": "library",
            "name": name,
            "version": version,
            "purl": f"pkg:cargo/{name}@{version}",
            "scope": "required",
        }
        source = p.get("source")
        if source:
            component["externalReferences"] = [{"type": "distribution", "url": source}]
        checksum = p.get("checksum")
        if checksum:
            component["hashes"] = [{"alg": "SHA-256", "content": checksum}]
        expression = licences.get((name, version))
        if expression and expression != "UNKNOWN":
            component["licenses"] = [{"license": {"expression": expression}}]
        else:
            component["licenses"] = [{"license": {"name": "UNKNOWN"}}]
            missing.append(f"{name} {version}")
        components.append(component)
    components.sort(key=lambda c: (c["name"], c["version"]))
    doc = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "tools": [{"vendor": "Portico Rust", "name": "tools/sbom.py"}],
            "component": {
                "type": "application",
                "name": "portico-rust",
                "version": "0.1.0-alpha.1",
            },
        },
        "components": components,
    }
    stats = {
        "packages": len(packages),
        "with_license": len(packages) - len(missing),
        "unknown_license": len(missing),
        "missing": missing,
    }
    return doc, stats


def main() -> int:
    ap = argparse.ArgumentParser(description="Offline CycloneDX SBOM from Cargo.lock")
    ap.add_argument("--lock", default="Cargo.lock")
    ap.add_argument("--cargo-home", default=".cargo-local")
    ap.add_argument("--root", default=".", help="workspace root holding crates/*/Cargo.toml")
    ap.add_argument("--out", default="docs/SBOM.cdx.json")
    args = ap.parse_args()
    doc, stats = build(Path(args.lock), Path(args.cargo_home), Path(args.root))
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(stats, ensure_ascii=False))
    if stats["missing"]:
        print("UNKNOWN LICENCES:", ", ".join(stats["missing"][:20]), file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())