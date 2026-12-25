#!/usr/bin/env python3
"""Builds and publishes NSH desktop releases for the OSS update channel.

Desktop identity and version come from apps/desktop/nsh.json, the desktop crate manifest
lives at apps/desktop/Cargo.toml (name = "nsh-app-cursor-byok"), and the OSS update
channel + updater public key come from support/release/channel.json. Credentials come from
OSS_ACCESS_KEY_ID and OSS_ACCESS_KEY_SECRET; nothing secret is kept in this repository.
Publishing needs the oss2 package and signatures are created/checked with the cryptography
package.

Commands: keycheck, keygen, check-published, check-sync, build-macos, build-windows, plan, publish.
"""
from __future__ import annotations

import argparse
import base64
import contextlib
import hashlib
import json
import mimetypes
import os
import re
import shlex
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
import warnings
import zipfile
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[2]
DESKTOP = ROOT / "apps/desktop"
DESKTOP_MANIFEST = DESKTOP / "nsh.json"
DESKTOP_CARGO_MANIFEST = DESKTOP / "Cargo.toml"
DESKTOP_PACKAGE = "nsh-app-cursor-byok"
CHANNEL_MANIFEST = Path(__file__).resolve().parent / "channel.json"
RELEASE_NOTES = ROOT / ".github/release-notes"
STAGE = ROOT / "target/publish"
# Developer ID material for macOS, kept out of Git: build.keychain-db with its
# password and, to notarize, notary.env. Absent, bundles are signed ad hoc.
SIGNING_DIR = ROOT / "signing"
NOTARIZATION = {"APPLE_ID", "APPLE_PASSWORD", "APPLE_TEAM_ID"}
DEFAULT_KEY = Path("~/.config/cursor-byok/updater-private.key").expanduser()
MACOS_TARGET = "aarch64-apple-darwin"
MACOS_INSTALLER = "dmg"
BINARY_NAME = "cursor-byok-desktop"
# NSH updater manifest and its detached Ed25519 signature (framed with NSH_MANIFEST_CONTEXT).
MANIFEST = "latest.json"
MANIFEST_SIG = "latest.json.sig"
MANIFEST_FILES = (MANIFEST, MANIFEST_SIG)
NSH_MANIFEST_CONTEXT = b"nsh-updater-manifest\x00"
# Platform key (matching nsh_updater::platform()) -> suffix of the staged artifact built for it.
ARTIFACT_SUFFIXES = {
    "macos-aarch64": "-macos-aarch64.app.tar.gz",
    "macos-x86_64": "-macos-x86_64.app.tar.gz",
    "windows-x86_64": "-windows-amd64.zip",
}
INSTALLER_SUFFIXES = (
    "-macos-arm64.dmg",
    "-macos-x64.dmg",
    "-windows-x64-setup.exe",
)
# The Windows app replaces its own executable with the one in this archive.
WINDOWS_PAYLOAD = ("cursor-byok-desktop.exe", "LICENSE", "THIRD-PARTY-LICENSES.md")
# Manifests sit at fixed keys and change with every release. Versioned artifacts
# are never replaced, so caches may keep them forever.
REVALIDATE = "no-cache"
IMMUTABLE = "public, max-age=31536000, immutable"
VERSION_PATTERN = re.compile(r"^\d+\.\d+\.\d+$")


class ReleaseError(Exception):
    """A release cannot proceed; the message tells the maintainer what to do."""


class AlreadyPublishedError(ReleaseError):
    """The target version is already published (or older than the live channel version)."""


def _parse_semver(version: str) -> tuple[int, int, int]:
    major, minor, patch = version.split(".")
    return int(major), int(minor), int(patch)


@dataclass(frozen=True)
class Channel:
    bucket: str
    endpoint: str
    base_url: str


@dataclass(frozen=True)
class Upload:
    key: str
    path: Path
    cache_control: str


def read_json(path: Path):
    return json.loads(path.read_text(encoding="utf-8"))


def desktop_crate_version(
    manifest_path: Path | None = None,
    expected_version: str | None = None,
) -> str:
    """Read and validate [package] name = "nsh-app-cursor-byok" and version from
    apps/desktop/Cargo.toml, optionally enforcing parity with apps/desktop/nsh.json."""
    path = manifest_path or DESKTOP_CARGO_MANIFEST
    text = path.read_text(encoding="utf-8")
    section = ""
    pkg_name = None
    pkg_version = None
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("[") and line.endswith("]"):
            section = line[1:-1].strip()
            continue
        if section != "package" or "=" not in line:
            continue
        key, _, val = line.partition("=")
        key = key.strip()
        val = val.strip()
        if key == "name":
            try:
                pkg_name = json.loads(val)
            except ValueError as error:
                raise ReleaseError(f"invalid [package] name in {path}") from error
        elif key == "version":
            try:
                pkg_version = json.loads(val)
            except ValueError as error:
                raise ReleaseError(f"invalid [package] version in {path}") from error
    if pkg_name != DESKTOP_PACKAGE:
        raise ReleaseError(
            f'expected [package] name = "{DESKTOP_PACKAGE}" in {path}, found {pkg_name!r}'
        )
    if not isinstance(pkg_version, str) or not VERSION_PATTERN.match(pkg_version):
        raise ReleaseError(f"desktop crate version must be stable SemVer in {path}, found {pkg_version!r}")
    if expected_version is not None and pkg_version != expected_version:
        raise ReleaseError(
            f"desktop crate version {pkg_version!r} in {path} does not match "
            f"apps/desktop/nsh.json version {expected_version!r}"
        )
    return pkg_version


def read_desktop_metadata(
    manifest_path: Path | None = None,
    channel_path: Path | None = None,
) -> dict:
    """Read desktop identity/version from apps/desktop/nsh.json and release channel
    settings from support/release/channel.json."""
    path = manifest_path or DESKTOP_MANIFEST
    nsh = read_json(path)
    if not isinstance(nsh, dict):
        raise ReleaseError(f"expected JSON object in {path}")
    name = nsh.get("name")
    identifier = nsh.get("id")
    version = nsh.get("version")
    build = nsh.get("build")
    if name != "Cursor BYOK":
        raise ReleaseError(f'expected name "Cursor BYOK" in {path}, found {name!r}')
    if identifier != "dev.cursorbyok.desktop":
        raise ReleaseError(f'expected id "dev.cursorbyok.desktop" in {path}, found {identifier!r}')
    if not isinstance(version, str) or not VERSION_PATTERN.match(version):
        raise ReleaseError(f"desktop version must be stable SemVer, found {version!r}")
    if isinstance(build, bool) or not isinstance(build, int) or build <= 0:
        raise ReleaseError(f"desktop build must be a positive integer in {path}, found {build!r}")
    if nsh.get("singleInstance") is not True:
        raise ReleaseError(f"singleInstance must be true in {path}")

    cpath = channel_path or CHANNEL_MANIFEST
    channel = read_json(cpath) if cpath.is_file() else {}
    if not isinstance(channel, dict):
        raise ReleaseError(f"expected JSON object in {cpath}")
    return {
        "product_name": name,
        "identifier": identifier,
        "version": version,
        "build": build,
        "updater_endpoints": nsh.get("updater_endpoints", channel.get("updater_endpoints", [])),
        "updater_pubkey": nsh.get("updater_pubkey", channel.get("updater_pubkey", "")),
        "bundle_resources": nsh.get(
            "bundle_resources",
            channel.get("bundle_resources", ["LICENSE", "THIRD-PARTY-LICENSES.md"]),
        ),
    }


def app_version(
    manifest_path: Path | None = None,
    channel_path: Path | None = None,
) -> str:
    return read_desktop_metadata(manifest_path, channel_path)["version"]


def load_channel(
    manifest_path: Path | None = None,
    channel_path: Path | None = None,
) -> Channel:
    endpoints = read_desktop_metadata(manifest_path, channel_path).get("updater_endpoints", [])
    if len(endpoints) != 1:
        raise ReleaseError(f"expected exactly one updater endpoint, found {endpoints!r}")
    url = urlsplit(endpoints[0])
    plain_latest_json = (
        url.scheme == "https"
        and url.path == "/latest.json"
        and not (url.query or url.fragment or url.username or url.password)
    )
    if not plain_latest_json:
        raise ReleaseError(f"unexpected updater endpoint: {endpoints[0]}")
    if not (url.hostname and url.hostname.endswith(".aliyuncs.com")):
        raise ReleaseError(f"updater endpoint is not an OSS default domain: {url.hostname}")
    bucket, _, endpoint = url.hostname.partition(".")
    return Channel(
        bucket=bucket, endpoint=f"https://{endpoint}", base_url=f"https://{url.hostname}"
    )


def updater_public_key(
    manifest_path: Path | None = None,
    channel_path: Path | None = None,
) -> str:
    """The base64 minisign public key configured for the release channel."""
    key = str(read_desktop_metadata(manifest_path, channel_path).get("updater_pubkey", "")).strip()
    if not key:
        raise ReleaseError("missing updater_pubkey in release channel configuration")
    return key


def decode_minisign_public_key(public_key: str) -> bytes:
    """Decode a base64-encoded minisign public key into its 42-byte Ed25519 payload."""
    try:
        lines = base64.b64decode(public_key.strip()).decode("utf-8").strip().splitlines()
        key_bytes = base64.b64decode(lines[1].strip())
    except (ValueError, IndexError, UnicodeDecodeError) as error:
        raise ReleaseError("invalid updater_pubkey in release channel configuration") from error
    if len(key_bytes) != 42 or key_bytes[:2] != b"Ed":
        raise ReleaseError("invalid updater_pubkey in release channel configuration")
    return key_bytes


def nsh_public_key(public_key: str) -> str:
    """Base64-encoded 32-byte raw Ed25519 public key expected by nsh-updater."""
    return base64.b64encode(decode_minisign_public_key(public_key)[10:42]).decode("ascii")


def derive_minisign_public_key(key_path: Path, password: str = "") -> tuple[bytes, str]:
    """Derive the 42-byte minisign public key payload and base64 text from a secret key."""
    try:
        from cryptography.hazmat.primitives import serialization
    except ImportError as error:
        raise ReleaseError(
            "cryptography is required to verify signing keys: pip3 install cryptography"
        ) from error

    key_id, priv = decode_minisign_secret_key(key_path, password)
    pub = priv.public_key().public_bytes(
        serialization.Encoding.Raw,
        serialization.PublicFormat.Raw,
    )
    key_bytes = b"Ed" + key_id + pub
    public_text = (
        f"untrusted comment: minisign public key: {key_id[::-1].hex().upper()}\n"
        + base64.b64encode(key_bytes).decode("ascii")
        + "\n"
    )
    return key_bytes, base64.b64encode(public_text.encode("utf-8")).decode("ascii")


def keycheck(
    key_path: Path,
    manifest_path: Path | None = None,
    channel_path: Path | None = None,
) -> None:
    """Fail unless the public key derived from ``key_path`` matches the configured updater public key."""
    manifest_path = manifest_path or DESKTOP_MANIFEST
    channel_path = channel_path or CHANNEL_MANIFEST
    if not key_path.is_file():
        raise ReleaseError(
            f"missing {key_path}; create one with "
            f"python3 support/release/release.py keygen --key {key_path}"
        )
    password = os.environ.get("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", "")
    derived_bytes, derived_b64 = derive_minisign_public_key(key_path, password)
    expected = updater_public_key(manifest_path, channel_path)
    try:
        expected_bytes = decode_minisign_public_key(expected)
    except ReleaseError:
        expected_bytes = b""
    if derived_bytes != expected_bytes:
        raise ReleaseError(
            f"the updater public key in {channel_path} does not belong to {key_path}; "
            f"set updater_pubkey to:\n{derived_b64}"
        )
    print(f"{key_path} matches the updater public key in {channel_path.name}")


def generate_keypair(key_path: Path) -> tuple[str, str]:
    """Generate an unencrypted minisign keypair encoded in base64 (compatible with
    bothminisign-verify and this release tool)."""
    try:
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    except ImportError as error:
        raise ReleaseError(
            "cryptography is required to generate keys: pip3 install cryptography"
        ) from error

    key_id = os.urandom(8)
    priv = Ed25519PrivateKey.generate()
    seed = priv.private_bytes(
        serialization.Encoding.Raw,
        serialization.PrivateFormat.Raw,
        serialization.NoEncryption(),
    )
    pub = priv.public_key().public_bytes(
        serialization.Encoding.Raw,
        serialization.PublicFormat.Raw,
    )
    sk_64 = seed + pub
    checksum = hashlib.blake2b(b"Ed" + key_id + sk_64, digest_size=32).digest()
    secret_blob = (
        b"Ed"
        + b"\x00\x00"  # kdf_alg: unencrypted
        + b"B2"
        + (b"\x00" * 32)  # salt
        + struct.pack("<QQ", 0, 0)
        + key_id
        + sk_64
        + checksum
    )
    secret_text = (
        "untrusted comment: minisign encrypted secret key\n"
        + base64.b64encode(secret_blob).decode("ascii")
        + "\n"
    )
    public_text = (
        f"untrusted comment: minisign public key: {key_id[::-1].hex().upper()}\n"
        + base64.b64encode(b"Ed" + key_id + pub).decode("ascii")
        + "\n"
    )
    sec_b64 = base64.b64encode(secret_text.encode("utf-8")).decode("ascii")
    pub_b64 = base64.b64encode(public_text.encode("utf-8")).decode("ascii")

    key_path.parent.mkdir(parents=True, exist_ok=True)
    pub_path = key_path.with_name(key_path.name + ".pub")
    key_path.write_text(sec_b64 + "\n", encoding="utf-8")
    pub_path.write_text(pub_b64 + "\n", encoding="utf-8")
    os.chmod(key_path, 0o600)
    os.chmod(pub_path, 0o600)
    return sec_b64, pub_b64


def decode_minisign_secret_key(key_path: Path, password: str = "") -> tuple[bytes, object]:
    """Load (key_id, Ed25519PrivateKey) from a raw or base64-wrapped minisign secret key."""
    try:
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    except ImportError as error:
        raise ReleaseError(
            "cryptography is required to sign artifacts: pip3 install cryptography"
        ) from error

    raw = key_path.read_text(encoding="utf-8").strip()
    if not raw.startswith("untrusted comment:"):
        try:
            raw = base64.b64decode(raw).decode("utf-8").strip()
        except (ValueError, UnicodeDecodeError) as error:
            raise ReleaseError(f"{key_path} is not a valid minisign secret key") from error
    lines = raw.splitlines()
    if len(lines) < 2:
        raise ReleaseError(f"{key_path} is not a valid minisign secret key")
    try:
        blob = base64.b64decode(lines[1].strip())
    except ValueError as error:
        raise ReleaseError(f"{key_path} has invalid base64 payload") from error
    if len(blob) != 158 or blob[:2] != b"Ed" or blob[4:6] != b"B2":
        raise ReleaseError(f"{key_path} has unsupported minisign key header")

    kdf_alg = blob[2:4]
    salt = blob[6:38]
    opslimit, _memlimit = struct.unpack("<QQ", blob[38:54])
    keynum_sk = blob[54:158]

    if kdf_alg == b"\x00\x00":
        decrypted = keynum_sk
    elif kdf_alg == b"Sc":
        from cryptography.hazmat.primitives.kdf.scrypt import Scrypt

        n_param = max(1, opslimit // 32)
        kdf = Scrypt(salt=salt, length=104, n=n_param, r=8, p=1)
        stream = kdf.derive(password.encode("utf-8"))
        decrypted = bytes(a ^ b for a, b in zip(keynum_sk, stream))
    else:
        raise ReleaseError(f"unsupported minisign KDF {kdf_alg!r}")

    key_id = decrypted[:8]
    sk_64 = decrypted[8:72]
    checksum = decrypted[72:104]
    expected = hashlib.blake2b(b"Ed" + key_id + sk_64, digest_size=32).digest()
    if checksum != expected:
        raise ReleaseError(
            f"cannot decrypt {key_path} (check TAURI_SIGNING_PRIVATE_KEY_PASSWORD)"
        )
    return key_id, Ed25519PrivateKey.from_private_bytes(sk_64[:32])


def sign_manifest(manifest_path: Path, key_path: Path) -> Path:
    """Create a detached base64 Ed25519 `.sig` file compatible with nsh-updater."""
    password = os.environ.get("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", "")
    _, priv = decode_minisign_secret_key(key_path, password)
    manifest_bytes = manifest_path.read_bytes()
    signature = priv.sign(NSH_MANIFEST_CONTEXT + manifest_bytes)
    sig_b64 = base64.b64encode(signature).decode("ascii") + "\n"
    sig_path = manifest_path.with_name(manifest_path.name + ".sig")
    sig_path.write_text(sig_b64, encoding="utf-8")
    return sig_path


def verify_manifest_signature(
    manifest_bytes: bytes, signature_text: str, public_key: str
) -> None:
    """Verify an nsh-updater detached manifest signature against the Ed25519 public key."""
    try:
        from cryptography.exceptions import InvalidSignature
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
    except ImportError as error:
        raise ReleaseError(
            "cryptography is required to verify signatures: pip3 install cryptography"
        ) from error

    key_bytes = decode_minisign_public_key(public_key)
    try:
        sig_bytes = base64.b64decode(signature_text.strip(), validate=True)
    except ValueError as error:
        raise ReleaseError("manifest signature is not valid base64") from error
    if len(sig_bytes) != 64:
        raise ReleaseError("manifest signature must be a 64-byte Ed25519 signature")
    key = Ed25519PublicKey.from_public_bytes(key_bytes[10:42])
    try:
        key.verify(sig_bytes, NSH_MANIFEST_CONTEXT + manifest_bytes)
    except InvalidSignature as error:
        raise ReleaseError("manifest signature does not match updater_pubkey") from error


def file_sha256(path: Path) -> tuple[str, int]:
    """Return (hex sha256, size in bytes) for an artifact."""
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
            size += len(chunk)
    return digest.hexdigest(), size


def run(
    title: str,
    command: list[str],
    cwd: Path = ROOT,
    env: dict | None = None,
    *,
    exclude_env_prefixes: tuple[str, ...] = (),
) -> None:
    """Run a build command, turning a failure into a one-line release error."""
    print(f"==> {title}", flush=True)
    inherited = {
        name: os.environ[name] for name in os.environ if not name.startswith(exclude_env_prefixes)
    }
    try:
        subprocess.run(command, cwd=cwd, env={**inherited, **(env or {})}, check=True)
    except FileNotFoundError as error:
        raise ReleaseError(f"{command[0]} is not installed") from error
    except subprocess.CalledProcessError as error:
        raise ReleaseError(f"{title.lower()} failed with exit status {error.returncode}")


def check_calls_store() -> None:
    run(
        "Testing SQLite call store",
        ["cargo", "test", "--locked", "-p", DESKTOP_PACKAGE, "--lib", "--", "calls::"],
        exclude_env_prefixes=("TAURI_SIGNING_", "APPLE_", "OSS_", "UPDATER_"),
    )


def macos_platform(target: str) -> str:
    """aarch64-apple-darwin -> macos-aarch64"""
    return f"macos-{target.partition('-')[0]}"


def security(*arguments: str) -> str:
    """Run the macOS `security` tool quietly. It prints nothing secret on success."""
    result = subprocess.run(["security", *arguments], capture_output=True, text=True)
    if result.returncode != 0:
        lines = (result.stderr or result.stdout).strip().splitlines()
        raise ReleaseError(
            f"security {arguments[0]} failed: {lines[-1] if lines else 'no output'}"
        )
    return result.stdout


def load_env_file(path: Path) -> dict[str, str]:
    """Parse KEY=VALUE (or export KEY=VALUE) lines from a gitignored env file."""
    values: dict[str, str] = {}
    if not path.is_file():
        return values
    for raw_line in path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        if line.startswith("export "):
            line = line[len("export ") :].strip()
        name, _, value = line.partition("=")
        values[name.strip()] = value.strip().strip("\"'")
    return values


def notarization_env(path: Path) -> dict[str, str]:
    """Apple notarization variables from a notary.env file."""
    values = load_env_file(path)
    names = {
        "APPLE_ID": "APPLE_ID",
        "APPLE_APP_SPECIFIC_PASSWORD": "APPLE_PASSWORD",
        "APPLE_PASSWORD": "APPLE_PASSWORD",
        "APPLE_TEAM_ID": "APPLE_TEAM_ID",
    }
    env = {renamed: values[name] for name, renamed in names.items() if values.get(name)}
    missing = sorted(
        "APPLE_APP_SPECIFIC_PASSWORD" if name == "APPLE_PASSWORD" else name
        for name in NOTARIZATION - env.keys()
    )
    if missing:
        raise ReleaseError(f"{path.name} must define {', '.join(missing)} to notarize")
    return env


@contextlib.contextmanager
def apple_signing(directory: Path | None = None):
    """Yield the signing variables for macOS code signing and restore the keychain
    search list afterwards."""
    directory = directory or SIGNING_DIR
    if os.environ.get("APPLE_SIGNING_IDENTITY"):
        yield {
            name: os.environ[name]
            for name in ("APPLE_SIGNING_IDENTITY", *sorted(NOTARIZATION))
            if os.environ.get(name)
        }
        return
    keychain = directory / "build.keychain-db"
    password_file = directory / "keychain.password"
    if not (keychain.is_file() and password_file.is_file()):
        yield {"APPLE_SIGNING_IDENTITY": "-"}
        return
    search_list = shlex.split(security("list-keychains", "-d", "user"))
    password = password_file.read_text(encoding="utf-8").strip()
    try:
        security("unlock-keychain", "-p", password, str(keychain))
    except ReleaseError as error:
        raise ReleaseError(
            f"cannot unlock {keychain} with the password in {password_file}"
        ) from error
    security("list-keychains", "-d", "user", "-s", str(keychain), *search_list)
    try:
        identities = security("find-identity", "-v", "-p", "codesigning", str(keychain))
        match = re.search(r'"(Developer ID Application: [^"]+)"', identities)
        if not match:
            raise ReleaseError(f"{keychain} holds no valid Developer ID Application identity")
        env = {"APPLE_SIGNING_IDENTITY": match.group(1)}
        if (directory / "notary.env").is_file():
            env.update(notarization_env(directory / "notary.env"))
        yield env
    finally:
        try:
            security("list-keychains", "-d", "user", "-s", *search_list)
            security("lock-keychain", str(keychain))
        except ReleaseError as error:
            print(f"warning: could not restore the keychain search list: {error}", file=sys.stderr)


def checked(command: list[str]) -> tuple[int, str]:
    result = subprocess.run(command, capture_output=True, text=True)
    return result.returncode, (result.stderr or result.stdout).strip()


def notarize(path: Path, signing: dict) -> None:
    """Submit a file or zipped app bundle to Apple's notarization service and staple its ticket."""
    if checked(["xcrun", "stapler", "validate", str(path)])[0] == 0:
        return
    print(f"==> Notarizing {path.name} with Apple, which can take several minutes", flush=True)
    submit_target = path
    temp_zip = None
    if path.is_dir() and path.suffix == ".app":
        temp_zip = path.with_name(path.name + ".notarize.zip")
        run(
            f"Archiving {path.name} for notarization",
            ["ditto", "-c", "-k", "--keepParent", str(path), str(temp_zip)],
        )
        submit_target = temp_zip
    try:
        code, output = checked(
            [
                "xcrun", "notarytool", "submit", str(submit_target), "--wait", "--output-format", "json",
                "--apple-id", signing["APPLE_ID"],
                "--password", signing["APPLE_PASSWORD"],
                "--team-id", signing["APPLE_TEAM_ID"],
            ]
        )
    finally:
        if temp_zip is not None:
            temp_zip.unlink(missing_ok=True)
    try:
        verdict = json.loads(output)
    except ValueError:
        verdict = {}
    status = verdict.get("status") or (output.strip().splitlines() or ["no output"])[-1][:200]
    if code or status != "Accepted":
        raise ReleaseError(
            f"Apple did not notarize {path.name} (status: {status})"
            + (f": {verdict['message']}" if verdict.get("message") else "")
        )
    code, output = checked(["xcrun", "stapler", "staple", str(path)])
    if code:
        raise ReleaseError(f"could not staple the notarization ticket to {path.name}: {output[:200]}")


def verify_macos_signature(archive: Path, dmg: Path | None, notarized: bool) -> None:
    """Fail unless the staged app is correctly signed and, when built with a Developer ID,
    notarized with its ticket stapled; likewise the DMG."""
    with tempfile.TemporaryDirectory() as directory:
        try:
            subprocess.run(["tar", "-xzf", str(archive), "-C", directory], check=True)
        except subprocess.CalledProcessError as error:
            raise ReleaseError(f"cannot unpack {archive}") from error
        apps = sorted(Path(directory).glob("*.app"))
        if len(apps) != 1:
            raise ReleaseError(f"{archive.name} must hold exactly one .app, found {len(apps)}")
        app = apps[0]
        code, output = checked(["codesign", "--verify", "--deep", "--strict", str(app)])
        if code:
            raise ReleaseError(f"the app in {archive.name} is not correctly signed: {output}")
        checks = []
        if notarized:
            checks = [
                ["spctl", "--assess", "--type", "execute", str(app)],
                ["xcrun", "stapler", "validate", str(app)],
            ]
            if dmg is not None:
                checks.append(["xcrun", "stapler", "validate", str(dmg)])
        for command in checks:
            code, output = checked(command)
            if code:
                raise ReleaseError(
                    f"{' '.join(command[:3])} rejected {Path(command[-1]).name}: {output[:200]}"
                )
    print(
        "signature verified"
        + ("; notarized by Apple with the ticket stapled" if notarized else " (ad hoc, not notarized)")
    )


def bundle_macos_resources(app_dir: Path, meta: dict) -> None:
    """Attach license resources and optional icns icon to the packaged NSH .app bundle."""
    if not app_dir.is_dir():
        raise ReleaseError(f"missing packaged app bundle {app_dir}")
    resources_dir = app_dir / "Contents/Resources"
    licenses_dir = resources_dir / "licenses"
    licenses_dir.mkdir(parents=True, exist_ok=True)

    icon_src = DESKTOP / "icons/icon.icns"
    icon_dest = resources_dir / "icon.icns"
    if icon_src.is_file() and not icon_dest.is_file():
        shutil.copyfile(icon_src, icon_dest)

    for name in meta.get("bundle_resources", ["LICENSE", "THIRD-PARTY-LICENSES.md"]):
        src = ROOT / name
        if src.is_file():
            shutil.copyfile(src, licenses_dir / Path(name).name)


def codesign_path(path: Path, identity: str) -> None:
    args = ["codesign", "--force", "--deep"]
    if identity != "-":
        args += ["--options", "runtime", "--timestamp"]
    args += ["--sign", identity, str(path)]
    run(f"Signing {path.name}", args)


def build_macos(
    target: str = MACOS_TARGET,
    installer: str | None = MACOS_INSTALLER,
    stage: Path | None = None,
) -> None:
    """Package, code-sign, and where material allows notarize the macOS NSH app bundle
    and optionally the DMG, then stage and verify them."""
    stage = stage or STAGE
    if installer not in (None, MACOS_INSTALLER):
        raise ReleaseError(f"unsupported macOS installer {installer!r}")
    nsh_arch = {"aarch64": "arm64", "x86_64": "x86_64"}.get(target.partition("-")[0])
    dmg_arch = {"aarch64": "arm64", "x86_64": "x64"}.get(target.partition("-")[0])
    if nsh_arch is None or dmg_arch is None:
        raise ReleaseError(f"unsupported macOS target {target!r}")
    check_calls_store()
    meta = read_desktop_metadata()
    version = meta["version"]
    desktop_crate_version(expected_version=version)
    product_name = meta.get("product_name", "Cursor BYOK")

    with apple_signing() as signing:
        notarized = NOTARIZATION <= signing.keys()
        identity = signing["APPLE_SIGNING_IDENTITY"]
        print(
            "==> Signing with the Developer ID and notarizing with Apple, "
            "which can take several minutes"
            if notarized
            else f"==> Signing ad hoc with {identity}"
        )
        release_dir = ROOT / "target" / target / "release"
        bundle_dir = release_dir / "bundle/macos"
        if bundle_dir.exists():
            shutil.rmtree(bundle_dir)
        bundle_dir.mkdir(parents=True, exist_ok=True)
        run(
            f"Packaging NSH desktop app ({target})",
            [
                "nsh", "package", "--target", "macos", "--arch", nsh_arch,
                "--icon", "assets/icon.png", "--out", str(bundle_dir),
            ],
            DESKTOP,
            signing,
        )
        app_dir = bundle_dir / f"{product_name}.app"
        bundle_macos_resources(app_dir, meta)
        codesign_path(app_dir, identity)
        if notarized:
            notarize(app_dir, signing)

        out = stage / version
        out.mkdir(parents=True, exist_ok=True)
        artifact_name = f"cursor-byok-{version}{ARTIFACT_SUFFIXES[macos_platform(target)]}"
        archive_path = out / artifact_name
        with tarfile.open(archive_path, "w:gz") as tar:
            tar.add(app_dir, arcname=app_dir.name)
        print(f"staged {archive_path.name}")

        dmg = None
        if installer:
            dmg = out / f"cursor-byok-{version}-macos-{dmg_arch}.dmg"
            dmg.unlink(missing_ok=True)
            with tempfile.TemporaryDirectory() as dmg_src:
                dmg_root = Path(dmg_src)
                shutil.copytree(app_dir, dmg_root / app_dir.name, symlinks=True)
                (dmg_root / "Applications").symlink_to("/Applications")
                run(
                    f"Building macOS DMG ({target})",
                    [
                        "hdiutil", "create",
                        "-volname", product_name,
                        "-srcfolder", str(dmg_root),
                        "-ov", "-format", "UDZO",
                        str(dmg),
                    ],
                    ROOT,
                    signing,
                )
            if identity != "-":
                codesign_path(dmg, identity)
            if notarized:
                notarize(dmg, signing)
            print(f"staged {dmg.name}")

    verify_macos_signature(archive_path, dmg, notarized)


def _windows_bundle_entries(exe: Path) -> list[tuple[str, Path]]:
    """Collect the Windows executable and, for NSH bundles containing a sibling
    ``nsh/`` directory, every runtime/bundle file beside it."""
    exe_abs = exe.resolve()
    entries: list[tuple[str, Path]] = [(WINDOWS_PAYLOAD[0], exe_abs)]
    bundle_root = exe_abs.parent
    if (bundle_root / "nsh").is_dir():
        for path in sorted(bundle_root.rglob("*")):
            if not path.is_file() or path.resolve() == exe_abs:
                continue
            rel = path.relative_to(bundle_root).as_posix()
            if rel in WINDOWS_PAYLOAD or rel.endswith((".zip", ".sig", "-setup.exe")):
                continue
            entries.append((rel, path.resolve()))
    for name in WINDOWS_PAYLOAD[1:]:
        entries.append((name, (ROOT / name).resolve()))
    return entries


def build_windows_nsis_installer(exe: Path, out_setup: Path, meta: dict) -> None:
    """Build a per-user NSIS `setup.exe` installer on macOS/Linux/Windows via `makensis`."""
    makensis = shutil.which("makensis")
    if not makensis:
        raise ReleaseError("makensis is not installed (on macOS: brew install makensis)")
    icon_ico = (DESKTOP / "icons/icon.ico").resolve()
    if not icon_ico.is_file():
        raise ReleaseError(f"missing Windows installer icon {icon_ico}")

    product_name = meta.get("product_name", "Cursor BYOK")
    identifier = meta.get("identifier", "dev.cursorbyok.desktop")
    version = meta["version"]
    out_abs = out_setup.resolve()

    bundle_entries = _windows_bundle_entries(exe)
    install_lines: list[str] = []
    uninstall_files: list[str] = []
    uninstall_dirs: set[str] = set()
    current_out: str | None = None
    for rel, src in bundle_entries:
        parent_rel = Path(rel).parent.as_posix()
        win_parent = parent_rel.replace("/", "\\")
        target_dir = "$INSTDIR" if parent_rel == "." else f"$INSTDIR\\{win_parent}"
        if target_dir != current_out:
            install_lines.append(f'  SetOutPath "{target_dir}"')
            current_out = target_dir
        dest_name = Path(rel).name
        install_lines.append(f'  File "/oname={dest_name}" "{src}"')
        uninstall_files.append(f'  Delete "{target_dir}\\{dest_name}"')
        if parent_rel != ".":
            parts = parent_rel.split("/")
            for depth in range(1, len(parts) + 1):
                uninstall_dirs.add("\\".join(parts[:depth]))
    if current_out != "$INSTDIR":
        install_lines.append('  SetOutPath "$INSTDIR"')
    uninstall_dir_lines = [
        f'  RMDir "$INSTDIR\\{directory}"'
        for directory in sorted(uninstall_dirs, key=lambda item: (-item.count("\\"), item))
    ]
    install_block = "\n".join(install_lines)
    uninstall_block = "\n".join(uninstall_files + uninstall_dir_lines)

    nsi_script = f"""Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel user

!define PRODUCT_NAME "{product_name}"
!define PRODUCT_VERSION "{version}"
!define PRODUCT_IDENTIFIER "{identifier}"
!define MAIN_EXE "{BINARY_NAME}.exe"
!define UNINST_KEY "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\${{PRODUCT_NAME}}"
!define INSTALL_REG_KEY "Software\\${{PRODUCT_IDENTIFIER}}\\${{PRODUCT_NAME}}"

Name "${{PRODUCT_NAME}} ${{PRODUCT_VERSION}}"
OutFile "{out_abs}"
InstallDir "$LOCALAPPDATA\\${{PRODUCT_NAME}}"
InstallDirRegKey HKCU "${{INSTALL_REG_KEY}}" ""

!include "MUI2.nsh"
!define MUI_ABORTWARNING
!define MUI_ICON "{icon_ico}"
!define MUI_UNICON "{icon_ico}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\\${{MAIN_EXE}}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

Section "Install"
  nsExec::ExecToLog 'taskkill /F /IM "${{MAIN_EXE}}"'
{install_block}

  WriteRegStr HKCU "${{INSTALL_REG_KEY}}" "" "$INSTDIR"
  WriteUninstaller "$INSTDIR\\unins000.exe"

  CreateShortCut "$SMPROGRAMS\\${{PRODUCT_NAME}}.lnk" "$INSTDIR\\${{MAIN_EXE}}" "" "$INSTDIR\\${{MAIN_EXE}}" 0
  CreateShortCut "$DESKTOP\\${{PRODUCT_NAME}}.lnk" "$INSTDIR\\${{MAIN_EXE}}" "" "$INSTDIR\\${{MAIN_EXE}}" 0

  WriteRegStr HKCU "${{UNINST_KEY}}" "DisplayName" "${{PRODUCT_NAME}}"
  WriteRegStr HKCU "${{UNINST_KEY}}" "DisplayVersion" "${{PRODUCT_VERSION}}"
  WriteRegStr HKCU "${{UNINST_KEY}}" "Publisher" "${{PRODUCT_NAME}}"
  WriteRegStr HKCU "${{UNINST_KEY}}" "DisplayIcon" "$INSTDIR\\${{MAIN_EXE}}"
  WriteRegStr HKCU "${{UNINST_KEY}}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${{UNINST_KEY}}" "UninstallString" "$\\"$INSTDIR\\unins000.exe$\\""
  WriteRegDWORD HKCU "${{UNINST_KEY}}" "NoModify" 1
  WriteRegDWORD HKCU "${{UNINST_KEY}}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  nsExec::ExecToLog 'taskkill /F /IM "${{MAIN_EXE}}"'
  Delete "$SMPROGRAMS\\${{PRODUCT_NAME}}.lnk"
  Delete "$DESKTOP\\${{PRODUCT_NAME}}.lnk"
{uninstall_block}
  Delete "$INSTDIR\\unins000.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${{UNINST_KEY}}"
  DeleteRegKey HKCU "${{INSTALL_REG_KEY}}"
SectionEnd
"""
    with tempfile.TemporaryDirectory() as tmp:
        nsi_path = Path(tmp) / "installer.nsi"
        nsi_path.write_text(nsi_script, encoding="utf-8-sig")
        run(f"Building Windows NSIS installer ({out_setup.name})", [makensis, "-V2", str(nsi_path)])


def _existing_windows_zip_matches(
    artifact: Path,
    entries: list[tuple[str, Path]],
) -> bool:
    if not artifact.is_file():
        return False
    try:
        with zipfile.ZipFile(artifact, "r") as zf:
            expected_names = sorted(name for name, _ in entries)
            if sorted(zf.namelist()) != expected_names:
                return False
            for name, src in entries:
                info = zf.getinfo(name)
                if info.file_size != src.stat().st_size:
                    return False
                if zf.read(name) != src.read_bytes():
                    return False
            return True
    except Exception:
        return False


def build_windows(
    exe: Path,
    setup: Path | None = None,
    stage: Path | None = None,
    *,
    installer: bool = True,
) -> None:
    """Package a Windows NSH bundle into an nsh-updater-compatible zip (with a single
    top-level folder) and NSIS setup.exe installer (unless disabled)."""
    stage = stage or STAGE
    for option, path in (("--exe", exe), ("--setup", setup)):
        if path is not None and not path.is_file():
            raise ReleaseError(f"{option}: no such file: {path}")
    if not installer and setup is not None:
        raise ReleaseError("--no-installer cannot be combined with --setup")
    check_calls_store()
    meta = read_desktop_metadata()
    version = meta["version"]
    desktop_crate_version(expected_version=version)
    product_name = meta.get("product_name", "Cursor BYOK")
    out = stage / version
    out.mkdir(parents=True, exist_ok=True)
    artifact = out / f"cursor-byok-{version}{ARTIFACT_SUFFIXES['windows-x86_64']}"
    entries = _windows_bundle_entries(exe)
    zip_entries = [(f"{product_name}/{arcname}", src) for arcname, src in entries]
    if _existing_windows_zip_matches(artifact, zip_entries):
        print(f"keeping existing {artifact.name}")
    else:
        with zipfile.ZipFile(artifact, "w", zipfile.ZIP_DEFLATED) as archive:
            for arcname, src in zip_entries:
                archive.write(src, arcname)
        print(f"packaged {artifact.name}")

    setup_out = out / f"cursor-byok-{version}-windows-x64-setup.exe"
    if setup is not None:
        shutil.copyfile(setup, setup_out)
        print(f"staged {setup_out.name}")
    elif installer:
        build_windows_nsis_installer(exe, setup_out, meta)
        print(f"staged {setup_out.name}")


def build_manifest(
    version: str,
    directory: Path,
    platforms,
    base_url: str,
    notes_path: Path,
    app_id: str = "dev.cursorbyok.desktop",
) -> dict:
    if version != app_version():
        raise ReleaseError(f"version {version} does not match apps/desktop/nsh.json")
    if not notes_path.is_file():
        raise ReleaseError(f"missing release notes {notes_path}")
    entries = {}
    for platform in sorted(platforms):
        name = f"cursor-byok-{version}{ARTIFACT_SUFFIXES[platform]}"
        artifact = directory / name
        if not artifact.is_file():
            raise ReleaseError(f"missing artifact {artifact}")
        sha256_hex, size = file_sha256(artifact)
        entries[platform] = {
            "url": f"{base_url}/{version}/{name}",
            "sha256": sha256_hex,
            "size": size,
        }
    return {
        "id": app_id,
        "version": version,
        "notes": notes_path.read_text(encoding="utf-8"),
        "platforms": entries,
    }


def staged_platforms(directory: Path, version: str) -> dict[str, Path]:
    """Platform key -> staged artifact, for every artifact of this version present."""
    return {
        platform: directory / f"cursor-byok-{version}{suffix}"
        for platform, suffix in ARTIFACT_SUFFIXES.items()
        if (directory / f"cursor-byok-{version}{suffix}").is_file()
    }


def write_manifests(
    stage: Path | None = None,
    base_url: str | None = None,
    public_key: str | None = None,
    version: str | None = None,
    key: Path | None = None,
) -> list[Path]:
    """Regenerate latest.json (and sign latest.json.sig when key is given) from staged artifacts."""
    stage = stage or STAGE
    meta = read_desktop_metadata()
    version = version or meta["version"]
    desktop_crate_version(expected_version=version)
    base_url = base_url if base_url is not None else load_channel().base_url
    public_key = public_key or updater_public_key()
    directory = stage / version
    artifacts = staged_platforms(directory, version)
    if not artifacts:
        raise ReleaseError(
            f"no staged artifacts in {directory}; run build-macos or build-windows first"
        )
    notes = RELEASE_NOTES / f"{version}.md"
    payload = build_manifest(
        version,
        directory,
        artifacts.keys(),
        base_url,
        notes,
        app_id=meta["identifier"],
    )
    manifest_path = stage / MANIFEST
    manifest_text = json.dumps(payload, indent=2, ensure_ascii=False) + "\n"
    manifest_path.write_text(manifest_text, encoding="utf-8")
    written = [manifest_path]
    if key is not None:
        keycheck(key)
        sig_path = sign_manifest(manifest_path, key.expanduser().resolve())
        verify_manifest_signature(
            manifest_path.read_bytes(), sig_path.read_text(encoding="utf-8"), public_key
        )
        written.append(sig_path)
        print(
            f"wrote {manifest_path.name} and {sig_path.name} for "
            f"{', '.join(sorted(artifacts))}; signature verified against updater_pubkey"
        )
    else:
        print(f"wrote {manifest_path.name} for {', '.join(sorted(artifacts))}")
    return written


def plan_uploads(stage: Path, version: str, base_url: str) -> list[Upload]:
    """What publish uploads for ``version``: latest.json, latest.json.sig (when present),
    and all versioned immutable artifacts."""
    manifest_path = stage / MANIFEST
    if not manifest_path.is_file():
        raise ReleaseError(f"{stage} must hold {MANIFEST} and a {version}/ directory of artifacts")
    manifest = read_json(manifest_path)
    described = manifest.get("version")
    if described != version:
        raise ReleaseError(f"{manifest_path} describes version {described!r}, not {version}")
    uploads = [Upload(MANIFEST, manifest_path, REVALIDATE)]
    sig_path = stage / MANIFEST_SIG
    if sig_path.is_file():
        uploads.append(Upload(MANIFEST_SIG, sig_path, REVALIDATE))
    version_dir = stage / version
    artifacts = sorted(path for path in version_dir.rglob("*") if path.is_file())
    if not artifacts:
        raise ReleaseError(
            f"{stage} must hold {MANIFEST} and a {version}/ directory of artifacts"
        )
    uploads += [
        Upload(f"{version}/{path.relative_to(version_dir).as_posix()}", path, IMMUTABLE)
        for path in artifacts
    ]
    staged = {upload.key for upload in uploads}
    for platform, entry in manifest.get("platforms", {}).items():
        if entry["url"] not in {f"{base_url}/{key}" for key in staged}:
            raise ReleaseError(
                f"{manifest_path} lists {platform} at {entry['url']}, "
                "which is not staged for upload"
            )
    return uploads


def open_bucket(channel: Channel, signing_dir: Path | None = None):
    try:
        with warnings.catch_warnings():
            warnings.filterwarnings("ignore", message="urllib3 v2 only supports")
            import oss2
    except ImportError as error:
        raise ReleaseError("oss2 is required to publish: pip3 install oss2") from error
    file_env = load_env_file((signing_dir or SIGNING_DIR) / "oss.env")
    key_id = os.environ.get("OSS_ACCESS_KEY_ID") or file_env.get("OSS_ACCESS_KEY_ID")
    secret = os.environ.get("OSS_ACCESS_KEY_SECRET") or file_env.get("OSS_ACCESS_KEY_SECRET")
    if not key_id or not secret:
        raise ReleaseError(
            "set OSS_ACCESS_KEY_ID and OSS_ACCESS_KEY_SECRET in the environment or signing/oss.env"
        )
    token = os.environ.get("OSS_SESSION_TOKEN") or file_env.get("OSS_SESSION_TOKEN")
    auth = oss2.StsAuth(key_id, secret, token) if token else oss2.Auth(key_id, secret)
    return oss2.Bucket(
        auth, channel.endpoint, channel.bucket, connect_timeout=600, proxies={}
    )


def content_type(path: Path) -> str:
    return mimetypes.guess_type(path.name)[0] or "application/octet-stream"


def file_md5(path: Path) -> str:
    """MD5 of a file, which is what OSS reports as the ETag of an uploaded object."""
    digest = hashlib.md5()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def verify_public(
    channel: Channel,
    uploads,
    open_url=urllib.request.urlopen,
    public_key: str | None = None,
) -> None:
    """Fetch every object the way the app does: anonymously, over HTTPS."""
    fetched: dict[str, bytes] = {}
    for upload in uploads:
        url = f"{channel.base_url}/{upload.key}"
        is_manifest_file = upload.key in MANIFEST_FILES
        request = urllib.request.Request(url, method="GET" if is_manifest_file else "HEAD")
        try:
            with open_url(request, timeout=30) as response:
                body = response.read()
        except urllib.error.HTTPError as error:
            hint = (
                "; check that the bucket is public-read and that block public access is off"
                if error.code in (403, 404)
                else ""
            )
            raise ReleaseError(f"{url} is not publicly readable (HTTP {error.code}){hint}")
        except OSError as error:
            raise ReleaseError(f"{url} is not reachable: {error}")
        if is_manifest_file:
            fetched[upload.key] = body
        if upload.key == MANIFEST and json.loads(body)["version"] != read_json(upload.path)["version"]:
            raise ReleaseError(f"{url} does not serve the manifest that was just uploaded")
    if MANIFEST in fetched and MANIFEST_SIG in fetched:
        verify_manifest_signature(
            fetched[MANIFEST],
            fetched[MANIFEST_SIG].decode("utf-8"),
            public_key or updater_public_key(),
        )
    print(f"verified {len(uploads)} public objects under {channel.base_url}")


def check_not_published(
    version: str | None = None,
    channel: Channel | None = None,
    open_url=urllib.request.urlopen,
) -> None:
    """Fail if ``version`` is already live in latest.json or has published artifacts on OSS."""
    version = version or app_version()
    if not VERSION_PATTERN.fullmatch(version):
        raise ReleaseError(f"invalid release version {version!r}")
    channel = channel or load_channel()

    manifest_url = f"{channel.base_url}/{MANIFEST}"
    manifest_req = urllib.request.Request(
        manifest_url, headers={"Cache-Control": "no-cache"}, method="GET"
    )
    try:
        with open_url(manifest_req, timeout=30) as response:
            body = response.read()
    except urllib.error.HTTPError as error:
        if error.code != 404:
            raise ReleaseError(f"cannot check {manifest_url} (HTTP {error.code})") from error
    except OSError as error:
        raise ReleaseError(f"cannot reach {manifest_url}: {error}") from error
    else:
        try:
            payload = json.loads(body)
        except ValueError as error:
            raise ReleaseError(f"{manifest_url} is not valid JSON: {error}") from error
        if not isinstance(payload, dict):
            raise ReleaseError(f"{manifest_url} must be a JSON object")
        live_version = payload.get("version")
        if live_version == version:
            raise AlreadyPublishedError(
                f"version {version} is already published at {manifest_url}; "
                "bump the version or re-run with force_publish=true"
            )
        if (
            isinstance(live_version, str)
            and VERSION_PATTERN.fullmatch(live_version)
            and _parse_semver(live_version) > _parse_semver(version)
        ):
            raise AlreadyPublishedError(
                f"version {version} is older than live version {live_version} at {manifest_url}; "
                "bump the version or re-run with force_publish=true"
            )

    for suffix in (*ARTIFACT_SUFFIXES.values(), *INSTALLER_SUFFIXES):
        url = f"{channel.base_url}/{version}/cursor-byok-{version}{suffix}"
        request = urllib.request.Request(url, method="HEAD")
        try:
            with open_url(request, timeout=30):
                pass
        except urllib.error.HTTPError as error:
            if error.code == 404:
                continue
            raise ReleaseError(f"cannot check {url} (HTTP {error.code})") from error
        except OSError as error:
            raise ReleaseError(f"cannot reach {url}: {error}") from error
        raise AlreadyPublishedError(
            f"version {version} already has published artifact {url}; "
            "bump the version or re-run with force_publish=true"
        )
    print(f"version {version} is not published on {channel.base_url}")


def _git_readonly(repo: Path, *args: str) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(["git", *args], cwd=repo, capture_output=True, text=True)
    except FileNotFoundError as error:
        raise ReleaseError("git is not installed") from error


def _ls_remote_refs(repo: Path, remote: str, *patterns: str) -> dict[str, str]:
    result = _git_readonly(repo, "ls-remote", remote, *patterns)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise ReleaseError(
            f"git ls-remote failed for {remote}: {detail or f'exit {result.returncode}'}"
        )
    refs: dict[str, str] = {}
    for line in result.stdout.splitlines():
        if "\t" not in line:
            continue
        sha, ref = line.split("\t", 1)
        refs[ref.strip()] = sha.strip()
    return refs


def check_sync(
    repo: Path | None = None,
    mirror: str = "upstream",
    tag: str | None = None,
    require_tag: bool = False,
) -> str:
    """Read-only check that origin/mirror main and tag state match HEAD."""
    repo_path = (repo or ROOT).expanduser().resolve()
    if not repo_path.is_dir():
        raise ReleaseError(f"--repo: no such directory: {repo_path}")
    tag_name = (
        f"v{app_version(repo_path / 'apps/desktop/nsh.json')}" if tag is None else tag.strip()
    )
    if not tag_name:
        raise ReleaseError("--tag must not be empty")

    resolved = _git_readonly(repo_path, "rev-parse", "--verify", "HEAD^{commit}")
    target_sha = resolved.stdout.strip()
    if resolved.returncode != 0 or not target_sha:
        detail = (resolved.stderr or resolved.stdout).strip()
        raise ReleaseError(
            f"cannot resolve HEAD^{{commit}} in {repo_path}: {detail or 'invalid ref'}"
        )

    branch_ref = "refs/heads/main"
    tag_ref = f"refs/tags/{tag_name}"
    peeled_ref = f"{tag_ref}^{{}}"

    local_tag = _git_readonly(repo_path, "rev-parse", "--verify", "--quiet", tag_ref)
    if local_tag.returncode == 0:
        local_commit = _git_readonly(
            repo_path, "rev-parse", "--verify", "--quiet", f"{tag_ref}^{{commit}}"
        )
        local_sha = local_commit.stdout.strip()
        if local_commit.returncode != 0 or local_sha != target_sha:
            raise ReleaseError(
                f"local {tag_ref} mismatch: expected {target_sha}, actual {local_sha or 'non-commit'}"
            )
    elif require_tag:
        raise ReleaseError(
            f"local repository is missing {tag_ref} (expected {target_sha}, actual missing)"
        )

    remotes = ["origin"]
    if mirror.strip():
        remotes.append(mirror.strip())

    for remote in remotes:
        refs = _ls_remote_refs(repo_path, remote, branch_ref, tag_ref, peeled_ref)
        actual_branch = refs.get(branch_ref)
        if actual_branch is None:
            raise ReleaseError(
                f"{remote} is missing {branch_ref} (expected {target_sha}, actual missing)"
            )
        if actual_branch != target_sha:
            raise ReleaseError(
                f"{remote} {branch_ref} mismatch: expected {target_sha}, actual {actual_branch}"
            )
        remote_tag_sha = refs.get(peeled_ref) or refs.get(tag_ref)
        if require_tag:
            if remote_tag_sha is None:
                raise ReleaseError(
                    f"{remote} is missing {tag_ref} (expected {target_sha}, actual missing)"
                )
            if remote_tag_sha != target_sha:
                raise ReleaseError(
                    f"{remote} {tag_ref} mismatch: expected {target_sha}, actual {remote_tag_sha}"
                )
        elif remote_tag_sha is not None:
            raise ReleaseError(
                f"{remote} already has {tag_ref} pointing to {remote_tag_sha}; "
                "expected absent before tagging"
            )

    remote_list = ", ".join(remotes)
    if require_tag:
        print(
            f"sync verified: local and {remote_list} {branch_ref} and {tag_ref} == {target_sha}"
        )
    else:
        print(
            f"sync verified: {remote_list} {branch_ref} == {target_sha}; "
            f"{tag_ref} absent on remotes"
        )
    return target_sha


def publish(
    stage: Path | None = None,
    force: bool = False,
    channel: Channel | None = None,
    bucket=None,
    open_url=urllib.request.urlopen,
    key: Path = DEFAULT_KEY,
) -> None:
    """Sign latest.json, upload a staged release, and verify public readability."""
    check_calls_store()
    stage = stage or STAGE
    channel = channel or load_channel()
    version = app_version()
    desktop_crate_version(expected_version=version)
    pubkey = updater_public_key()
    write_manifests(stage, channel.base_url, pubkey, version, key=key)
    uploads = plan_uploads(stage, version, channel.base_url)
    bucket = bucket or open_bucket(channel)
    try:
        if not force and bucket.object_exists(MANIFEST):
            try:
                live_manifest = json.loads(bucket.get_object(MANIFEST).read())
            except ValueError:
                live_manifest = None
            live_version = live_manifest.get("version") if isinstance(live_manifest, dict) else None
            if (
                isinstance(live_version, str)
                and VERSION_PATTERN.fullmatch(live_version)
                and _parse_semver(live_version) > _parse_semver(version)
            ):
                raise ReleaseError(
                    f"{channel.bucket} already serves newer version {live_version} > {version}; "
                    f"refusing to downgrade {MANIFEST} without --force"
                )
        unchanged, conflicts = [], []
        for upload in uploads:
            if upload.key in MANIFEST_FILES or not bucket.object_exists(upload.key):
                continue
            remote = bucket.head_object(upload.key).etag.strip('"').lower()
            if remote == file_md5(upload.path):
                unchanged.append(upload.key)
            else:
                conflicts.append(upload.key)
        if conflicts and not force:
            raise ReleaseError(
                f"{channel.bucket} already holds a different {', '.join(conflicts)} for "
                f"version {version}; a published version is never replaced. "
                "Bump the version, or pass --force to replace it"
            )
        # Upload immutable versioned artifacts first, then latest.json.sig, then latest.json
        # so the live manifest only ever points at objects already on OSS.
        upload_order = lambda u: (2 if u.key == MANIFEST else 1 if u.key == MANIFEST_SIG else 0)
        ordered = sorted(uploads, key=upload_order)
        for upload in ordered:
            url = f"{channel.base_url}/{upload.key}"
            if upload.key in unchanged:
                print(f"unchanged {url}", flush=True)
                continue
            headers = {
                "Cache-Control": upload.cache_control,
                "Content-Type": content_type(upload.path),
            }
            for attempt in range(1, 4):
                try:
                    bucket.put_object_from_file(
                        upload.key, str(upload.path), headers=headers
                    )
                    break
                except Exception as err:
                    if attempt == 3 or not err.__class__.__module__.startswith("oss2"):
                        raise
                    print(f"retrying {upload.key} (attempt {attempt + 1}/3)...", flush=True)
                    time.sleep(2 * attempt)
            print(f"uploaded {url}", flush=True)
    except Exception as error:
        if error.__class__.__module__.startswith("oss2"):
            raise ReleaseError(
                f"OSS rejected the request "
                f"({getattr(error, 'status', '?')} {getattr(error, 'code', '') or type(error).__name__}): "
                f"{getattr(error, 'message', '') or error}"
            ) from error
        raise
    verify_public(channel, uploads, open_url, public_key=pubkey)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    commands = parser.add_subparsers(dest="command", required=True)

    check = commands.add_parser("keycheck", help="fail unless a signing key matches channel.json")
    check.add_argument("--key", type=Path, default=DEFAULT_KEY)

    gen = commands.add_parser("keygen", help="generate a new updater keypair")
    gen.add_argument("--key", type=Path, default=DEFAULT_KEY)

    published = commands.add_parser(
        "check-published",
        help="fail if a version is already published on the OSS update channel",
    )
    published.add_argument("--version", default=None, help="release version (defaults to nsh.json)")

    sync = commands.add_parser(
        "check-sync",
        help="verify origin and mirror main/tag sync against HEAD without writing refs",
    )
    sync.add_argument("--repo", type=Path, default=None, help="Git repository path (defaults to repo root)")
    sync.add_argument(
        "--mirror",
        default="upstream",
        help="mirror remote name or path; pass empty string to skip (default: upstream)",
    )
    sync.add_argument("--tag", default=None, help="release tag (defaults to v<nsh.json version>)")
    sync.add_argument(
        "--require-tag",
        action="store_true",
        help="require local, origin, and mirror tags to exist and point to HEAD",
    )

    macos = commands.add_parser("build-macos", help="build, code-sign and stage the macOS update")
    macos.add_argument("--target", default=MACOS_TARGET, help="Rust target triple")
    macos.add_argument(
        "--no-installer",
        action="store_true",
        help="skip the DMG, which needs hdiutil",
    )

    windows = commands.add_parser(
        "build-windows", help="package a Windows executable and stage it"
    )
    windows.add_argument("--exe", type=Path, required=True, help="cursor-byok-desktop.exe built on Windows")
    windows.add_argument("--setup", type=Path, help="pre-built NSIS setup.exe to stage instead of running makensis")
    windows.add_argument(
        "--no-installer",
        action="store_true",
        help="skip the NSIS setup.exe installer, which needs makensis",
    )

    plan = commands.add_parser("plan", help="show what publish would upload, without touching OSS")
    plan.add_argument("--dir", type=Path, default=STAGE)

    upload = commands.add_parser("publish", help="sign manifest, upload a staged release and verify it")
    upload.add_argument("--dir", type=Path, default=STAGE)
    upload.add_argument("--key", type=Path, default=DEFAULT_KEY)
    upload.add_argument(
        "--force",
        action="store_true",
        help="replace published artifacts whose content differs from the staged files",
    )

    args = parser.parse_args(argv)
    try:
        if args.command == "keycheck":
            keycheck(args.key.expanduser())
        elif args.command == "keygen":
            _, pub = generate_keypair(args.key.expanduser())
            print(
                f"wrote {args.key} and {args.key}.pub\n"
                f"updater_pubkey = {json.dumps(pub)}\n"
                f"nsh updater.publicKey = {json.dumps(nsh_public_key(pub))}"
            )
        elif args.command == "check-published":
            check_not_published(args.version)
        elif args.command == "check-sync":
            check_sync(
                repo=args.repo,
                mirror=args.mirror,
                tag=args.tag,
                require_tag=args.require_tag,
            )
        elif args.command == "build-macos":
            build_macos(args.target, None if args.no_installer else MACOS_INSTALLER)
        elif args.command == "build-windows":
            build_windows(
                args.exe.expanduser(),
                args.setup and args.setup.expanduser(),
                installer=not args.no_installer,
            )
        elif args.command == "plan":
            channel = load_channel()
            write_manifests(args.dir, channel.base_url, updater_public_key())
            for item in plan_uploads(args.dir, app_version(), channel.base_url):
                print(f"{item.cache_control:<42} {item.key}")
        elif args.command == "publish":
            publish(args.dir, force=args.force, key=args.key.expanduser())
    except AlreadyPublishedError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    except ReleaseError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
