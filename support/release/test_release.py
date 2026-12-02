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
import struct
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


def desktop_toml(
    endpoints: list[str],
    public_key: str = "configured-key",
    version: str = "1.2.3",
) -> str:
    return (
        "[package]\n"
        'name = "cursor-byok-desktop"\n'
        f"version = {json.dumps(version)}\n\n"
        "[package.metadata.cursor_byok]\n"
        'product_name = "Cursor BYOK"\n'
        'identifier = "dev.cursorbyok.desktop"\n'
        f"updater_endpoints = {json.dumps(endpoints)}\n"
        f"updater_pubkey = {json.dumps(public_key)}\n"
        'bundle_resources = ["LICENSE", "THIRD-PARTY-LICENSES.md"]\n'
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
                    }
                    status = 200
                elif self.command == "GET":
                    status = outer.status_for_get if key in outer.objects else 404
                else:
                    status = 200 if key in outer.objects else 404
                payload = json.dumps({"version": "1.2.3"}).encode() if self.command == "GET" and status == 200 else b""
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
            for fn in ("verify_signature", "sign_artifact"):
                patcher = mock.patch.object(
                    release,
                    fn,
                    (lambda *args: None) if fn == "verify_signature" else self._fake_sign_artifact,
                )
                patcher.start()
                self.addCleanup(patcher.stop)

        self.stage = self.root / "target/publish"
        self.version_dir = self.stage / "1.2.3"
        write(self.root / "LICENSE", "MIT License")
        write(self.root / "THIRD-PARTY-LICENSES.md", "MIT License")
        write(self.root / "apps/desktop/icons/icon.icns", "icns")
        self.manifest = write(
            self.root / "apps/desktop/Cargo.toml",
            desktop_toml([f"{BASE_URL}/latest.json"], self.public_key),
        )
        write(self.root / "notes/1.2.3.md", "# Cursor BYOK v1.2.3\n")
        self.key = write(self.root / "sign/updater-private.key", secret_material)
        write(self.root / "sign/updater-private.key.pub", self.public_key)

        patchers = [
            mock.patch.object(release, name, replacement)
            for name, replacement in (
                ("DESKTOP", self.root / "apps/desktop"),
                ("DESKTOP_MANIFEST", self.manifest),
                ("RELEASE_NOTES", self.root / "notes"),
                ("ROOT", self.root),
                ("SIGNING_DIR", self.root / "signing"),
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

    def _fake_sign_artifact(self, artifact: Path, _key_path: Path, _version: str) -> Path:
        sig = artifact.with_name(artifact.name + ".sig")
        write(sig, "fake-sig")
        return sig

    def sign(self, data: bytes, comment: str = "timestamp:0\tfile:x") -> str:
        if self.signing_key is None:
            return "fake-sig"
        return signature_b64(self.signing_key, data, self.key_id, comment)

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
        artifact = write(self.version_dir / name, name)
        write(self.version_dir / f"{name}.sig", self.sign(name.encode("utf-8")))
        return artifact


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
    """build-macos assembling a native GPUI .app bundle without @tauri-apps/cli."""

    def setUp(self):
        super().setUp()
        self.commands = []

        def fake_run(title, command, cwd=release.ROOT, env=None):
            self.commands.append((title, command, env))
            if command[:2] == ["cargo", "build"]:
                target = command[command.index("--target") + 1]
                write(self.root / "target" / target / "release/cursor-byok-desktop", "macho-binary")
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

    def test_builds_gpui_app_bundle_tarball_signature_and_dmg(self):
        release.build_macos(self.key, stage=self.stage)
        self.assertEqual(
            self.commands[0][1],
            [
                "cargo", "build", "--release", "--locked",
                "--package", "cursor-byok-desktop", "--target", "aarch64-apple-darwin",
            ],
        )
        self.assertEqual(
            sorted(path.name for path in self.version_dir.iterdir()),
            [MACOS_ARTIFACT, f"{MACOS_ARTIFACT}.sig", "cursor-byok-1.2.3-macos-arm64.dmg"],
        )
        # Inspect assembled .app bundle inside .app.tar.gz
        with tarfile.open(self.version_dir / MACOS_ARTIFACT, "r:gz") as tar:
            members = set(tar.getnames())
            self.assertIn("Cursor BYOK.app/Contents/Info.plist", members)
            self.assertIn("Cursor BYOK.app/Contents/MacOS/cursor-byok-desktop", members)
            self.assertIn("Cursor BYOK.app/Contents/Resources/icon.icns", members)
            self.assertIn("Cursor BYOK.app/Contents/Resources/licenses/LICENSE", members)
            plist = plistlib.loads(tar.extractfile("Cursor BYOK.app/Contents/Info.plist").read())
            self.assertEqual(plist["CFBundleShortVersionString"], "1.2.3")
            self.assertEqual(plist["CFBundleExecutable"], "cursor-byok-desktop")

        self.assertEqual(
            [path.name for path in release.write_manifests(self.stage, BASE_URL)], ["latest.json"]
        )
        self.verified.assert_called_once_with(
            self.version_dir / MACOS_ARTIFACT,
            self.version_dir / "cursor-byok-1.2.3-macos-arm64.dmg",
            False,
        )

    def test_signing_material_notarizes_app_and_dmg(self):
        self.stage_signing_material()
        with mock.patch.object(release, "security", side_effect=self.security):
            release.build_macos(self.key, stage=self.stage)
        self.assertEqual(self.notarized_paths, ["Cursor BYOK.app", "cursor-byok-1.2.3-macos-arm64.dmg"])
        self.verified.assert_called_once_with(
            self.version_dir / MACOS_ARTIFACT,
            self.version_dir / "cursor-byok-1.2.3-macos-arm64.dmg",
            True,
        )

    def test_installer_can_be_skipped(self):
        release.build_macos(self.key, installer=None, stage=self.stage)
        self.assertFalse((self.version_dir / "cursor-byok-1.2.3-macos-arm64.dmg").exists())

    def test_an_intel_target_gets_its_own_platform_and_installer_names(self):
        release.build_macos(self.key, target="x86_64-apple-darwin", stage=self.stage)
        self.assertEqual(
            sorted(path.name for path in self.version_dir.iterdir()),
            [
                "cursor-byok-1.2.3-macos-x64.dmg",
                "cursor-byok-1.2.3-macos-x86_64.app.tar.gz",
                "cursor-byok-1.2.3-macos-x86_64.app.tar.gz.sig",
            ],
        )


@unittest.skipUnless(Ed25519PrivateKey, "cryptography is not installed")
class BuildWindowsTests(ReleaseTestCase):
    """build-windows using pure-Python minisign signing."""

    def setUp(self):
        super().setUp()
        self.exe = write(self.root / "from-windows/cursor-byok-desktop.exe", "MZ fake executable")

    def test_packages_and_signs_windows_zip_in_pure_python(self):
        setup = write(self.root / "from-windows/Cursor BYOK_1.2.3_x64-setup.exe", "setup")
        release.build_windows(self.exe, setup, self.key, self.stage)
        with zipfile.ZipFile(self.version_dir / WINDOWS_ARTIFACT) as archive:
            self.assertEqual(sorted(archive.namelist()), sorted(release.WINDOWS_PAYLOAD))
            self.assertEqual(archive.read("cursor-byok-desktop.exe"), b"MZ fake executable")
        self.assertTrue((self.version_dir / f"{WINDOWS_ARTIFACT}.sig").is_file())
        self.assertEqual((self.version_dir / "cursor-byok-1.2.3-windows-x64-setup.exe").read_text(), "setup")

        written = release.write_manifests(self.stage, BASE_URL)
        self.assertEqual([path.name for path in written], ["portable-latest.json"])

    def test_a_missing_executable_is_reported_before_anything_is_built(self):
        with self.assertRaisesRegex(release.ReleaseError, "--exe: no such file"):
            release.build_windows(self.root / "nowhere.exe", key=self.key, stage=self.stage)


@unittest.skipUnless(Ed25519PrivateKey, "cryptography is not installed")
class SignatureTests(ReleaseTestCase):
    def setUp(self):
        super().setUp()
        self.artifact = write(self.root / "artifact.app.tar.gz", "the update bundle")
        self.signature = self.root / "artifact.app.tar.gz.sig"

    def verify(self, signature_text: str, public_key: str = None):
        write(self.signature, signature_text)
        release.verify_signature(self.artifact, self.signature, public_key or self.public_key)

    def test_sign_artifact_roundtrips_with_verify_signature_and_keygen(self):
        gen_key = self.root / "generated/test.key"
        _, pub_b64 = release.generate_keypair(gen_key)
        sig_path = release.sign_artifact(self.artifact, gen_key, "1.2.3")
        release.verify_signature(self.artifact, sig_path, pub_b64)

    def test_signature_by_another_key_is_rejected_before_hashing(self):
        other = Ed25519PrivateKey.generate()
        with self.assertRaisesRegex(release.ReleaseError, "different key"):
            self.verify(signature_b64(other, b"the update bundle", os.urandom(8)))

    def test_signature_of_a_modified_artifact_is_rejected(self):
        self.artifact.write_text("the update bundle, altered")
        with self.assertRaisesRegex(release.ReleaseError, "does not match"):
            self.verify(self.sign(b"the update bundle"))


class ChannelTests(ReleaseTestCase):
    def test_channel_is_derived_from_the_updater_endpoint(self):
        self.assertEqual(
            release.load_channel(self.manifest),
            release.Channel(
                bucket="cursor-byok", endpoint="https://oss-cn-guangzhou.aliyuncs.com", base_url=BASE_URL
            ),
        )

    def test_channel_rejects_plain_http_and_non_oss_hosts(self):
        for endpoint in (
            "http://cursor-byok.oss-cn-guangzhou.aliyuncs.com/latest.json",
            "https://download.example.com/latest.json",
            f"{BASE_URL}/releases/latest.json",
            f"{BASE_URL}/latest.json?token=1",
        ):
            with self.subTest(endpoint=endpoint):
                cfg = write(self.root / "other.toml", desktop_toml([endpoint]))
                with self.assertRaises(release.ReleaseError):
                    release.load_channel(cfg)

    def test_channel_rejects_more_than_one_endpoint(self):
        cfg = write(self.root / "two.toml", desktop_toml(["a", "b"]))
        with self.assertRaisesRegex(release.ReleaseError, "exactly one"):
            release.load_channel(cfg)


class KeycheckTests(ReleaseTestCase):
    def test_keycheck_passes_when_the_shipped_key_is_the_local_one(self):
        release.keycheck(self.key, self.manifest)
        self.assertIn("matches the updater public key", self.stdout.getvalue())

    def test_keycheck_names_the_public_key_to_paste_when_they_differ(self):
        write(self.root / "sign/updater-private.key.pub", "the-real-public-key")
        with self.assertRaisesRegex(release.ReleaseError, "set updater_pubkey to:\nthe-real-public-key"):
            release.keycheck(self.key, self.manifest)

    def test_keycheck_explains_how_to_create_a_missing_key(self):
        with self.assertRaisesRegex(release.ReleaseError, "keygen"):
            release.keycheck(self.root / "sign/absent.key", self.manifest)


class PlanTests(ReleaseTestCase):
    def stage_everything(self) -> None:
        self.stage_macos()
        self.stage_windows()
        release.write_manifests(self.stage, BASE_URL)

    def test_manifests_are_revalidated_and_artifacts_cached_forever(self):
        self.stage_everything()
        uploads = release.plan_uploads(self.stage, "1.2.3", BASE_URL)
        self.assertEqual(
            [(upload.key, upload.cache_control) for upload in uploads],
            [
                ("latest.json", release.REVALIDATE),
                ("portable-latest.json", release.REVALIDATE),
                (f"1.2.3/{MACOS_ARTIFACT}", release.IMMUTABLE),
                (f"1.2.3/{MACOS_ARTIFACT}.sig", release.IMMUTABLE),
                ("1.2.3/cursor-byok-1.2.3-macos-arm64.dmg", release.IMMUTABLE),
                (f"1.2.3/{WINDOWS_ARTIFACT}", release.IMMUTABLE),
                (f"1.2.3/{WINDOWS_ARTIFACT}.sig", release.IMMUTABLE),
            ],
        )


@unittest.skipUnless(oss2, "oss2 is not installed")
class PublishTests(ReleaseTestCase):
    def setUp(self):
        super().setUp()
        self.oss = FakeOss()
        self.addCleanup(self.oss.close)

    def publish(self, **options):
        release.publish(self.stage, channel=self.oss.channel, bucket=self.oss.bucket(), **options)

    def test_publish_uploads_everything_with_cache_rules_then_verifies_public_reads(self):
        self.stage_macos()
        self.stage_windows()
        self.publish()
        self.assertIn(f"uploaded {self.oss.channel.base_url}/latest.json", self.stdout.getvalue())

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


if __name__ == "__main__":
    unittest.main()
