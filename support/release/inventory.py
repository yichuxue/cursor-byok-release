import re
import subprocess
from pathlib import Path


WORKSPACE = {
    "nsh-app-cursor-byok": "apps/desktop",
}
PACKAGE = re.compile(
    r"([A-Za-z0-9_-]+) v([0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?(?:\+[A-Za-z0-9.-]+)?)"
    r"(?: \(proc-macro\))?(?: \(([^\t]+)\))?\t([^\t]*)"
)
LICENSE_TERM = r"\(*[A-Za-z0-9][A-Za-z0-9.+-]*\)*"
LICENSE = re.compile(rf"{LICENSE_TERM}(?:(?: +(?:OR|AND|WITH|/) +|/){LICENSE_TERM})*")


def _valid_license(text: str) -> bool:
    if not LICENSE.fullmatch(text):
        return False
    depth = 0
    for ch in text:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
            if depth < 0:
                return False
    return depth == 0


def _tree(root: Path, manifest: Path, package: str, target: str) -> str:
    command = [
        "cargo", "tree", "--frozen", "--color", "never",
        "--manifest-path", str(manifest), "--target", target, "--package", package,
        "--prefix", "none", "--edges", "normal,build", "--format", "{p}\t{l}",
    ]
    try:
        result = subprocess.run(
            command, cwd=root, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, timeout=60,
        )
        if result.returncode or len(result.stdout) > 8 * 1024 * 1024:
            raise ValueError
        return result.stdout.decode("utf-8")
    except (OSError, subprocess.SubprocessError, ValueError):
        raise ValueError("Frozen Cargo dependency inventory unavailable") from None


def dependencies(root: Path, manifest: Path, package: str, target: str) -> list[dict]:
    try:
        root = root.resolve()
        if not manifest.is_absolute() or package not in WORKSPACE:
            raise ValueError
        manifest = manifest.resolve()
        allowed = {root / WORKSPACE[package] / "Cargo.toml", root / "Cargo.toml"}
        if manifest not in allowed or not re.fullmatch(r"[a-z0-9_]+(?:-[a-z0-9_]+)+", target):
            raise ValueError
    except (OSError, RuntimeError, TypeError, ValueError):
        raise ValueError("Invalid dependency inventory request") from None

    records = {}
    for row in _tree(root, manifest, package, target).splitlines():
        match = PACKAGE.fullmatch(row.removesuffix(" (*)"))
        if not match:
            raise ValueError("Invalid Cargo dependency record")
        name, version, location, license_text = match.groups()
        if not records and name != package:
            raise ValueError("Unexpected root package in dependency inventory")
        if name in WORKSPACE:
            if not location or Path(location) != root / WORKSPACE[name]:
                raise ValueError("Unverified workspace dependency")
            source = "workspace"
        elif location is None:
            source = "crates.io"
        else:
            raise ValueError("Non-public dependency source is not allowed")
        if license_text and not _valid_license(license_text):
            raise ValueError("Invalid dependency license expression")
        key = name, version, source
        entry = dict(name=name, version=version, source=source, license=license_text or None)
        if records.setdefault(key, entry) != entry:
            raise ValueError("Conflicting dependency licenses")
    if not records:
        raise ValueError("Missing dependency inventory")
    return [records[key] for key in sorted(records)]
