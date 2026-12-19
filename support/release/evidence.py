"""Record offline, per-target Cargo declarations and optional staged NSH checksums."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile

if __name__ == "__main__":
    sys.dont_write_bytecode = True

import release
from inventory import WORKSPACE, dependencies


PACKAGES = {
    "desktop": "cursor-byok-native",
    "server": "cursor-server",
}
MAC_INSTALLERS = {
    "aarch64-apple-darwin": "arm64",
    "x86_64-apple-darwin": "x64",
}
WINDOWS = "x86_64-pc-windows-msvc"
LINUX = "x86_64-unknown-linux-gnu"
STAGED_TARGETS = {*MAC_INSTALLERS, WINDOWS, LINUX}
TARGETS = STAGED_TARGETS | {"aarch64-unknown-linux-gnu"}


def command(root: Path, *arguments: str) -> str:
    try:
        data = subprocess.check_output(
            arguments, cwd=root, stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30,
        )
    except (OSError, subprocess.SubprocessError):
        raise ValueError(f"Unable to inspect {arguments[0]} metadata") from None
    return data.decode("utf-8", errors="replace").strip()


def checkout(root: Path, expected_commit: str | None) -> dict:
    commit = command(root, "git", "rev-parse", "HEAD")
    if not re.fullmatch(r"[0-9a-f]{40}(?:[0-9a-f]{24})?", commit):
        raise ValueError("Invalid Git commit")
    dirty = bool(command(
        root, "git", "status", "--porcelain", "--untracked-files=normal", "--ignore-submodules=none",
    ))
    if expected_commit is not None and (dirty or commit != expected_commit):
        raise ValueError("Staged evidence requires a clean checkout of the expected commit")
    return {"commit": commit, "dirty": dirty}


def toolchain(root: Path) -> dict:
    compiler = command(root, "rustc", "-vV")
    host = re.search(r"^host: ([a-z0-9_-]+)\s*$", compiler, re.MULTILINE)
    if not host:
        raise ValueError("Missing Rust host")
    versions = {"host": host.group(1)}
    for tool, text in (("rustc", compiler), ("cargo", command(root, "cargo", "--version"))):
        match = re.match(rf"{tool} ([0-9]+\.[0-9]+\.[0-9]+(?:-[a-z0-9.-]+)?)(?:\s|$)", text)
        if not match:
            raise ValueError(f"Missing {tool} version")
        versions[tool] = match.group(1)
    return versions


def identity(info: os.stat_result) -> tuple:
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_nlink


def plain_file(path: Path) -> os.stat_result:
    info = path.lstat()
    if path.resolve() != path or not stat.S_ISREG(info.st_mode) or info.st_size == 0:
        raise ValueError("Expected a nonempty regular file without links")
    return info


def fingerprint(directory: Path, name: str) -> dict:
    path = directory / name
    before = plain_file(path)
    digest = hashlib.sha256()
    size = 0
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_BINARY", 0) | getattr(os, "O_NONBLOCK", 0)
    with os.fdopen(os.open(path, flags), "rb") as stream:
        if identity(before) != identity(os.fstat(stream.fileno())):
            raise ValueError("An evidence input changed before opening")
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
            size += len(block)
    if size != before.st_size or identity(before) != identity(plain_file(path)):
        raise ValueError("An evidence input changed while hashing")
    return {"path": name, "bytes": size, "sha256": digest.hexdigest()}


def staged_artifacts(root: Path, version: str, target: str) -> list[dict]:
    if target not in STAGED_TARGETS or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Unsupported staged target or version")
    directory = root / "target/publish" / version
    if directory.resolve() != directory or not directory.is_dir():
        raise ValueError("Missing or linked staging directory")
    prefix = f"cursor-byok-{version}"
    optional = set()
    if target == LINUX:
        required = {prefix + "-linux-x86_64.tar.gz"}
    else:
        platform = "windows-x86_64" if target == WINDOWS else release.macos_platform(target)
        archive = prefix + release.ARTIFACT_SUFFIXES[platform]
        required = {archive, archive + ".sig"}
        if target == WINDOWS:
            optional.add(prefix + "-windows-x64-setup.exe")
        else:
            required.add(f"{prefix}-macos-{MAC_INSTALLERS[target]}.dmg")

    def snapshot() -> dict:
        actual = {path.name for path in directory.iterdir()}
        if not required <= actual <= required | optional:
            raise ValueError("Staging must contain exactly the artifacts for one platform")
        files = {name: plain_file(directory / name) for name in sorted(actual)}
        if any(info.st_nlink != 1 for info in files.values()):
            raise ValueError("Staged artifacts cannot be hard links")
        return {name: identity(info) for name, info in files.items()}

    initial = snapshot()
    artifacts = [fingerprint(directory, name) for name in initial]
    if initial != snapshot():
        raise ValueError("Staging changed during evidence collection")
    return artifacts


def collect(
    root: Path, component: str, target: str | None = None, *, staged: bool = False,
    commit: str | None = None,
) -> dict:
    if component not in PACKAGES or (target is not None and target not in TARGETS):
        raise ValueError("Unsupported component or target")
    if staged != (commit is not None) or (staged and (component != "desktop" or target not in STAGED_TARGETS)):
        raise ValueError("Use --staged and --commit together with an explicit desktop release target")
    source = checkout(root, commit)
    tools = toolchain(root)
    target = target or tools["host"]
    if target not in TARGETS:
        raise ValueError("Unsupported host; supply a supported --target")

    package = PACKAGES[component]
    manifest = f"{WORKSPACE[package]}/Cargo.toml"
    lock = f"{WORKSPACE[package]}/Cargo.lock" if component == "desktop" else "Cargo.lock"
    desktop_manifest = root / "apps/desktop/nsh.json"
    server_manifest = root / "server/Cargo.toml"
    channel_manifest = root / "support/release/channel.json"
    for required_input in (desktop_manifest, server_manifest, channel_manifest):
        plain_file(required_input)
    version = release.app_version(desktop_manifest, channel_manifest)
    srv_version = release.server_version(server_manifest)
    filenames = {
        manifest, lock, "server/Cargo.toml", "apps/desktop/nsh.json",
        "support/release/channel.json", "LICENSE", "THIRD-PARTY-LICENSES.md",
        f".github/release-notes/{version}.md",
    }
    if component != "desktop":
        filenames.add("Cargo.toml")

    def read_inputs() -> list[dict]:
        return [fingerprint(root, name) for name in sorted(filenames)]

    inputs = read_inputs()
    records = dependencies(root, root / manifest, package, target)
    versions = [item["version"] for item in records if item["name"] == package and item["source"] == "workspace"]
    server_versions = [item["version"] for item in records if item["name"] == "cursor-server" and item["source"] == "workspace"]
    if len(versions) != 1 or len(server_versions) != 1 or server_versions[0] != srv_version:
        raise ValueError("Dependency root does not match the selected package")
    artifacts = staged_artifacts(root, version, target) if staged else []
    if (
        inputs != read_inputs()
        or version != release.app_version(desktop_manifest, channel_manifest)
        or srv_version != release.server_version(server_manifest)
        or checkout(root, commit) != source
    ):
        raise ValueError("Checkout or release inputs changed while collecting evidence")
    return {
        "format_version": 1, "mode": "staged" if staged else "workspace",
        "component": component, "package": package, "package_version": versions[0],
        "app_version": version, "source": source, "toolchain": tools, "target": target,
        "inputs": inputs, "artifacts": artifacts,
        "resolution": {"manifest": manifest, "lock": lock, "features": "default", "edges": ["normal", "build"]},
        "dependencies": records,
        "missing_license": [item for item in records if item["license"] is None],
    }


def save(root: Path, report: dict) -> Path:
    base = root / "target/evidence"
    if base.resolve() != base:
        raise ValueError("Evidence directory cannot be linked")
    base.mkdir(mode=0o700, parents=True, exist_ok=True)
    prefix = f"{report['component']}-{report['target']}-"
    directory = Path(tempfile.mkdtemp(prefix=prefix, dir=base))
    if report["artifacts"]:
        with (directory / "SHA256SUMS").open("x", encoding="utf-8", newline="\n") as stream:
            for artifact in report["artifacts"]:
                stream.write(f"{artifact['sha256']}  {artifact['path']}\n")
    with (directory / "evidence.json").open("x", encoding="utf-8", newline="\n") as stream:
        json.dump(report, stream, sort_keys=True, indent=2)
        stream.write("\n")
    return directory.relative_to(root)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("component", choices=sorted(PACKAGES))
    parser.add_argument("--target", choices=sorted(TARGETS), help="Rust target (default: rustc host)")
    parser.add_argument("--staged", action="store_true", help="Verify the CI staging file set")
    parser.add_argument("--commit", help="Full expected Git commit for --staged")
    args = parser.parse_args()
    if sys.version_info < (3, 9):
        parser.error("Python 3.9 or newer required")
    try:
        report = collect(release.ROOT, args.component, args.target, staged=args.staged, commit=args.commit)
        path = save(release.ROOT, report)
    except (OSError, RuntimeError, release.ReleaseError, json.JSONDecodeError):
        parser.error("Unable to read or write release evidence; check required files and directories")
    except ValueError as error:
        parser.error(str(error))
    print(path.as_posix())


if __name__ == "__main__":
    main()
