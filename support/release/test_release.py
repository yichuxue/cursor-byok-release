"""Tests for support/release/release.py. They never contact Aliyun: uploads go to a
fake OSS server on localhost, build commands are replaced by recorders, and the
tests that need a missing package are skipped."""
import base64
import contextlib
import hashlib
import io
import json
import os
import plistlib
import re
import struct
import subprocess
import tarfile
import tempfile
import threading
import unittest
import warnings
import zipfile
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest import mock
from urllib.parse import unquote

import release

try:
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        import oss2
except ImportError:
    oss2 = None

try:
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
except ImportError:
    serialization = None
    Ed25519PrivateKey = None

BASE_URL = "https://cursor-byok.oss-cn-guangzhou.aliyuncs.com"
MACOS_ARTIFACT = "cursor-byok-1.2.3-macos-aarch64.app.tar.gz"
WINDOWS_ARTIFACT = "cursor-byok-1.2.3-windows-amd64.zip"


def public_key_b64(key, key_id: bytes) -> str:
    public = key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    )
    text = f"untrusted comment: minisign public key: {key_id.hex().upper()}\n"
    return base64.b64encode(text.encode() + base64.b64encode(b"Ed" + key_id + public) + b"\n").decode()


def secret_key_b64(key, key_id: bytes) -> str:
    seed = key.private_bytes(
        serialization.Encoding.Raw,
        serialization.PrivateFormat.Raw,
        serialization.NoEncryption(),
    )
    pub = key.public_key().public_bytes(
        serialization.Encoding.Raw,
        serialization.PublicFormat.Raw,
    )
    sk_64 = seed + pub
    checksum = hashlib.blake2b(b"Ed" + key_id + sk_64, digest_size=32).digest()
    blob = (
        b"Ed"
        + b"\x00\x00"
        + b"B2"
        + (b"\x00" * 32)
        + struct.pack("<QQ", 0, 0)
        + key_id
        + sk_64
        + checksum
    )
    text = "untrusted comment: minisign secret key\n" + base64.b64encode(blob).decode() + "\n"
    return base64.b64encode(text.encode()).decode()


def signature_b64(key, data: bytes, key_id: bytes, comment: str = "timestamp:0\tfile:x") -> str:
    signature = key.sign(hashlib.blake2b(data, digest_size=64).digest())
    trusted = key.sign(signature + comment.encode())
    text = (
        "untrusted comment: signature from cursor-byok secret key\n"
        + base64.b64encode(b"ED" + key_id + signature).decode()
        + "\ntrusted comment: "
        + comment
        + "\n"
        + base64.b64encode(trusted).decode()
        + "\n"
    )
    return base64.b64encode(text.encode()).decode()


def write(path: Path, text: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


def nsh_manifest_json(version: str = "1.2.3", build: int = 1) -> str:
    return json.dumps({
        "name": "Cursor BYOK",
        "id": "dev.cursorbyok.desktop",
        "version": version,
        "build": build,
        "icon": "assets/icon.png",
        "singleInstance": True,
        "rust": ".",
    }, indent=2) + "\n"


def channel_json(endpoints: list[str], public_key: str = "configured-key") -> str:
    return json.dumps({
        "updater_endpoints": endpoints,
        "updater_pubkey": public_key,
        "bundle_resources": ["LICENSE", "THIRD-PARTY-LICENSES.md"],
    }, indent=2) + "\n"


def desktop_cargo_toml(version: str = "1.2.3") -> str:
    return (
        "[package]\n"
        'name = "nsh-app-cursor-byok"\n'
        f"version = {json.dumps(version)}\n"
        'edition = "2024"\n\n'
        "[dependencies]\n"
        'nsh-core = "=0.9.0"\n'
        'nsh-base = "=0.9.0"\n'
    )


class FakeOss:
    """Speaks just enough of the OSS REST API for release.publish, on localhost."""

    def __init__(self):
        self.objects = {}
        self.requests = []
        self.status_for_get = 200
        outer = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def respond(self):
                key = unquote(self.path.split("?", 1)[0]).removeprefix("/cursor-byok/")
                length = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(length)
                outer.requests.append((self.command, key, self.headers.get("Cache-Control")))
                if self.command == "PUT":
                    outer.objects[key] = {
                        "Cache-Control": self.headers.get("Cache-Control"),
                        "md5": hashlib.md5(body).hexdigest().upper(),
                        "body": body,
                    }
                    status = 200
                elif self.command == "GET":
                    status = outer.status_for_get if key in outer.objects else 404
                else:
                    status = 200 if key in outer.objects else 404
                payload = (
                    outer.objects[key].get("body", b"")
                    if self.command == "GET" and status == 200 and key in outer.objects
                    else b""
                )
                self.send_response(status)
                self.send_header("ETag", f'"{outer.objects.get(key, {}).get("md5", "missing")}"')
                self.send_header("x-oss-request-id", "test")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            do_PUT = do_HEAD = do_GET = respond

        self.server = HTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.channel = release.Channel(bucket="cursor-byok", endpoint=url, base_url=f"{url}/cursor-byok")

    def bucket(self):
        return oss2.Bucket(oss2.Auth("key-id", "key-secret"), self.channel.endpoint, self.channel.bucket)

    def store(self, key: str, content: bytes) -> None:
        self.objects[key] = {
            "Cache-Control": release.IMMUTABLE,
            "md5": hashlib.md5(content).hexdigest().upper(),
            "body": content,
        }

    def uploads(self) -> list[tuple[str, str]]:
        return [(method, key) for method, key, _ in self.requests if method == "PUT"]

    def close(self):
        self.server.shutdown()
        self.server.server_close()


class ReleaseTestCase(unittest.TestCase):
    def setUp(self):
        self._temporary = tempfile.TemporaryDirectory()
        self.root = Path(self._temporary.name)
        self.addCleanup(self._temporary.cleanup)
        self.stdout = io.StringIO()
        redirect = contextlib.redirect_stdout(self.stdout)
        redirect.__enter__()
        self.addCleanup(redirect.__exit__, None, None, None)
        self.key_id = os.urandom(8)
        if Ed25519PrivateKey:
            self.signing_key = Ed25519PrivateKey.generate()
            self.public_key = public_key_b64(self.signing_key, self.key_id)
            secret_material = secret_key_b64(self.signing_key, self.key_id)
        else:
            self.signing_key = None
            self.public_key = "configured-key"
            secret_material = "secret"
            dummy_pub = b"Ed" + (b"\x00" * 40)
            for fn, replacement in (
                ("verify_manifest_signature", lambda *args: None),
                ("sign_manifest", self._fake_sign_manifest),
                ("derive_minisign_public_key", lambda *args: (dummy_pub, "configured-key")),
                ("decode_minisign_public_key", lambda *args: dummy_pub),
            ):
                patcher = mock.patch.object(release, fn, replacement)
                patcher.start()
                self.addCleanup(patcher.stop)

        self.stage = self.root / "target/publish"
        self.version_dir = self.stage / "1.2.3"
        write(self.root / "LICENSE", "MIT License")
        write(self.root / "THIRD-PARTY-LICENSES.md", "MIT License")
        write(self.root / "apps/desktop/icons/icon.icns", "icns")
        self.manifest = write(self.root / "apps/desktop/nsh.json", nsh_manifest_json("1.2.3"))
        self.desktop_cargo_manifest = write(self.root / "apps/desktop/Cargo.toml", desktop_cargo_toml("1.2.3"))
        self.channel_manifest = write(
            self.root / "support/release/channel.json",
            channel_json([f"{BASE_URL}/latest.json"], self.public_key),
        )
        write(self.root / "notes/1.2.3.md", "# Cursor BYOK v1.2.3\n")
        self.key = write(self.root / "sign/updater-private.key", secret_material)
        write(self.root / "sign/updater-private.key.pub", self.public_key)

        patchers = [
            mock.patch.object(release, name, replacement)
            for name, replacement in (
                ("DESKTOP", self.root / "apps/desktop"),
                ("DESKTOP_MANIFEST", self.manifest),
                ("DESKTOP_CARGO_MANIFEST", self.desktop_cargo_manifest),
                ("CHANNEL_MANIFEST", self.channel_manifest),
                ("RELEASE_NOTES", self.root / "notes"),
                ("ROOT", self.root),
                ("SIGNING_DIR", self.root / "signing"),
                ("check_calls_store", mock.Mock()),
            )
        ]
        for patcher in patchers:
            patcher.start()
            self.addCleanup(patcher.stop)

        apple = {name: "" for name in os.environ if name.startswith("APPLE_")}
        if apple:
            environment = mock.patch.dict("os.environ", apple)
            environment.start()
            self.addCleanup(environment.stop)

    def _fake_sign_manifest(self, manifest_path: Path, _key_path: Path) -> Path:
        sig = manifest_path.with_name(manifest_path.name + ".sig")
        write(sig, "fake-sig\n")
        return sig

    def sign_manifest_bytes(self, data: bytes) -> str:
        if self.signing_key is None:
            return "fake-sig\n"
        return base64.b64encode(self.signing_key.sign(release.NSH_MANIFEST_CONTEXT + data)).decode() + "\n"

    def stage_signing_material(self) -> Path:
        directory = self.root / "signing"
        write(directory / "build.keychain-db", "not a real keychain")
        write(directory / "keychain.password", "keychain secret\n")
        write(
            directory / "notary.env",
            'APPLE_ID="developer@example.com"\nAPPLE_APP_SPECIFIC_PASSWORD=app-specific\nAPPLE_TEAM_ID=TEAM123\n',
        )
        return directory

    def security(self, *arguments: str) -> str:
        if arguments[0] == "list-keychains" and "-s" not in arguments:
            return '    "/Users/example/Library/Keychains/login.keychain-db"\n'
        if arguments[0] == "find-identity":
            return (
                '  1) 0123456789ABCDEF0123456789ABCDEF01234567 '
                '"Developer ID Application: Example (TEAM123)"\n     1 valid identities found\n'
            )
        return ""

    def stage_macos(self) -> None:
        self.stage_artifact(MACOS_ARTIFACT)
        write(self.version_dir / "cursor-byok-1.2.3-macos-arm64.dmg", "dmg")

    def stage_windows(self) -> None:
        self.stage_artifact(WINDOWS_ARTIFACT)

    def stage_artifact(self, name: str) -> Path:
        return write(self.version_dir / name, name)


class AppleSigningTests(ReleaseTestCase):
    LOGIN = "/Users/example/Library/Keychains/login.keychain-db"

    def test_without_signing_material_the_bundle_is_signed_ad_hoc(self):
        with mock.patch.object(release, "security") as security:
            with release.apple_signing() as env:
                self.assertEqual(env, {"APPLE_SIGNING_IDENTITY": "-"})
        security.assert_not_called()

    def test_an_identity_from_the_environment_is_used_as_is(self):
        environment = {"APPLE_SIGNING_IDENTITY": "Developer ID Application: Someone (TEAM1)", "APPLE_TEAM_ID": "TEAM1"}
        with mock.patch.dict("os.environ", environment, clear=True), mock.patch.object(release, "security") as security:
            with release.apple_signing() as env:
                self.assertEqual(
                    env,
                    {"APPLE_SIGNING_IDENTITY": "Developer ID Application: Someone (TEAM1)", "APPLE_TEAM_ID": "TEAM1"},
                )
        security.assert_not_called()

    def test_the_keychain_is_unlocked_for_the_build_and_the_search_list_restored(self):
        self.stage_signing_material()
        keychain = str(self.root / "signing/build.keychain-db")
        with mock.patch.object(release, "security", side_effect=self.security) as security:
            with release.apple_signing() as env:
                inside = [call.args for call in security.call_args_list]
                self.assertEqual(
                    env,
                    {
                        "APPLE_SIGNING_IDENTITY": "Developer ID Application: Example (TEAM123)",
                        "APPLE_ID": "developer@example.com",
                        "APPLE_PASSWORD": "app-specific",
                        "APPLE_TEAM_ID": "TEAM123",
                    },
                )
        self.assertEqual(
            inside,
            [
                ("list-keychains", "-d", "user"),
                ("unlock-keychain", "-p", "keychain secret", keychain),
                ("list-keychains", "-d", "user", "-s", keychain, self.LOGIN),
                ("find-identity", "-v", "-p", "codesigning", keychain),
            ],
        )
        self.assertEqual(
            [call.args for call in security.call_args_list][len(inside) :],
            [("list-keychains", "-d", "user", "-s", self.LOGIN), ("lock-keychain", keychain)],
        )

    def test_a_wrong_keychain_password_is_reported_without_echoing_the_password(self):
        self.stage_signing_material()

        def refusing(*arguments: str) -> str:
            if arguments[0] == "unlock-keychain":
                raise release.ReleaseError("security unlock-keychain failed: password is not correct")
            return self.security(*arguments)

        with mock.patch.object(release, "security", side_effect=refusing):
            with self.assertRaises(release.ReleaseError) as stopped:
                with release.apple_signing():
                    self.fail("the keychain must not be usable with a wrong password")
        self.assertNotIn("keychain secret", str(stopped.exception))


class NotarizeTests(ReleaseTestCase):
    CREDENTIALS = {"APPLE_ID": "developer@example.com", "APPLE_PASSWORD": "app-specific", "APPLE_TEAM_ID": "TEAM123"}

    def test_a_file_that_already_has_a_ticket_is_not_submitted_again(self):
        dmg = write(self.root / "installer.dmg", "dmg")
        with mock.patch.object(release, "checked", return_value=(0, "")) as checked:
            release.notarize(dmg, self.CREDENTIALS)
        self.assertEqual([call.args[0][:3] for call in checked.call_args_list], [["xcrun", "stapler", "validate"]])

    def test_the_file_is_submitted_with_the_credentials_and_then_stapled(self):
        dmg = write(self.root / "installer.dmg", "dmg")
        replies = [
            (1, "does not have a ticket stapled to it"),
            (0, '{"id": "abc-123", "status": "Accepted", "message": "Processing complete"}'),
            (0, "The staple and validate action worked!"),
        ]
        with mock.patch.object(release, "checked", side_effect=replies) as checked:
            release.notarize(dmg, self.CREDENTIALS)
        submit = checked.call_args_list[1].args[0]
        self.assertEqual(submit[:6], ["xcrun", "notarytool", "submit", str(dmg), "--wait", "--output-format"])
        for flag, value in (("--apple-id", "developer@example.com"), ("--password", "app-specific"), ("--team-id", "TEAM123")):
            self.assertEqual(submit[submit.index(flag) + 1], value)
        self.assertEqual(checked.call_args_list[2].args[0][:4], ["xcrun", "stapler", "staple", str(dmg)])


class VerifyMacosSignatureTests(ReleaseTestCase):
    def archive(self, names: list[str]) -> Path:
        archive = self.root / "bundle.app.tar.gz"
        with tarfile.open(archive, "w:gz") as tar:
            for name in names:
                member = tarfile.TarInfo(name)
                payload = name.encode()
                member.size = len(payload)
                tar.addfile(member, io.BytesIO(payload))
        return archive

    def test_an_archive_without_exactly_one_app_is_an_error(self):
        archive = self.archive(["Cursor BYOK.app/Contents/Info.plist", "Other.app/Contents/Info.plist"])
        with self.assertRaisesRegex(release.ReleaseError, "exactly one .app"):
            release.verify_macos_signature(archive, None, False)

    def test_an_ad_hoc_bundle_is_only_checked_for_a_valid_signature(self):
        archive = self.archive(["Cursor BYOK.app/Contents/Info.plist"])
        with mock.patch.object(release, "checked", return_value=(0, "")) as checked:
            release.verify_macos_signature(archive, None, False)
        self.assertEqual([call.args[0][:1] for call in checked.call_args_list], [["codesign"]])


class BuildMacosTests(ReleaseTestCase):
    """build-macos packaging an NSH .app bundle from apps/desktop/nsh.json."""

    def setUp(self):
        super().setUp()
        self.commands = []

        def fake_run(title, command, cwd=release.ROOT, env=None):
            self.commands.append((title, command, cwd, env))
            if command[:2] == ["nsh", "package"]:
                out_dir = Path(command[command.index("--out") + 1])
                app = out_dir / "Cursor BYOK.app/Contents"
                (app / "MacOS").mkdir(parents=True, exist_ok=True)
                (app / "Resources/nsh").mkdir(parents=True, exist_ok=True)
                write(app / "MacOS/CursorBYOK", "macho-binary")
                write(app / "Resources/nsh/app.json", self.manifest.read_text(encoding="utf-8"))
                with (app / "Info.plist").open("wb") as fp:
                    plistlib.dump({
                        "CFBundleDisplayName": "Cursor BYOK",
                        "CFBundleExecutable": "CursorBYOK",
                        "CFBundleIdentifier": "dev.cursorbyok.desktop",
                        "CFBundleName": "Cursor BYOK",
                        "CFBundleShortVersionString": "1.2.3",
                        "CFBundleVersion": "1",
                    }, fp)
            elif command[0] == "hdiutil":
                write(Path(command[-1]), "dmg-bytes")

        patcher = mock.patch.object(release, "run", fake_run)
        patcher.start()
        self.addCleanup(patcher.stop)

        self.verified = mock.Mock()
        patcher = mock.patch.object(release, "verify_macos_signature", self.verified)
        patcher.start()
        self.addCleanup(patcher.stop)

        self.notarized_paths = []
        patcher = mock.patch.object(release, "notarize", lambda p, _s: self.notarized_paths.append(p.name))
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_packages_nsh_app_bundle_tarball_and_dmg(self):
        release.build_macos(stage=self.stage)
        bundle_out = self.root / "target/aarch64-apple-darwin/release/bundle/macos"
        self.assertEqual(
            self.commands[0][1],
            [
                "nsh", "package", "--target", "macos", "--arch", "arm64",
                "--icon", "assets/icon.png", "--out", str(bundle_out),
            ],
        )
        self.assertEqual(self.commands[0][2], self.root / "apps/desktop")
        self.assertEqual(
            sorted(path.name for path in self.version_dir.iterdir()),
            [MACOS_ARTIFACT, "cursor-byok-1.2.3-macos-arm64.dmg"],
        )
        with tarfile.open(self.version_dir / MACOS_ARTIFACT, "r:gz") as tar:
            members = set(tar.getnames())
            self.assertIn("Cursor BYOK.app/Contents/Info.plist", members)
            self.assertIn("Cursor BYOK.app/Contents/MacOS/CursorBYOK", members)
            self.assertIn("Cursor BYOK.app/Contents/Resources/icon.icns", members)
            self.assertIn("Cursor BYOK.app/Contents/Resources/licenses/LICENSE", members)
            plist = plistlib.loads(tar.extractfile("Cursor BYOK.app/Contents/Info.plist").read())
            self.assertEqual(plist["CFBundleShortVersionString"], "1.2.3")
            self.assertEqual(plist["CFBundleExecutable"], "CursorBYOK")

        written = release.write_manifests(self.stage, BASE_URL, key=self.key)
        self.assertEqual([path.name for path in written], ["latest.json", "latest.json.sig"])
        manifest = json.loads((self.stage / "latest.json").read_text(encoding="utf-8"))
        self.assertEqual(manifest["id"], "dev.cursorbyok.desktop")
        self.assertEqual(manifest["version"], "1.2.3")
        self.assertIn("macos-aarch64", manifest["platforms"])
        self.assertEqual(
            manifest["platforms"]["macos-aarch64"]["sha256"],
            hashlib.sha256((self.version_dir / MACOS_ARTIFACT).read_bytes()).hexdigest(),
        )
        self.verified.assert_called_once_with(
            self.version_dir / MACOS_ARTIFACT,
            self.version_dir / "cursor-byok-1.2.3-macos-arm64.dmg",
            False,
        )

    def test_signing_material_notarizes_app_and_dmg(self):
        self.stage_signing_material()
        with mock.patch.object(release, "security", side_effect=self.security):
            release.build_macos(stage=self.stage)
        self.assertEqual(self.notarized_paths, ["Cursor BYOK.app", "cursor-byok-1.2.3-macos-arm64.dmg"])
        self.verified.assert_called_once_with(
            self.version_dir / MACOS_ARTIFACT,
            self.version_dir / "cursor-byok-1.2.3-macos-arm64.dmg",
            True,
        )

    def test_installer_can_be_skipped(self):
        release.build_macos(installer=None, stage=self.stage)
        self.assertFalse((self.version_dir / "cursor-byok-1.2.3-macos-arm64.dmg").exists())

    def test_mismatched_desktop_crate_version_blocks_packaging(self):
        write(self.desktop_cargo_manifest, desktop_cargo_toml("9.9.9"))
        with self.assertRaisesRegex(release.ReleaseError, "does not match apps/desktop/nsh.json"):
            release.build_macos(stage=self.stage)
        self.assertEqual(self.commands, [])

    def test_an_intel_target_gets_its_own_platform_and_installer_names(self):
        release.build_macos(target="x86_64-apple-darwin", stage=self.stage)
        bundle_out = self.root / "target/x86_64-apple-darwin/release/bundle/macos"
        self.assertIn(
            [
                "nsh", "package", "--target", "macos", "--arch", "x86_64",
                "--icon", "assets/icon.png", "--out", str(bundle_out),
            ],
            [command for _, command, _, _ in self.commands],
        )
        self.assertEqual(
            sorted(path.name for path in self.version_dir.iterdir()),
            [
                "cursor-byok-1.2.3-macos-x64.dmg",
                "cursor-byok-1.2.3-macos-x86_64.app.tar.gz",
            ],
        )


@unittest.skipUnless(Ed25519PrivateKey, "cryptography is not installed")
class BuildWindowsTests(ReleaseTestCase):
    """build-windows packages a single-root NSH updater zip and NSIS installer."""

    def setUp(self):
        super().setUp()
        self.exe = write(self.root / "from-windows/cursor-byok-desktop.exe", "MZ fake executable")

    def test_packages_windows_zip_under_single_app_folder(self):
        setup = write(self.root / "from-windows/Cursor BYOK_1.2.3_x64-setup.exe", "setup")
        release.build_windows(self.exe, setup, self.stage)
        with zipfile.ZipFile(self.version_dir / WINDOWS_ARTIFACT) as archive:
            self.assertEqual(
                sorted(archive.namelist()),
                sorted(f"Cursor BYOK/{name}" for name in release.WINDOWS_PAYLOAD),
            )
            self.assertEqual(archive.read("Cursor BYOK/cursor-byok-desktop.exe"), b"MZ fake executable")
        self.assertEqual((self.version_dir / "cursor-byok-1.2.3-windows-x64-setup.exe").read_text(), "setup")

        written = release.write_manifests(self.stage, BASE_URL, key=self.key)
        self.assertEqual([path.name for path in written], ["latest.json", "latest.json.sig"])
        manifest = json.loads((self.stage / "latest.json").read_text(encoding="utf-8"))
        self.assertIn("windows-x86_64", manifest["platforms"])

    def test_packages_nsh_windows_bundle_siblings_and_rebuilds_when_bundle_changes(self):
        bundle_dir = self.root / "from-windows-nsh"
        exe = write(bundle_dir / "cursor-byok-desktop.exe", "MZ nsh exe")
        write(bundle_dir / "dxcompiler.dll", "dll-bytes")
        bytecode = write(bundle_dir / "nsh/bundle.nshc", "bytecode-v1")
        write(bundle_dir / "nsh/app.json", '{"name":"Cursor BYOK"}')
        setup = write(self.root / "from-windows/setup.exe", "setup")

        release.build_windows(exe, setup, self.stage)
        archive_path = self.version_dir / WINDOWS_ARTIFACT
        with zipfile.ZipFile(archive_path) as archive:
            self.assertEqual(
                sorted(archive.namelist()),
                [
                    "Cursor BYOK/LICENSE",
                    "Cursor BYOK/THIRD-PARTY-LICENSES.md",
                    "Cursor BYOK/cursor-byok-desktop.exe",
                    "Cursor BYOK/dxcompiler.dll",
                    "Cursor BYOK/nsh/app.json",
                    "Cursor BYOK/nsh/bundle.nshc",
                ],
            )
            self.assertEqual(archive.read("Cursor BYOK/nsh/bundle.nshc"), b"bytecode-v1")

        # Updating bundle bytecode must rebuild the zip instead of reusing stale cache.
        write(bytecode, "bytecode-v2")
        release.build_windows(exe, setup, self.stage)
        with zipfile.ZipFile(archive_path) as archive:
            self.assertEqual(archive.read("Cursor BYOK/nsh/bundle.nshc"), b"bytecode-v2")

    def test_windows_nsis_installer_script_includes_nsh_bundle_files_and_uninstall_dirs(self):
        bundle_dir = self.root / "from-windows-nsis"
        exe = write(bundle_dir / "cursor-byok-desktop.exe", "MZ nsh exe")
        write(bundle_dir / "dxcompiler.dll", "dll-bytes")
        write(bundle_dir / "nsh/bundle.nshc", "bytecode")
        write(bundle_dir / "nsh/assets/icon.svg", "<svg/>")
        write(self.root / "apps/desktop/icons/icon.ico", "ico")
        captured = {}

        def fake_run(_label, command):
            nsi_text = Path(command[-1]).read_text(encoding="utf-8-sig")
            captured["nsi"] = nsi_text

        with mock.patch.object(release.shutil, "which", return_value="/usr/bin/makensis"), mock.patch.object(
            release, "run", side_effect=fake_run
        ):
            release.build_windows_nsis_installer(
                exe,
                self.version_dir / "cursor-byok-1.2.3-windows-x64-setup.exe",
                release.read_desktop_metadata(),
            )

        nsi = captured["nsi"]
        self.assertIn('SetOutPath "$INSTDIR\\nsh\\assets"', nsi)
        self.assertIn('File "/oname=bundle.nshc"', nsi)
        self.assertIn('File "/oname=dxcompiler.dll"', nsi)
        self.assertIn('File "/oname=LICENSE"', nsi)
        self.assertIn('File "/oname=THIRD-PARTY-LICENSES.md"', nsi)
        self.assertIn('Delete "$INSTDIR\\LICENSE"', nsi)
        self.assertIn('Delete "$INSTDIR\\THIRD-PARTY-LICENSES.md"', nsi)
        self.assertNotIn("licenses", nsi)
        self.assertIn('WriteUninstaller "$INSTDIR\\unins000.exe"', nsi)
        self.assertIn(
            'WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" "$\\"$INSTDIR\\unins000.exe$\\""',
            nsi,
        )
        self.assertIn('Delete "$INSTDIR\\unins000.exe"', nsi)
        self.assertNotIn("uninstall.exe", nsi)
        self.assertIn('Delete "$INSTDIR\\nsh\\assets\\icon.svg"', nsi)
        self.assertIn('RMDir "$INSTDIR\\nsh\\assets"', nsi)
        self.assertIn('RMDir "$INSTDIR\\nsh"', nsi)
        self.assertLess(
            nsi.index('RMDir "$INSTDIR\\nsh\\assets"'),
            nsi.index('RMDir "$INSTDIR\\nsh"'),
        )

    def test_build_windows_requires_makensis_and_icon_by_default(self):
        with mock.patch.object(release.shutil, "which", return_value=None):
            with self.assertRaisesRegex(release.ReleaseError, "makensis is not installed"):
                release.build_windows(self.exe, stage=self.stage)

        with mock.patch.object(release.shutil, "which", return_value="/usr/bin/makensis"):
            with self.assertRaisesRegex(release.ReleaseError, "missing Windows installer icon"):
                release.build_windows(self.exe, stage=self.stage)

        write(self.root / "apps/desktop/icons/icon.ico", "ico")
        setup_out = self.version_dir / "cursor-byok-1.2.3-windows-x64-setup.exe"

        def fake_run(_label, _command):
            write(setup_out, "nsis-setup")

        with mock.patch.object(release.shutil, "which", return_value="/usr/bin/makensis"), mock.patch.object(
            release, "run", side_effect=fake_run
        ):
            release.build_windows(self.exe, stage=self.stage)
        self.assertEqual(setup_out.read_text(encoding="utf-8"), "nsis-setup")

    def test_build_windows_no_installer_skips_setup_exe(self):
        with mock.patch.object(release.shutil, "which", return_value=None):
            release.build_windows(self.exe, stage=self.stage, installer=False)
        self.assertTrue((self.version_dir / WINDOWS_ARTIFACT).is_file())
        self.assertFalse((self.version_dir / "cursor-byok-1.2.3-windows-x64-setup.exe").exists())

        setup = write(self.root / "from-windows/setup.exe", "setup")
        with self.assertRaisesRegex(release.ReleaseError, "--no-installer cannot be combined with --setup"):
            release.build_windows(self.exe, setup, stage=self.stage, installer=False)

    def test_cli_build_windows_no_installer_flag(self):
        with mock.patch.object(release, "STAGE", self.stage), mock.patch.object(
            release.shutil, "which", return_value=None
        ):
            self.assertEqual(
                release.main(["build-windows", "--exe", str(self.exe), "--no-installer"]),
                0,
            )
        self.assertTrue((self.version_dir / WINDOWS_ARTIFACT).is_file())
        self.assertFalse((self.version_dir / "cursor-byok-1.2.3-windows-x64-setup.exe").exists())

    def test_a_missing_executable_is_reported_before_anything_is_built(self):
        with self.assertRaisesRegex(release.ReleaseError, "--exe: no such file"):
            release.build_windows(self.root / "nowhere.exe", stage=self.stage)


@unittest.skipUnless(Ed25519PrivateKey, "cryptography is not installed")
class SignatureTests(ReleaseTestCase):
    def setUp(self):
        super().setUp()
        self.manifest_file = write(self.root / "latest.json", '{"id":"dev.cursorbyok.desktop","version":"1.2.3"}\n')

    def test_sign_manifest_roundtrips_with_verify_and_keygen(self):
        gen_key = self.root / "generated/test.key"
        _, pub_b64 = release.generate_keypair(gen_key)
        sig_path = release.sign_manifest(self.manifest_file, gen_key)
        release.verify_manifest_signature(
            self.manifest_file.read_bytes(), sig_path.read_text(encoding="utf-8"), pub_b64
        )
        self.assertEqual(len(base64.b64decode(release.nsh_public_key(pub_b64))), 32)

    def test_signature_by_another_key_is_rejected(self):
        other = Ed25519PrivateKey.generate()
        other_sig = base64.b64encode(
            other.sign(release.NSH_MANIFEST_CONTEXT + self.manifest_file.read_bytes())
        ).decode()
        with self.assertRaisesRegex(release.ReleaseError, "does not match"):
            release.verify_manifest_signature(
                self.manifest_file.read_bytes(), other_sig, self.public_key
            )

    def test_signature_of_modified_manifest_is_rejected(self):
        sig_path = release.sign_manifest(self.manifest_file, self.key)
        with self.assertRaisesRegex(release.ReleaseError, "does not match"):
            release.verify_manifest_signature(
                b'{"version":"9.9.9"}\n', sig_path.read_text(encoding="utf-8"), self.public_key
            )


class ChannelTests(ReleaseTestCase):
    def test_channel_is_derived_from_the_updater_endpoint_and_validates_manifests(self):
        self.assertEqual(
            release.load_channel(self.manifest, self.channel_manifest),
            release.Channel(
                bucket="cursor-byok", endpoint="https://oss-cn-guangzhou.aliyuncs.com", base_url=BASE_URL
            ),
        )
        self.assertEqual(release.desktop_crate_version(self.desktop_cargo_manifest, "1.2.3"), "1.2.3")
        bad_crate = write(self.root / "bad-desktop.toml", '[package]\nname = "other"\nversion = "1.2.3"\n')
        with self.assertRaisesRegex(release.ReleaseError, "nsh-app-cursor-byok"):
            release.desktop_crate_version(bad_crate)
        with self.assertRaisesRegex(release.ReleaseError, "does not match apps/desktop/nsh.json"):
            release.desktop_crate_version(self.desktop_cargo_manifest, "9.9.9")

    def test_channel_rejects_plain_http_and_non_oss_hosts(self):
        for endpoint in (
            "http://cursor-byok.oss-cn-guangzhou.aliyuncs.com/latest.json",
            "https://download.example.com/latest.json",
            f"{BASE_URL}/releases/latest.json",
            f"{BASE_URL}/latest.json?token=1",
        ):
            with self.subTest(endpoint=endpoint):
                cfg = write(self.root / "other-channel.json", channel_json([endpoint]))
                with self.assertRaises(release.ReleaseError):
                    release.load_channel(self.manifest, cfg)

    def test_channel_rejects_more_than_one_endpoint(self):
        cfg = write(self.root / "two-channel.json", channel_json(["a", "b"]))
        with self.assertRaisesRegex(release.ReleaseError, "exactly one"):
            release.load_channel(self.manifest, cfg)


class KeycheckTests(ReleaseTestCase):
    @unittest.skipUnless(Ed25519PrivateKey, "cryptography is not installed")
    def test_keycheck_passes_when_derived_public_key_matches_without_pub_file(self):
        (self.root / "sign/updater-private.key.pub").unlink()
        release.keycheck(self.key, self.manifest, self.channel_manifest)
        self.assertIn("matches the updater public key", self.stdout.getvalue())

    @unittest.skipUnless(Ed25519PrivateKey, "cryptography is not installed")
    def test_keycheck_accepts_matching_payload_with_different_untrusted_comment(self):
        pub = self.signing_key.public_key().public_bytes(
            serialization.Encoding.Raw, serialization.PublicFormat.Raw
        )
        # Standard minisign comment displays key_id in reversed byte order.
        alt_text = (
            f"untrusted comment: minisign public key: {self.key_id[::-1].hex().upper()}\n"
            + base64.b64encode(b"Ed" + self.key_id + pub).decode()
            + "\n"
        )
        alt_b64 = base64.b64encode(alt_text.encode()).decode()
        alt_channel = write(
            self.root / "support/release/alt-channel.json",
            channel_json([f"{BASE_URL}/latest.json"], alt_b64),
        )
        release.keycheck(self.key, self.manifest, alt_channel)
        self.assertIn("matches the updater public key", self.stdout.getvalue())

    @unittest.skipUnless(Ed25519PrivateKey, "cryptography is not installed")
    def test_keycheck_rejects_mismatched_private_key_even_with_forged_pub_file(self):
        other_priv = Ed25519PrivateKey.generate()
        other_id = os.urandom(8)
        other_key = write(self.root / "sign/other.key", secret_key_b64(other_priv, other_id))
        write(self.root / "sign/other.key.pub", self.public_key)
        _, expected_derived = release.derive_minisign_public_key(other_key)
        with self.assertRaises(release.ReleaseError) as stopped:
            release.keycheck(other_key, self.manifest, self.channel_manifest)
        self.assertIn(f"set updater_pubkey to:\n{expected_derived}", str(stopped.exception))

    def test_keycheck_explains_how_to_create_a_missing_key(self):
        with self.assertRaisesRegex(release.ReleaseError, "keygen"):
            release.keycheck(self.root / "sign/absent.key", self.manifest, self.channel_manifest)


class PlanTests(ReleaseTestCase):
    def stage_everything(self) -> None:
        self.stage_macos()
        self.stage_windows()
        release.write_manifests(self.stage, BASE_URL, key=self.key)

    def test_manifests_are_revalidated_and_artifacts_cached_forever(self):
        self.stage_everything()
        uploads = release.plan_uploads(self.stage, "1.2.3", BASE_URL)
        self.assertEqual(
            [(upload.key, upload.cache_control) for upload in uploads],
            [
                ("latest.json", release.REVALIDATE),
                ("latest.json.sig", release.REVALIDATE),
                (f"1.2.3/{MACOS_ARTIFACT}", release.IMMUTABLE),
                ("1.2.3/cursor-byok-1.2.3-macos-arm64.dmg", release.IMMUTABLE),
                (f"1.2.3/{WINDOWS_ARTIFACT}", release.IMMUTABLE),
            ],
        )


@unittest.skipUnless(oss2 and Ed25519PrivateKey, "oss2 and cryptography are required")
class PublishTests(ReleaseTestCase):
    def setUp(self):
        super().setUp()
        self.oss = FakeOss()
        self.addCleanup(self.oss.close)

    def publish(self, **options):
        options.setdefault("key", self.key)
        release.publish(self.stage, channel=self.oss.channel, bucket=self.oss.bucket(), **options)

    def test_publish_uploads_everything_with_cache_rules_then_verifies_public_reads(self):
        self.stage_macos()
        self.stage_windows()
        self.publish()
        self.assertIn(f"uploaded {self.oss.channel.base_url}/latest.json.sig", self.stdout.getvalue())
        self.assertIn(f"uploaded {self.oss.channel.base_url}/latest.json", self.stdout.getvalue())
        put_keys = [key for _, key in self.oss.uploads()]
        self.assertEqual(put_keys[-2:], ["latest.json.sig", "latest.json"])

    def test_open_bucket_loads_credentials_from_signing_oss_env_when_env_unset(self):
        signing = self.root / "signing"
        write(
            signing / "oss.env",
            "OSS_ACCESS_KEY_ID=test-id\nOSS_ACCESS_KEY_SECRET=test-secret\n",
        )
        clean_env = {
            k: v for k, v in os.environ.items() if not k.startswith("OSS_")
        }
        with unittest.mock.patch.dict(os.environ, clean_env, clear=True):
            bucket = release.open_bucket(self.oss.channel, signing_dir=signing)
        self.assertEqual(bucket.bucket_name, self.oss.channel.bucket)


class CallsStoreGateTests(unittest.TestCase):
    @mock.patch.object(release.os, "environ", {
        "PATH": "bin", "TAURI_SIGNING_PRIVATE_KEY": "unused", "APPLE_PASSWORD": "unused",
        "OSS_SESSION_TOKEN": "unused", "UPDATER_KEY": "unused",
    })
    @mock.patch.object(release, "load_channel")
    @mock.patch.object(release, "keycheck")
    def test_failed_calls_store_tests_block_signing_and_publishing(self, keycheck, load_channel):
        keycheck.side_effect = AssertionError("signing key accessed before checks passed")
        load_channel.side_effect = AssertionError("publication started before checks passed")
        for args in (["build-macos"], ["build-windows", "--exe", __file__], ["publish", "--force"]):
            with self.subTest(command=args[0]), mock.patch.object(release.subprocess, "run") as process:
                process.side_effect = release.subprocess.CalledProcessError(101, "cargo")
                stderr = io.StringIO()
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(stderr):
                    self.assertEqual(release.main(args), 1)
                self.assertIn("testing sqlite call store failed with exit status 101", stderr.getvalue())
                process.assert_called_once_with(
                    ["cargo", "test", "--locked", "-p", "nsh-app-cursor-byok", "--lib", "--", "calls::"],
                    cwd=release.ROOT, env={"PATH": "bin"}, check=True,
                )


class CommandLineTests(ReleaseTestCase):
    def test_keycheck_failure_is_reported_with_a_non_zero_exit_status(self):
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            status = release.main(["keycheck", "--key", str(self.root / "sign/absent.key")])
        self.assertEqual(status, 1)
        self.assertIn("error: missing", stderr.getvalue())

    def test_plan_regenerates_the_manifests_then_lists_what_would_be_uploaded(self):
        self.stage_macos()
        write(self.stage / "latest.json", json.dumps({"version": "9.9.9", "platforms": {}}))
        self.assertEqual(release.main(["plan", "--dir", str(self.stage)]), 0)
        self.assertEqual(json.loads((self.stage / "latest.json").read_text())["version"], "1.2.3")


class CheckPublishedTests(ReleaseTestCase):
    def setUp(self):
        super().setUp()
        self.oss = FakeOss()
        self.addCleanup(self.oss.close)

    def test_allows_unpublished_version_when_channel_is_empty(self):
        release.check_not_published("1.2.3", channel=self.oss.channel)
        self.assertIn("1.2.3 is not published", self.stdout.getvalue())

    @unittest.skipUnless(oss2 and Ed25519PrivateKey, "oss2 and cryptography are required")
    def test_allows_newer_version_when_older_version_is_live(self):
        self.stage_macos()
        self.stage_windows()
        release.publish(self.stage, channel=self.oss.channel, bucket=self.oss.bucket(), key=self.key)
        release.check_not_published("1.2.4", channel=self.oss.channel)

    @unittest.skipUnless(oss2 and Ed25519PrivateKey, "oss2 and cryptography are required")
    def test_blocks_version_already_live_in_latest_json(self):
        self.stage_macos()
        self.stage_windows()
        release.publish(self.stage, channel=self.oss.channel, bucket=self.oss.bucket(), key=self.key)
        with self.assertRaisesRegex(release.ReleaseError, "already published at .*latest.json"):
            release.check_not_published("1.2.3", channel=self.oss.channel)

    @unittest.skipUnless(oss2 and Ed25519PrivateKey, "oss2 and cryptography are required")
    def test_blocks_older_version_whose_artifacts_still_exist_on_oss(self):
        self.stage_macos()
        self.stage_windows()
        release.publish(self.stage, channel=self.oss.channel, bucket=self.oss.bucket(), key=self.key)
        self.oss.bucket().put_object("latest.json", json.dumps({"version": "1.2.4"}).encode("utf-8"))
        with self.assertRaisesRegex(release.AlreadyPublishedError, "older than live version 1.2.4"):
            release.check_not_published("1.2.3", channel=self.oss.channel)

    def test_blocks_version_when_only_installer_artifact_exists_on_oss(self):
        self.oss.store("1.2.5/cursor-byok-1.2.5-macos-arm64.dmg", b"dmg")
        with self.assertRaisesRegex(release.AlreadyPublishedError, "already has published artifact"):
            release.check_not_published("1.2.5", channel=self.oss.channel)

    def test_rejects_non_object_latest_json_with_release_error(self):
        self.oss.store("latest.json", b"null")
        with self.assertRaisesRegex(release.ReleaseError, "must be a JSON object"):
            release.check_not_published("1.2.3", channel=self.oss.channel)

    @unittest.skipUnless(oss2 and Ed25519PrivateKey, "oss2 and cryptography are required")
    def test_publish_refuses_downgrade_unless_forced(self):
        self.stage_macos()
        self.stage_windows()
        self.oss.bucket().put_object("latest.json", json.dumps({"version": "2.0.0"}).encode("utf-8"))
        with self.assertRaisesRegex(release.ReleaseError, "refusing to downgrade"):
            release.publish(self.stage, channel=self.oss.channel, bucket=self.oss.bucket(), key=self.key)
        release.publish(
            self.stage,
            force=True,
            channel=self.oss.channel,
            bucket=self.oss.bucket(),
            key=self.key,
        )

    def test_fails_closed_on_unexpected_http_error(self):
        def failing_open(req, timeout=30):
            raise release.urllib.error.HTTPError(req.full_url, 503, "Unavailable", {}, None)

        with self.assertRaisesRegex(release.ReleaseError, "HTTP 503"):
            release.check_not_published("1.2.3", channel=self.oss.channel, open_url=failing_open)

    def test_cli_check_published_exits_2_when_published_and_1_on_error(self):
        self.oss.store("latest.json", json.dumps({"version": "1.2.3"}).encode("utf-8"))
        stderr = io.StringIO()
        with mock.patch.object(release, "load_channel", return_value=self.oss.channel):
            with contextlib.redirect_stderr(stderr):
                self.assertEqual(release.main(["check-published", "--version", "1.2.3"]), 2)
            self.assertEqual(release.main(["check-published", "--version", "1.2.4"]), 0)
            self.oss.store("latest.json", b"[]")
            with contextlib.redirect_stderr(stderr):
                self.assertEqual(release.main(["check-published", "--version", "1.2.4"]), 1)
        self.assertIn("already published", stderr.getvalue())


class CheckSyncTests(ReleaseTestCase):
    def setUp(self):
        super().setUp()
        self.origin_bare = self.root / "remotes/origin.git"
        self.mirror_bare = self.root / "remotes/mirror.git"
        self.work = self.root / "work"
        self.origin_bare.parent.mkdir(parents=True, exist_ok=True)
        self.work.mkdir(parents=True, exist_ok=True)
        self._git(self.origin_bare.parent, "init", "--bare", str(self.origin_bare))
        self._git(self.mirror_bare.parent, "init", "--bare", str(self.mirror_bare))
        self._git(self.work, "init")
        self._git(self.work, "checkout", "-B", "main")
        self._git(self.work, "config", "user.name", "Release Test")
        self._git(self.work, "config", "user.email", "release@example.com")
        self._git(self.work, "config", "commit.gpgsign", "false")
        self._git(self.work, "config", "tag.gpgsign", "false")
        self._git(self.work, "remote", "add", "origin", str(self.origin_bare))
        self._git(self.work, "remote", "add", "upstream", str(self.mirror_bare))
        write(self.work / "apps/desktop/nsh.json", nsh_manifest_json("1.2.3"))
        self._git(self.work, "add", ".")
        self._git(self.work, "commit", "-m", "initial release")
        self.commit1 = self._git(self.work, "rev-parse", "HEAD")
        self._git(self.work, "push", "origin", "main")
        self._git(self.work, "push", "upstream", "main")

    def _git(self, cwd: Path, *args: str) -> str:
        result = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, check=True)
        return result.stdout.strip()

    def _commit(self, content: str, message: str) -> str:
        write(self.work / "notes.txt", content)
        self._git(self.work, "add", "notes.txt")
        self._git(self.work, "commit", "-m", message)
        return self._git(self.work, "rev-parse", "HEAD")

    def test_pre_tag_sync_succeeds_and_ignores_sibling_or_namespaced_tags(self):
        for other_tag in ("v1.2.30", "archive/v1.2.3"):
            self._git(self.work, "tag", other_tag)
            self._git(self.work, "push", "origin", f"refs/tags/{other_tag}")
            self._git(self.work, "push", "upstream", f"refs/tags/{other_tag}")
        self.assertEqual(release.main(["check-sync", "--repo", str(self.work)]), 0)
        self.assertIn(f"refs/heads/main == {self.commit1}", self.stdout.getvalue())
        self.assertEqual(
            release.check_sync(repo=self.work, mirror="", tag="v1.2.3"),
            self.commit1,
        )
        with self.assertRaisesRegex(release.ReleaseError, r"local repository is missing refs/tags/v1\.2\.3"):
            release.check_sync(repo=self.work, tag="v1.2.3", require_tag=True)

    def test_require_tag_succeeds_for_annotated_and_lightweight_tags(self):
        self._git(self.work, "tag", "-a", "v1.2.3", "-m", "Cursor BYOK 1.2.3")
        self._git(self.work, "push", "origin", "refs/tags/v1.2.3")
        self._git(self.work, "push", "upstream", "refs/tags/v1.2.3")
        self.assertEqual(
            release.main(["check-sync", "--repo", str(self.work), "--require-tag"]),
            0,
        )
        # Lightweight tag is also supported when peeled ^{} is absent.
        self._git(self.work, "tag", "v1.2.4")
        self._git(self.work, "push", "origin", "refs/tags/v1.2.4")
        self._git(self.work, "push", "upstream", "refs/tags/v1.2.4")
        self.assertEqual(
            release.check_sync(repo=self.work, tag="v1.2.4", require_tag=True),
            self.commit1,
        )

    def test_blocks_when_mirror_main_is_behind_or_missing(self):
        commit2 = self._commit("v2", "second commit")
        self._git(self.work, "push", "origin", "main")
        with self.assertRaisesRegex(
            release.ReleaseError,
            rf"upstream refs/heads/main mismatch: expected {commit2}, actual {self.commit1}",
        ):
            release.check_sync(repo=self.work, tag="v1.2.3")

        # Empty bare repo passed directly as --mirror path reports missing branch.
        empty_bare = self.root / "remotes/empty.git"
        self._git(empty_bare.parent, "init", "--bare", str(empty_bare))
        with self.assertRaisesRegex(
            release.ReleaseError,
            rf"{re.escape(str(empty_bare))} is missing refs/heads/main \(expected {commit2}, actual missing\)",
        ):
            release.check_sync(repo=self.work, mirror=str(empty_bare), tag="v1.2.3")

    def test_blocks_mirror_dropped_tag_and_pre_existing_remote_tag(self):
        self._git(self.work, "tag", "-a", "v1.2.3", "-m", "Cursor BYOK 1.2.3")
        self._git(self.work, "push", "origin", "refs/tags/v1.2.3")
        # Pre-tag mode blocks when origin already has the tag.
        with self.assertRaisesRegex(release.ReleaseError, r"origin already has refs/tags/v1\.2\.3"):
            release.check_sync(repo=self.work, tag="v1.2.3")
        # --require-tag blocks when mirror lost/missing the tag in a race.
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            status = release.main(
                ["check-sync", "--repo", str(self.work), "--tag", "v1.2.3", "--require-tag"]
            )
        self.assertEqual(status, 1)
        self.assertIn("upstream is missing refs/tags/v1.2.3", stderr.getvalue())

    def test_blocks_when_local_or_remote_tag_points_to_wrong_commit(self):
        self._git(self.work, "tag", "-a", "v1.2.3", "-m", "stale tag")
        commit2 = self._commit("v2", "advance main")
        self._git(self.work, "push", "origin", "main")
        self._git(self.work, "push", "upstream", "main")

        # Pre-tag mode rejects stale local tag pointing to commit1 instead of commit2.
        with self.assertRaisesRegex(
            release.ReleaseError,
            rf"local refs/tags/v1\.2\.3 mismatch: expected {commit2}, actual {self.commit1}",
        ):
            release.check_sync(repo=self.work, tag="v1.2.3")

        # Push stale tag to upstream, then move local + origin tags to commit2 -> upstream mismatch.
        self._git(self.work, "push", "upstream", "refs/tags/v1.2.3")
        self._git(self.work, "tag", "-f", "-a", "v1.2.3", "-m", "fixed tag", commit2)
        self._git(self.work, "push", "origin", "refs/tags/v1.2.3")
        with self.assertRaisesRegex(
            release.ReleaseError,
            rf"upstream refs/tags/v1\.2\.3 mismatch: expected {commit2}, actual {self.commit1}",
        ):
            release.check_sync(repo=self.work, tag="v1.2.3", require_tag=True)


if __name__ == "__main__":
    unittest.main()
