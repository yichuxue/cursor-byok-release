"""Tests for support/release/release.py. They never contact Aliyun: uploads go to a
fake OSS server on localhost, build commands are replaced by recorders, and the
tests that need a missing package are skipped."""
import base64
import contextlib
import hashlib
import io
import json
import os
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
        warnings.simplefilter("ignore")  # this machine's Python links LibreSSL; urllib3 warns on import
        import oss2
except ImportError:  # the manifest and key tests still run without the SDK
    oss2 = None

try:
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
except ImportError:  # without it the signature check is replaced, and its tests skipped
    serialization = None
    Ed25519PrivateKey = None

BASE_URL = "https://cursor-byok.oss-cn-guangzhou.aliyuncs.com"
MACOS_ARTIFACT = "cursor-byok-1.2.3-macos-aarch64.app.tar.gz"
WINDOWS_ARTIFACT = "cursor-byok-1.2.3-windows-amd64.zip"


def public_key_b64(key, key_id: bytes) -> str:
    """A Tauri updater public key: base64 of the minisign public key text."""
    public = key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    )
    text = f"untrusted comment: minisign public key: {key_id.hex().upper()}\n"
    return base64.b64encode(text.encode() + base64.b64encode(b"Ed" + key_id + public) + b"\n").decode()


def signature_b64(key, data: bytes, key_id: bytes, comment: str = "timestamp:0\tfile:x") -> str:
    """A Tauri updater signature as `tauri signer sign` writes it (pre-hashed minisign)."""
    signature = key.sign(hashlib.blake2b(data, digest_size=64).digest())
    trusted = key.sign(signature + comment.encode())
    text = (
        "untrusted comment: signature from tauri secret key\n"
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


def tauri_config(endpoint: str, public_key: str = "configured-key") -> dict:
    return {
        "version": "1.2.3",
        "plugins": {"updater": {"pubkey": public_key, "endpoints": [endpoint]}},
    }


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
                    # Like OSS, a plain upload is identified by the MD5 of its content,
                    # and OSS spells that ETag in upper case.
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
        """Pretend an object was already published, as an earlier part would leave it."""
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
        # The tool reports progress on stdout; keep it out of the test log.
        self.stdout = io.StringIO()
        redirect = contextlib.redirect_stdout(self.stdout)
        redirect.__enter__()
        self.addCleanup(redirect.__exit__, None, None, None)
        # Artifacts are signed with a throwaway key whose public half is the configured one.
        self.key_id = os.urandom(8)
        if Ed25519PrivateKey:
            self.signing_key = Ed25519PrivateKey.generate()
            self.public_key = public_key_b64(self.signing_key, self.key_id)
        else:
            self.signing_key = None
            self.public_key = "configured-key"
            patcher = mock.patch.object(release, "verify_signature", lambda *args: None)
            patcher.start()
            self.addCleanup(patcher.stop)
        self.stage = self.root / "target/publish"
        self.version_dir = self.stage / "1.2.3"
        # A stand-in repository: its version, release notes and signing key are the test's own.
        self.package = write(self.root / "apps/desktop/package.json", json.dumps({"version": "1.2.3"}))
        write(self.root / "notes/1.2.3.md", "# Cursor BYOK v1.2.3\n")
        self.key = write(self.root / "sign/updater-private.key", "secret")
        write(self.root / "sign/updater-private.key.pub", self.public_key)
        self.config = write(
            self.root / "tauri.conf.json", json.dumps(tauri_config(f"{BASE_URL}/latest.json", self.public_key))
        )
        patchers = [
            mock.patch.object(release, name, replacement)
            for name, replacement in (
                ("DESKTOP_PACKAGE", self.package),
                ("RELEASE_NOTES", self.root / "notes"),
                ("TAURI_CONFIG", self.config),
                ("ROOT", self.root),
                ("SIGNING_DIR", self.root / "signing"),
            )
        ]
        for patcher in patchers:
            patcher.start()
            self.addCleanup(patcher.stop)
        # A developer's shell may carry Apple signing variables; no test may see them,
        # and a failing assertion must never print one of their values.
        apple = {name: "" for name in os.environ if name.startswith("APPLE_")}
        if apple:
            environment = mock.patch.dict("os.environ", apple)
            environment.start()
            self.addCleanup(environment.stop)

    def sign(self, data: bytes, comment: str = "timestamp:0\tfile:x") -> str:
        return signature_b64(self.signing_key, data, self.key_id, comment)

    def stage_signing_material(self) -> Path:
        """A stand-in for signing/: a keychain with its password and notarization settings."""
        directory = self.root / "signing"
        write(directory / "build.keychain-db", "not a real keychain")
        write(directory / "keychain.password", "keychain secret\n")
        write(
            directory / "notary.env",
            'APPLE_ID="developer@example.com"\nAPPLE_APP_SPECIFIC_PASSWORD=app-specific\nAPPLE_TEAM_ID=TEAM123\n',
        )
        return directory

    def security(self, *arguments: str) -> str:
        """Answers like the macOS `security` tool for a keychain holding one identity."""
        if arguments[0] == "list-keychains" and "-s" not in arguments:
            return '    "/Users/example/Library/Keychains/login.keychain-db"\n'
        if arguments[0] == "find-identity":
            return (
                '  1) 0123456789ABCDEF0123456789ABCDEF01234567 '
                '"Developer ID Application: Example (TEAM123)"\n     1 valid identities found\n'
            )
        return ""

    def stage_macos(self) -> None:
        """Signed macOS artifacts as build-macos leaves them."""
        self.stage_artifact(MACOS_ARTIFACT)
        write(self.version_dir / "cursor-byok-1.2.3-macos-arm64.dmg", "dmg")

    def stage_windows(self) -> None:
        """Signed Windows artifacts as build-windows leaves them."""
        self.stage_artifact(WINDOWS_ARTIFACT)

    def stage_artifact(self, name: str) -> Path:
        artifact = write(self.version_dir / name, name)
        write(self.version_dir / f"{name}.sig", self.sign(name.encode("utf-8")))
        return artifact


class AppleSigningTests(ReleaseTestCase):
    LOGIN = "/Users/example/Library/Keychains/login.keychain-db"

    def calls(self) -> list[tuple[str, ...]]:
        with mock.patch.object(release, "security", side_effect=self.security) as security:
            yield security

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

    def test_without_notary_env_the_identity_is_used_but_nothing_is_notarized(self):
        self.stage_signing_material()
        (self.root / "signing/notary.env").unlink()
        with mock.patch.object(release, "security", side_effect=self.security):
            with release.apple_signing() as env:
                self.assertEqual(env, {"APPLE_SIGNING_IDENTITY": "Developer ID Application: Example (TEAM123)"})

    def test_the_search_list_is_restored_even_when_the_build_fails(self):
        self.stage_signing_material()
        keychain = str(self.root / "signing/build.keychain-db")
        with mock.patch.object(release, "security", side_effect=self.security) as security:
            with self.assertRaises(RuntimeError), release.apple_signing():
                raise RuntimeError("the build failed")
        self.assertEqual(
            [call.args for call in security.call_args_list][-2:],
            [("list-keychains", "-d", "user", "-s", self.LOGIN), ("lock-keychain", keychain)],
        )

    def test_a_wrong_keychain_password_is_reported_without_echoing_the_password(self):
        self.stage_signing_material()
        keychain = str(self.root / "signing/build.keychain-db")

        def refusing(*arguments: str) -> str:
            if arguments[0] == "unlock-keychain":
                raise release.ReleaseError("security unlock-keychain failed: password is not correct")
            return self.security(*arguments)

        with mock.patch.object(release, "security", side_effect=refusing) as security:
            with self.assertRaises(release.ReleaseError) as stopped:
                with release.apple_signing():
                    self.fail("the keychain must not be usable with a wrong password")
        self.assertRegex(
            str(stopped.exception),
            r"cannot unlock .*build\.keychain-db with the password in .*keychain\.password",
        )
        self.assertNotIn("keychain secret", str(stopped.exception))
        # The search list was never changed, so there is nothing to restore.
        self.assertEqual([call.args[0] for call in security.call_args_list], ["list-keychains", "unlock-keychain"])

    def test_a_keychain_without_a_developer_id_is_an_error(self):
        self.stage_signing_material()
        reply = mock.Mock(return_value='    1) ABC "Apple Development: Example (TEAM123)"\n')
        with mock.patch.object(release, "security", reply):
            with self.assertRaisesRegex(release.ReleaseError, "no valid Developer ID Application identity"):
                with release.apple_signing():
                    pass

    def test_notarization_settings_must_be_complete(self):
        path = write(self.root / "notary.env", "APPLE_ID=developer@example.com\nAPPLE_TEAM_ID=TEAM123\n")
        with self.assertRaisesRegex(release.ReleaseError, "must define APPLE_APP_SPECIFIC_PASSWORD"):
            release.notarization_env(path)
        path = write(self.root / "notary.env", "# comment\n\nAPPLE_ID = 'developer@example.com' \nAPPLE_PASSWORD=pw\nAPPLE_TEAM_ID=TEAM123\n")
        self.assertEqual(
            release.notarization_env(path),
            {"APPLE_ID": "developer@example.com", "APPLE_PASSWORD": "pw", "APPLE_TEAM_ID": "TEAM123"},
        )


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
        self.assertIn("Notarizing installer.dmg with Apple", self.stdout.getvalue())
        self.assertNotIn("app-specific", self.stdout.getvalue())

    def test_a_rejected_submission_stops_the_release_with_apple_s_reason(self):
        dmg = write(self.root / "installer.dmg", "dmg")
        replies = [
            (1, "does not have a ticket stapled to it"),
            (0, '{"status": "Invalid", "message": "The binary is not signed with a valid Developer ID certificate."}'),
        ]
        with mock.patch.object(release, "checked", side_effect=replies):
            with self.assertRaisesRegex(release.ReleaseError, r"status: Invalid.*valid Developer ID certificate"):
                release.notarize(dmg, self.CREDENTIALS)

    def test_a_stapling_failure_is_reported(self):
        dmg = write(self.root / "installer.dmg", "dmg")
        replies = [(1, "no ticket"), (0, '{"status": "Accepted", "message": "Processing complete"}'), (1, "stapler failed")]
        with mock.patch.object(release, "checked", side_effect=replies):
            with self.assertRaisesRegex(release.ReleaseError, "could not staple"):
                release.notarize(dmg, self.CREDENTIALS)


class VerifyMacosSignatureTests(ReleaseTestCase):
    def archive(self, names: list[str]) -> Path:
        import tarfile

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
        self.assertIn("signature verified (ad hoc, not notarized)", self.stdout.getvalue())

    def test_a_developer_id_bundle_must_be_notarized_and_stapled(self):
        archive = self.archive(["Cursor BYOK.app/Contents/Info.plist"])
        with mock.patch.object(release, "checked", return_value=(0, "")) as checked:
            release.verify_macos_signature(archive, self.root / "installer.dmg", True)
        self.assertEqual(
            [" ".join(call.args[0][:2]) for call in checked.call_args_list],
            ["codesign --verify", "spctl --assess", "xcrun stapler", "xcrun stapler"],
        )
        self.assertEqual(checked.call_args_list[-1].args[0][-1], str(self.root / "installer.dmg"))
        self.assertIn("notarized by Apple with the ticket stapled", self.stdout.getvalue())

    def test_an_unsigned_or_unnotarized_bundle_stops_the_release(self):
        archive = self.archive(["Cursor BYOK.app/Contents/Info.plist"])
        with mock.patch.object(release, "checked", return_value=(0, "")):
            release.verify_macos_signature(archive, None, True)
        with mock.patch.object(release, "checked", side_effect=[(1, "code has no resources"), (0, "")]):
            with self.assertRaisesRegex(release.ReleaseError, "not correctly signed: code has no resources"):
                release.verify_macos_signature(archive, None, False)
        with mock.patch.object(release, "checked", side_effect=[(0, ""), (0, ""), (1, "The binary is not stapled")]):
            with self.assertRaisesRegex(release.ReleaseError, r"xcrun stapler validate rejected Cursor BYOK\.app: .*not stapled"):
                release.verify_macos_signature(archive, None, True)


class BuildMacosTests(ReleaseTestCase):
    """build-macos with the Tauri build replaced by a recorder that drops fake bundles."""

    def setUp(self):
        super().setUp()
        self.commands = []

        def build(title, command, cwd=release.ROOT, env=None):
            self.commands.append((title, command, env))
            bundle = self.root / "target" / command[command.index("--target") + 1] / "release/bundle"
            if command[-1] == "app":
                write(bundle / "macos/Cursor BYOK.app.tar.gz", "tarball app")
                write(bundle / "macos/Cursor BYOK.app.tar.gz.sig", self.sign(b"tarball app"))
            else:
                write(bundle / "dmg/Cursor BYOK_1.2.3_aarch64.dmg", "dmg")

        patcher = mock.patch.object(release, "run", build)
        patcher.start()
        self.addCleanup(patcher.stop)
        # The staged bundle is a fake text file; record the signature check instead of running it.
        self.verified = mock.Mock()
        patcher = mock.patch.object(release, "verify_macos_signature", self.verified)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_builds_the_updater_bundle_then_the_dmg_and_stages_versioned_names(self):
        release.build_macos(self.key, stage=self.stage)
        self.assertEqual(
            [command for _, command, _ in self.commands],
            [
                ["npm", "run", "tauri:build", "--", "--target", "aarch64-apple-darwin", "--bundles", "app"],
                ["npm", "run", "tauri:build", "--", "--target", "aarch64-apple-darwin", "--bundles", "dmg"],
            ],
        )
        key_path = str(self.key.resolve())
        # Without an identity Tauri leaves the bundle unsigned; "-" seals it ad hoc.
        self.assertTrue(
            all(
                env == {"TAURI_SIGNING_PRIVATE_KEY": key_path, "APPLE_SIGNING_IDENTITY": "-"}
                for _, _, env in self.commands
            )
        )
        self.assertEqual(
            sorted(path.name for path in self.version_dir.iterdir()),
            [MACOS_ARTIFACT, f"{MACOS_ARTIFACT}.sig", "cursor-byok-1.2.3-macos-arm64.dmg"],
        )
        self.assertEqual((self.version_dir / MACOS_ARTIFACT).read_text(), "tarball app")
        self.assertEqual(
            [path.name for path in release.write_manifests(self.stage, BASE_URL)], ["latest.json"]
        )
        self.verified.assert_called_once_with(
            self.version_dir / MACOS_ARTIFACT,
            self.version_dir / "cursor-byok-1.2.3-macos-arm64.dmg",
            False,
        )

    def test_signing_material_switches_the_build_to_the_developer_id_and_notarization(self):
        self.stage_signing_material()
        with mock.patch.object(release, "security", side_effect=self.security):
            release.build_macos(self.key, installer=None, stage=self.stage)
        self.assertEqual(
            [env["APPLE_SIGNING_IDENTITY"] for _, _, env in self.commands],
            ["Developer ID Application: Example (TEAM123)"],
        )
        self.assertEqual(self.commands[0][2]["APPLE_PASSWORD"], "app-specific")
        self.verified.assert_called_once_with(self.version_dir / MACOS_ARTIFACT, None, True)

    def test_installer_can_be_skipped_for_a_machine_without_a_desktop_session(self):
        release.build_macos(self.key, installer=None, stage=self.stage)
        self.assertEqual([command[-1] for _, command, _ in self.commands], ["app"])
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
        written = release.write_manifests(self.stage, BASE_URL)
        self.assertEqual(list(json.loads(written[0].read_text())["platforms"]), ["darwin-x86_64"])

    def test_a_developer_identity_from_the_environment_is_kept(self):
        with mock.patch.dict("os.environ", {"APPLE_SIGNING_IDENTITY": "Developer ID Application: Example"}):
            release.build_macos(self.key, installer=None, stage=self.stage)
        self.assertIn(
            {"TAURI_SIGNING_PRIVATE_KEY": str(self.key.resolve()), "APPLE_SIGNING_IDENTITY": "Developer ID Application: Example"},
            [env for _, _, env in self.commands],
        )

    def test_a_build_that_produced_no_bundle_is_an_error(self):
        with mock.patch.object(release, "run", lambda *args, **options: None):
            with self.assertRaisesRegex(release.ReleaseError, "expected exactly one file matching"):
                release.build_macos(self.key, installer=None, stage=self.stage)

    def test_a_key_that_is_not_the_shipped_one_stops_the_build_before_it_starts(self):
        write(self.root / "sign/updater-private.key.pub", "some-other-key")
        with self.assertRaisesRegex(release.ReleaseError, "does not belong to"):
            release.build_macos(self.key, stage=self.stage)
        self.assertEqual(self.commands, [])

    def test_a_failing_build_command_is_reported_as_a_release_error(self):
        failing = mock.Mock(side_effect=release.ReleaseError("building the bundle failed with exit status 101"))
        with mock.patch.object(release, "run", failing):
            with self.assertRaisesRegex(release.ReleaseError, "exit status 101"):
                release.build_macos(self.key, stage=self.stage)


@unittest.skipUnless(Ed25519PrivateKey, "cryptography is not installed")
class BuildWindowsTests(ReleaseTestCase):
    """build-windows with the Tauri signer replaced by one that signs for real."""

    def setUp(self):
        super().setUp()
        self.commands = []
        self.exe = write(self.root / "from-windows/cursor-byok-desktop.exe", "MZ fake executable")
        write(self.root / "LICENSE", "MIT License")
        write(self.root / "THIRD-PARTY-LICENSES.md", "notices")
        patcher = mock.patch.object(release, "run", self.sign_like_tauri)
        patcher.start()
        self.addCleanup(patcher.stop)

    def sign_like_tauri(self, title, command, cwd=release.ROOT, env=None):
        self.commands.append(command)
        artifact = Path(command[-1])
        write(artifact.with_name(artifact.name + ".sig"), self.sign(artifact.read_bytes(), "timestamp:0\tfile:x\tversion:1.2.3"))

    def test_packages_exactly_what_the_app_extracts_and_signs_it_with_the_key(self):
        setup = write(self.root / "from-windows/Cursor BYOK_1.2.3_x64-setup.exe", "setup")
        release.build_windows(self.exe, setup, self.key, self.stage)
        with zipfile.ZipFile(self.version_dir / WINDOWS_ARTIFACT) as archive:
            self.assertEqual(sorted(archive.namelist()), sorted(release.WINDOWS_PAYLOAD))
            self.assertEqual(archive.read("cursor-byok-desktop.exe"), b"MZ fake executable")
            self.assertEqual(archive.read("THIRD-PARTY-LICENSES.md"), b"notices")
        self.assertEqual(self.commands[0][:8], ["npm", "run", "tauri", "--", "signer", "sign", "--app-version", "1.2.3"])
        self.assertIn(str(self.key.resolve()), self.commands[0])
        self.assertTrue((self.version_dir / f"{WINDOWS_ARTIFACT}.sig").is_file())
        self.assertEqual((self.version_dir / "cursor-byok-1.2.3-windows-x64-setup.exe").read_text(), "setup")

    def test_the_staged_archive_passes_the_manifest_signature_check(self):
        release.build_windows(self.exe, key=self.key, stage=self.stage)
        written = release.write_manifests(self.stage, BASE_URL)
        self.assertEqual([path.name for path in written], ["portable-latest.json"])
        self.assertIn("signatures verified", self.stdout.getvalue())

    def test_a_missing_executable_is_reported_before_anything_is_built(self):
        with self.assertRaisesRegex(release.ReleaseError, "--exe: no such file"):
            release.build_windows(self.root / "nowhere.exe", key=self.key, stage=self.stage)
        self.assertEqual(self.commands, [])

    def test_a_signer_that_writes_no_signature_is_an_error(self):
        with mock.patch.object(release, "run", lambda *args, **options: None):
            with self.assertRaisesRegex(release.ReleaseError, "signing did not produce"):
                release.build_windows(self.exe, key=self.key, stage=self.stage)


class RunTests(ReleaseTestCase):
    def test_a_missing_build_tool_is_explained(self):
        with mock.patch.object(release.subprocess, "run", side_effect=FileNotFoundError("npm")):
            with self.assertRaisesRegex(release.ReleaseError, "npm is not installed"):
                release.run("Building", ["npm", "run", "build"])

    def test_a_failing_command_is_explained_with_its_exit_status(self):
        failure = release.subprocess.CalledProcessError(2, ["npm"])
        with mock.patch.object(release.subprocess, "run", side_effect=failure):
            with self.assertRaisesRegex(release.ReleaseError, "building failed with exit status 2"):
                release.run("Building", ["npm", "run", "build"])


class ManifestTests(ReleaseTestCase):
    def test_manifest_embeds_the_signature_and_a_versioned_url(self):
        self.stage_macos()
        self.stage_windows()
        with mock.patch.object(release, "TAURI_CONFIG", self.config):
            manifest = release.build_manifest(
                "1.2.3",
                self.version_dir,
                ["darwin-aarch64", "windows-x86_64"],
                BASE_URL,
                self.root / "notes/1.2.3.md",
                self.public_key,
            )
        self.assertEqual(manifest["version"], "1.2.3")
        self.assertEqual(manifest["notes"], "# Cursor BYOK v1.2.3\n")
        self.assertRegex(manifest["pub_date"], r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$")
        self.assertEqual(
            manifest["platforms"]["darwin-aarch64"],
            {"signature": self.sign(MACOS_ARTIFACT.encode()), "url": f"{BASE_URL}/1.2.3/{MACOS_ARTIFACT}"},
        )
        self.assertEqual(
            manifest["platforms"]["windows-x86_64"]["url"], f"{BASE_URL}/1.2.3/{WINDOWS_ARTIFACT}"
        )

    def test_manifest_refuses_an_artifact_without_a_signature(self):
        self.stage_macos()
        (self.version_dir / f"{MACOS_ARTIFACT}.sig").unlink()
        with self.assertRaisesRegex(release.ReleaseError, "not signed"):
            release.build_manifest(
                "1.2.3", self.version_dir, ["darwin-aarch64"], BASE_URL, self.root / "notes/1.2.3.md", self.public_key
            )

    def test_manifest_refuses_a_version_that_is_not_the_desktop_version(self):
        self.stage_macos()
        with self.assertRaisesRegex(release.ReleaseError, "does not match"):
            release.build_manifest(
                "1.2.4", self.version_dir, ["darwin-aarch64"], BASE_URL, self.root / "notes/1.2.3.md", self.public_key
            )


class WriteManifestsTests(ReleaseTestCase):
    def test_each_manifest_is_written_once_its_platform_is_staged(self):
        with self.assertRaisesRegex(release.ReleaseError, "no signed artifacts"):
            release.write_manifests(self.stage, BASE_URL)
        self.stage_macos()
        self.assertEqual([path.name for path in release.write_manifests(self.stage, BASE_URL)], ["latest.json"])
        self.stage_windows()
        self.assertEqual(
            [path.name for path in release.write_manifests(self.stage, BASE_URL)],
            ["latest.json", "portable-latest.json"],
        )
        portable = json.loads((self.stage / "portable-latest.json").read_text())
        self.assertEqual(list(portable["platforms"]), ["windows-x86_64"])

    def test_a_staged_release_without_artifacts_is_an_error(self):
        write(self.version_dir / "cursor-byok-1.2.3-macos-arm64.dmg", "dmg")
        with self.assertRaisesRegex(release.ReleaseError, "no signed artifacts"):
            release.write_manifests(self.stage, BASE_URL)

    @unittest.skipUnless(Ed25519PrivateKey, "cryptography is not installed")
    def test_an_artifact_replaced_after_signing_is_rejected_and_no_manifest_is_written(self):
        self.stage_macos()
        (self.version_dir / MACOS_ARTIFACT).write_text("replaced after signing")
        with self.assertRaisesRegex(release.ReleaseError, "does not match"):
            release.write_manifests(self.stage, BASE_URL)
        self.assertFalse((self.stage / "latest.json").exists())


@unittest.skipUnless(Ed25519PrivateKey, "cryptography is not installed")
class SignatureTests(ReleaseTestCase):
    def setUp(self):
        super().setUp()
        self.artifact = write(self.root / "artifact.app.tar.gz", "the update bundle")
        self.signature = self.root / "artifact.app.tar.gz.sig"

    def verify(self, signature_text: str, public_key: str = None):
        write(self.signature, signature_text)
        release.verify_signature(self.artifact, self.signature, public_key or self.public_key)

    def test_signature_by_the_configured_key_is_accepted(self):
        self.verify(self.sign(b"the update bundle", "timestamp:1\tfile:a\tversion:1.2.3"))

    def test_signature_by_another_key_is_rejected_before_hashing(self):
        other = Ed25519PrivateKey.generate()
        with self.assertRaisesRegex(release.ReleaseError, "different key"):
            self.verify(signature_b64(other, b"the update bundle", os.urandom(8)))

    def test_another_key_claiming_the_configured_key_id_is_still_rejected(self):
        other = Ed25519PrivateKey.generate()
        with self.assertRaisesRegex(release.ReleaseError, "does not match"):
            self.verify(signature_b64(other, b"the update bundle", self.key_id))

    def test_signature_of_a_modified_artifact_is_rejected(self):
        self.artifact.write_text("the update bundle, altered")
        with self.assertRaisesRegex(release.ReleaseError, "does not match"):
            self.verify(self.sign(b"the update bundle"))

    def test_signature_without_its_trusted_comment_signature_is_rejected(self):
        key, key_id = self.signing_key, self.key_id
        signature = key.sign(hashlib.blake2b(b"the update bundle", digest_size=64).digest())
        forged = (
            "untrusted comment: signature from tauri secret key\n"
            + base64.b64encode(b"ED" + key_id + signature).decode()
            + "\ntrusted comment: timestamp:0\tfile:x\n"
            + base64.b64encode(b"\0" * 64).decode()
            + "\n"
        )
        with self.assertRaisesRegex(release.ReleaseError, "does not match"):
            self.verify(base64.b64encode(forged.encode()).decode())

    def test_text_that_is_not_a_signature_is_rejected(self):
        for text in ("not base64 at all", base64.b64encode(b"untrusted comment: x\nQQ==\n").decode()):
            with self.subTest(text=text), self.assertRaisesRegex(release.ReleaseError, "not a Tauri updater signature"):
                self.verify(text)


class ChannelTests(ReleaseTestCase):
    def test_channel_is_derived_from_the_updater_endpoint(self):
        self.assertEqual(
            release.load_channel(self.config),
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
                config = write(self.root / "other.conf.json", json.dumps(tauri_config(endpoint)))
                with self.assertRaises(release.ReleaseError):
                    release.load_channel(config)

    def test_channel_rejects_more_than_one_endpoint(self):
        config = self.root / "tauri.conf.json"
        config.write_text(json.dumps({"plugins": {"updater": {"endpoints": ["a", "b"]}}}))
        with self.assertRaisesRegex(release.ReleaseError, "exactly one"):
            release.load_channel(config)


class KeycheckTests(ReleaseTestCase):
    def test_keycheck_passes_when_the_shipped_key_is_the_local_one(self):
        release.keycheck(self.key, self.config)
        self.assertIn("matches the updater public key", self.stdout.getvalue())

    def test_keycheck_names_the_public_key_to_paste_when_they_differ(self):
        write(self.root / "sign/updater-private.key.pub", "the-real-public-key")
        with self.assertRaisesRegex(release.ReleaseError, "set plugins.updater.pubkey to:\nthe-real-public-key"):
            release.keycheck(self.key, self.config)

    def test_keycheck_explains_how_to_create_a_missing_key(self):
        with self.assertRaisesRegex(release.ReleaseError, "signer generate"):
            release.keycheck(self.root / "sign/absent.key", self.config)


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

    def test_plan_refuses_a_manifest_pointing_at_an_artifact_that_is_not_staged(self):
        self.stage_everything()
        (self.version_dir / WINDOWS_ARTIFACT).unlink()
        with self.assertRaisesRegex(release.ReleaseError, "not staged"):
            release.plan_uploads(self.stage, "1.2.3", BASE_URL)

    def test_plan_refuses_a_manifest_for_another_version(self):
        self.stage_everything()
        path = self.stage / "latest.json"
        manifest = json.loads(path.read_text())
        manifest["version"] = "9.9.9"
        path.write_text(json.dumps(manifest))
        with self.assertRaisesRegex(release.ReleaseError, "describes version '9.9.9'"):
            release.plan_uploads(self.stage, "1.2.3", BASE_URL)

    def test_plan_leaves_the_manifest_of_a_platform_still_on_an_earlier_version_alone(self):
        # 1.2.3 ships macOS first. The staging directory still holds the Windows
        # manifest of 1.2.2, which is not part of this release.
        self.stage_macos()
        release.write_manifests(self.stage, BASE_URL)
        write(self.stage / "portable-latest.json", '{"version": "1.2.2", "platforms": {}}')
        uploads = release.plan_uploads(self.stage, "1.2.3", BASE_URL)
        self.assertEqual(
            [upload.key for upload in uploads],
            [
                "latest.json",
                f"1.2.3/{MACOS_ARTIFACT}",
                f"1.2.3/{MACOS_ARTIFACT}.sig",
                "1.2.3/cursor-byok-1.2.3-macos-arm64.dmg",
            ],
        )
        self.assertIn(
            "leaving portable-latest.json as it is, it describes version '1.2.2'",
            self.stdout.getvalue(),
        )

    def test_plan_requires_a_staged_release(self):
        with self.assertRaisesRegex(release.ReleaseError, "must hold a manifest"):
            release.plan_uploads(self.root / "empty", "1.2.3", BASE_URL)


@unittest.skipUnless(oss2, "oss2 is not installed")
class PublishTests(ReleaseTestCase):
    def setUp(self):
        super().setUp()
        self.oss = FakeOss()
        self.addCleanup(self.oss.close)

    def publish(self, **options):
        release.publish(self.stage, channel=self.oss.channel, bucket=self.oss.bucket(), **options)

    def staged(self):
        # The manifests must name the channel they are published to, as in a real release.
        self.stage_macos()
        self.stage_windows()

    def test_publish_uploads_everything_with_cache_rules_then_verifies_public_reads(self):
        self.staged()
        self.publish()
        prefix = self.oss.channel.base_url
        self.assertEqual(
            self.oss.requests,
            [
                ("HEAD", f"1.2.3/{MACOS_ARTIFACT}", None),
                ("HEAD", f"1.2.3/{MACOS_ARTIFACT}.sig", None),
                ("HEAD", "1.2.3/cursor-byok-1.2.3-macos-arm64.dmg", None),
                ("HEAD", f"1.2.3/{WINDOWS_ARTIFACT}", None),
                ("HEAD", f"1.2.3/{WINDOWS_ARTIFACT}.sig", None),
                ("PUT", "latest.json", release.REVALIDATE),
                ("PUT", "portable-latest.json", release.REVALIDATE),
                ("PUT", f"1.2.3/{MACOS_ARTIFACT}", release.IMMUTABLE),
                ("PUT", f"1.2.3/{MACOS_ARTIFACT}.sig", release.IMMUTABLE),
                ("PUT", "1.2.3/cursor-byok-1.2.3-macos-arm64.dmg", release.IMMUTABLE),
                ("PUT", f"1.2.3/{WINDOWS_ARTIFACT}", release.IMMUTABLE),
                ("PUT", f"1.2.3/{WINDOWS_ARTIFACT}.sig", release.IMMUTABLE),
                ("GET", "latest.json", None),
                ("GET", "portable-latest.json", None),
                ("HEAD", f"1.2.3/{MACOS_ARTIFACT}", None),
                ("HEAD", f"1.2.3/{MACOS_ARTIFACT}.sig", None),
                ("HEAD", "1.2.3/cursor-byok-1.2.3-macos-arm64.dmg", None),
                ("HEAD", f"1.2.3/{WINDOWS_ARTIFACT}", None),
                ("HEAD", f"1.2.3/{WINDOWS_ARTIFACT}.sig", None),
            ],
        )
        self.assertIn(f"uploaded {prefix}/latest.json", self.stdout.getvalue())

    def test_publish_rewrites_the_manifests_from_the_staged_artifacts(self):
        self.staged()
        release.write_manifests(self.stage, BASE_URL)
        self.assertIn(BASE_URL, (self.stage / "latest.json").read_text())
        self.publish()
        self.assertIn(self.oss.channel.base_url, (self.stage / "latest.json").read_text())

    def test_publish_skips_an_artifact_that_was_already_uploaded_unchanged(self):
        # macOS may be published first and Windows later; re-publishing must not
        # re-upload what is already there, byte for byte.
        self.staged()
        zip_key = f"1.2.3/{WINDOWS_ARTIFACT}"
        self.oss.store(zip_key, (self.version_dir / WINDOWS_ARTIFACT).read_bytes())
        self.publish()
        self.assertNotIn(("PUT", zip_key), self.oss.uploads())
        self.assertIn(("PUT", f"1.2.3/{MACOS_ARTIFACT}"), self.oss.uploads())
        self.assertIn(f"unchanged {self.oss.channel.base_url}/{zip_key}", self.stdout.getvalue())
        self.assertIn("verified 7 public objects", self.stdout.getvalue())

    def test_publish_in_parts_leaves_the_other_platforms_manifest_untouched(self):
        # The second part, staged on its own: only this platform's manifest is rewritten.
        self.stage_windows()
        earlier = b'{"version": "1.2.3", "platforms": {"darwin-aarch64": {}}}'
        self.oss.store("latest.json", earlier)
        self.publish()
        self.assertEqual(
            self.oss.uploads(),
            [("PUT", "portable-latest.json"), ("PUT", f"1.2.3/{WINDOWS_ARTIFACT}"), ("PUT", f"1.2.3/{WINDOWS_ARTIFACT}.sig")],
        )
        self.assertEqual(self.oss.objects["latest.json"]["md5"], hashlib.md5(earlier).hexdigest().upper())

    def test_publishing_a_later_version_in_parts_leaves_the_earlier_windows_manifest_on_oss(self):
        # 1.2.3 ships macOS first. The staging directory still holds the Windows
        # manifest of 1.2.2, and the copy on OSS must stay there for Windows users.
        self.stage_macos()
        write(self.stage / "portable-latest.json", '{"version": "1.2.2", "platforms": {}}')
        earlier = b'{"version": "1.2.2", "platforms": {"windows-x86_64": {}}}'
        self.oss.store("portable-latest.json", earlier)
        self.publish()
        self.assertEqual(
            self.oss.uploads(),
            [
                ("PUT", "latest.json"),
                ("PUT", f"1.2.3/{MACOS_ARTIFACT}"),
                ("PUT", f"1.2.3/{MACOS_ARTIFACT}.sig"),
                ("PUT", "1.2.3/cursor-byok-1.2.3-macos-arm64.dmg"),
            ],
        )
        self.assertEqual(
            self.oss.objects["portable-latest.json"]["md5"], hashlib.md5(earlier).hexdigest().upper()
        )

    def test_publish_never_replaces_a_published_artifact_that_differs(self):
        self.staged()
        self.oss.store(f"1.2.3/{WINDOWS_ARTIFACT}", b"an earlier, different build")
        with self.assertRaisesRegex(release.ReleaseError, "already holds a different 1.2.3/" + WINDOWS_ARTIFACT):
            self.publish()
        self.assertEqual(self.oss.uploads(), [])

    def test_publish_force_replaces_a_differing_artifact(self):
        self.staged()
        self.oss.store(f"1.2.3/{WINDOWS_ARTIFACT}", b"an earlier, different build")
        self.publish(force=True)
        self.assertEqual(len(self.oss.uploads()), 7)

    def test_an_oss_error_is_reported_without_a_traceback(self):
        self.staged()

        def denied(*args, **options):
            raise oss2.exceptions.AccessDenied(
                403,
                {},
                b"",
                {"Code": "AccessDenied", "Message": "no right", "RequestId": "r"},
            )

        bucket = mock.Mock()
        bucket.object_exists.side_effect = denied
        with self.assertRaisesRegex(release.ReleaseError, r"OSS rejected the request .*AccessDenied.*no right"):
            release.publish(self.stage, channel=self.oss.channel, bucket=bucket)

    def test_publish_fails_when_the_bucket_is_not_publicly_readable(self):
        self.staged()
        self.oss.status_for_get = 403
        with self.assertRaisesRegex(release.ReleaseError, r"HTTP 403\); check that the bucket is public-read"):
            self.publish()


class OpenBucketTests(ReleaseTestCase):
    def test_publish_refuses_to_run_without_credentials(self):
        channel = release.Channel("cursor-byok", "https://oss-cn-guangzhou.aliyuncs.com", BASE_URL)
        environment = {"OSS_ACCESS_KEY_ID": "id", "OSS_ACCESS_KEY_SECRET": "", "OSS_SESSION_TOKEN": ""}
        with mock.patch.dict("os.environ", environment, clear=True):
            with self.assertRaisesRegex(release.ReleaseError, "OSS_ACCESS_KEY_ID and OSS_ACCESS_KEY_SECRET"):
                release.open_bucket(channel)

    @unittest.skipUnless(oss2, "oss2 is not installed")
    def test_the_bucket_targets_the_channel_with_the_right_kind_of_credentials(self):
        channel = release.Channel("cursor-byok", "https://oss-cn-guangzhou.aliyuncs.com", BASE_URL)
        with mock.patch.dict("os.environ", {"OSS_ACCESS_KEY_ID": "id", "OSS_ACCESS_KEY_SECRET": "secret"}, clear=True):
            bucket = release.open_bucket(channel)
            self.assertIsInstance(bucket.auth, oss2.Auth)
        with mock.patch.dict(
            "os.environ",
            {"OSS_ACCESS_KEY_ID": "id", "OSS_ACCESS_KEY_SECRET": "secret", "OSS_SESSION_TOKEN": "token"},
            clear=True,
        ):
            self.assertIsInstance(release.open_bucket(channel).auth, oss2.StsAuth)
        self.assertEqual(bucket.bucket_name, "cursor-byok")
        self.assertEqual(bucket.endpoint, "https://oss-cn-guangzhou.aliyuncs.com")


class CommandLineTests(ReleaseTestCase):
    def test_keycheck_failure_is_reported_with_a_non_zero_exit_status(self):
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            status = release.main(["keycheck", "--key", str(self.root / "sign/absent.key")])
        self.assertEqual(status, 1)
        self.assertIn("error: missing", stderr.getvalue())
        self.assertIn("signer generate", stderr.getvalue())

    def test_plan_regenerates_the_manifests_then_lists_what_would_be_uploaded(self):
        self.stage_macos()
        write(self.stage / "latest.json", json.dumps({"version": "9.9.9", "platforms": {}}))
        self.assertEqual(release.main(["plan", "--dir", str(self.stage)]), 0)
        self.assertEqual(json.loads((self.stage / "latest.json").read_text())["version"], "1.2.3")
        self.assertNotIn("9.9.9", (self.stage / "latest.json").read_text())
        self.assertIn(f"{release.REVALIDATE:<42} latest.json", self.stdout.getvalue())
        self.assertIn(f"{release.IMMUTABLE:<42} 1.2.3/{MACOS_ARTIFACT}", self.stdout.getvalue())
        self.assertNotIn("portable-latest.json\n", "\n".join(line.split()[-1] for line in self.stdout.getvalue().splitlines() if "no-cache" in line or "immutable" in line) + "\n")

    def test_plan_fails_when_a_staged_artifact_no_longer_matches_its_signature(self):
        self.stage_macos()
        (self.version_dir / MACOS_ARTIFACT).write_text("replaced after signing")
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            status = release.main(["plan", "--dir", str(self.stage)])
        self.assertEqual(status, 1)
        self.assertIn("does not match", stderr.getvalue())

    def test_publish_without_credentials_uploads_nothing(self):
        self.stage_macos()
        stderr = io.StringIO()
        environment = {"OSS_ACCESS_KEY_ID": "", "OSS_ACCESS_KEY_SECRET": ""}
        with mock.patch.dict("os.environ", environment, clear=True), contextlib.redirect_stderr(stderr):
            status = release.main(["publish", "--dir", str(self.stage)])
        self.assertEqual(status, 1)
        self.assertIn("OSS_ACCESS_KEY_ID and OSS_ACCESS_KEY_SECRET", stderr.getvalue())

    def test_build_windows_requires_an_executable(self):
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr), self.assertRaises(SystemExit) as stopped:
            release.main(["build-windows", "--key", str(self.key)])
        self.assertEqual(stopped.exception.code, 2)
        self.assertIn("--exe", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
