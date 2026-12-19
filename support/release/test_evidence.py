import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock

import evidence
import inventory


COMMIT = "abcdef12" * 5
HOST = "aarch64-apple-darwin"
VERSION = "1.2.3"
PREFIX = f"cursor-byok-{VERSION}-"
LINUX_ARCHIVE = PREFIX + "linux-x86_64.tar.gz"


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.staged = self.root / "target/publish" / VERSION
        self.staged.mkdir(parents=True)
        self.status = ""
        self.commit = COMMIT
        for name in (
            "Cargo.toml", "Cargo.lock", "LICENSE", "THIRD-PARTY-LICENSES.md",
            f".github/release-notes/{VERSION}.md", "apps/desktop/ext/cursor-byok-native/Cargo.lock",
        ):
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f'# fixture {name}\n', encoding="utf-8")
        for package, rel_dir in inventory.WORKSPACE.items():
            manifest = self.root / rel_dir / "Cargo.toml"
            manifest.parent.mkdir(parents=True, exist_ok=True)
            manifest.write_text(f'[package]\nname = "{package}"\nversion = "0.1.0"\n', encoding="utf-8")
        nsh_manifest = self.root / "apps/desktop/nsh.json"
        nsh_manifest.parent.mkdir(parents=True, exist_ok=True)
        nsh_manifest.write_text(json.dumps({
            "name": "Cursor BYOK",
            "id": "dev.cursorbyok.desktop",
            "version": VERSION,
            "build": 1,
            "singleInstance": True,
            "dependencies": {"cursor-byok-native": {"path": "ext/cursor-byok-native"}},
        }) + "\n", encoding="utf-8")
        channel_manifest = self.root / "support/release/channel.json"
        channel_manifest.parent.mkdir(parents=True, exist_ok=True)
        channel_manifest.write_text(json.dumps({
            "updater_endpoints": ["https://cursor-byok.oss-cn-guangzhou.aliyuncs.com/latest.json"],
            "updater_pubkey": "configured-key",
            "bundle_resources": ["LICENSE", "THIRD-PARTY-LICENSES.md"],
        }) + "\n", encoding="utf-8")
        tools = mock.patch.object(evidence, "command", side_effect=self.tool_output)
        self.commands = tools.start()
        self.addCleanup(tools.stop)
        tree = mock.patch.object(inventory, "_tree", side_effect=self.cargo_tree)
        self.tree = tree.start()
        self.addCleanup(tree.stop)

    def tool_output(self, root, tool, argument, *options):
        self.assertEqual(self.root, root)
        return {
            ("rustc", "-vV"): f"rustc 1.99.0 (build)\r\nhost: {HOST}\r\nrelease: 1.99.0",
            ("cargo", "--version"): "cargo 1.99.0 (build)",
            ("git", "rev-parse"): self.commit,
            ("git", "status"): self.status,
        }[tool, argument]

    def cargo_tree(self, root, manifest, package, target):
        self.assertEqual(root / inventory.WORKSPACE[package] / "Cargo.toml", manifest)
        server_row = f"cursor-server v0.1.0 ({root / 'server'})\t\n"
        if package == "cursor-byok-native":
            return f"cursor-byok-native v0.1.0 ({manifest.parent})\t\n" + server_row + "other v1.2.3\tMIT OR Apache-2.0\n"
        return server_row + "other v1.2.3\tMIT OR Apache-2.0\n"

    def collect_staged(self, target=evidence.LINUX):
        return evidence.collect(self.root, "desktop", target, staged=True, commit=COMMIT)

    def test_workspace_is_reproducible_without_local_paths_or_staged_content(self):
        self.status = "?? /private/unknown\n M example.txt"
        (self.staged / "unexpected").write_bytes(b"not a release")
        for component in evidence.PACKAGES:
            report = evidence.collect(self.root, component)
            self.assertEqual(report["source"], {"commit": COMMIT, "dirty": True})
            self.assertEqual(report["mode"], "workspace")
            self.assertEqual(report["target"], HOST)
            self.assertEqual(report["toolchain"], {"host": HOST, "rustc": "1.99.0", "cargo": "1.99.0"})
            self.assertEqual(report["app_version"], VERSION)
            self.assertEqual(report["package_version"], "0.1.0")
            self.assertEqual(report["artifacts"], [])
            expected_missing = ["cursor-byok-native", "cursor-server"] if component == "desktop" else ["cursor-server"]
            self.assertEqual([item["name"] for item in report["missing_license"]], expected_missing)
            self.assertIsNone(report["missing_license"][0]["license"])
            lock = "apps/desktop/ext/cursor-byok-native/Cargo.lock" if component == "desktop" else "Cargo.lock"
            self.assertEqual(report["resolution"]["lock"], lock)
            inputs = {item["path"]: item for item in report["inputs"]}
            self.assertEqual([name for name in inputs if name.endswith("Cargo.lock")], [lock])
            self.assertEqual(inputs[lock]["sha256"], hashlib.sha256((self.root / lock).read_bytes()).hexdigest())
            self.assertTrue({
                "apps/desktop/nsh.json", "server/Cargo.toml", "support/release/channel.json",
                "LICENSE", "THIRD-PARTY-LICENSES.md", f".github/release-notes/{VERSION}.md",
            } <= inputs.keys())
            first = self.root / evidence.save(self.root, report)
            second = self.root / evidence.save(self.root, evidence.collect(self.root, component, HOST))
            self.assertNotEqual(first, second)
            self.assertEqual(first.parent, self.root / "target/evidence")
            self.assertEqual(list(first.iterdir()), [first / "evidence.json"])
            text = (first / "evidence.json").read_text(encoding="utf-8")
            self.assertEqual(json.loads(text), report)
            self.assertEqual(text, (second / "evidence.json").read_text(encoding="utf-8"))
            self.assertNotIn(str(self.root), text)
            self.assertNotIn("unknown", text)
            self.assertNotIn("unexpected", text)

    def test_staged_checksums_are_relative_and_detect_changed_content(self):
        archive = self.staged / LINUX_ARCHIVE
        payload = b"fixture\r\n" * 150000
        archive.write_bytes(payload)
        report = self.collect_staged()
        checksum = hashlib.sha256(payload).hexdigest()
        self.assertEqual(report["mode"], "staged")
        self.assertEqual(report["artifacts"], [{"path": LINUX_ARCHIVE, "bytes": len(payload), "sha256": checksum}])
        directory = self.root / evidence.save(self.root, report)
        self.assertEqual((directory / "SHA256SUMS").read_bytes(), f"{checksum}  {LINUX_ARCHIVE}\n".encode())
        self.assertEqual(list(self.staged.iterdir()), [archive])
        archive.write_bytes(b"changed")
        self.assertNotEqual(report["artifacts"], self.collect_staged()["artifacts"])

    def test_platform_file_sets_match_the_release_targets(self):
        for target, archive, installer in (
            (HOST, "macos-aarch64.app.tar.gz", "macos-arm64.dmg"),
            ("x86_64-apple-darwin", "macos-x86_64.app.tar.gz", "macos-x64.dmg"),
            (evidence.WINDOWS, "windows-amd64.zip", "windows-x64-setup.exe"),
        ):
            with self.subTest(target=target):
                root = self.root / target
                stage = root / "target/publish" / VERSION
                stage.mkdir(parents=True)
                (stage / (PREFIX + archive)).write_bytes(b"package")
                with self.assertRaises(ValueError):
                    evidence.staged_artifacts(root, VERSION, target)
                (stage / (PREFIX + archive + ".sig")).write_bytes(b"public signature")
                if target == evidence.WINDOWS:
                    self.assertEqual(len(evidence.staged_artifacts(root, VERSION, target)), 2)
                else:
                    with self.assertRaises(ValueError):
                        evidence.staged_artifacts(root, VERSION, target)
                (stage / (PREFIX + installer)).write_bytes(b"installer")
                files = evidence.staged_artifacts(root, VERSION, target)
                self.assertEqual([item["path"] for item in files], sorted(path.name for path in stage.iterdir()))
                (stage / LINUX_ARCHIVE).write_bytes(b"other platform")
                with self.assertRaises(ValueError):
                    evidence.staged_artifacts(root, VERSION, target)

    def test_invalid_staging_or_unexpected_commit_never_resolves_dependencies(self):
        for component, target, staged, commit in [
            ("server", HOST, True, COMMIT),
            ("desktop", "aarch64-unknown-linux-gnu", True, COMMIT), ("desktop", None, True, COMMIT),
            ("desktop", HOST, True, None), ("desktop", HOST, False, COMMIT),
            ("desktop", HOST, True, "b" * 40), ("desktop", HOST, True, COMMIT[:7]),
            ("gateway", HOST, False, None), ("unknown", HOST, False, None), ("desktop", "../target", False, None),
        ]:
            with self.assertRaises(ValueError):
                evidence.collect(self.root, component, target, staged=staged, commit=commit)
        self.status = "?? untracked"
        with self.assertRaisesRegex(ValueError, "clean checkout"):
            self.collect_staged()
        self.commit = "not a commit"
        with self.assertRaises(ValueError):
            evidence.collect(self.root, "server")
        self.tree.assert_not_called()

    def test_changed_checkout_or_server_package_version_stops_collection(self):
        def changed(*args):
            self.status = " M changed"
            return self.cargo_tree(*args)

        self.tree.side_effect = changed
        (self.staged / LINUX_ARCHIVE).write_bytes(b"fixture")
        with self.assertRaisesRegex(ValueError, "clean checkout"):
            self.collect_staged()
        self.status = ""
        self.tree.side_effect = lambda *args: self.cargo_tree(*args).replace("cursor-server v0.1.0", "cursor-server v2.3.4")
        with self.assertRaisesRegex(ValueError, "root"):
            self.collect_staged()

    def test_an_already_dirty_checkout_cannot_mix_a_changed_lock_with_the_old_inventory(self):
        self.status = " M Cargo.lock"

        def change_lock(*args):
            (self.root / "Cargo.lock").write_bytes(b"new lock")
            return self.cargo_tree(*args)

        self.tree.side_effect = change_lock
        with self.assertRaisesRegex(ValueError, "changed"):
            evidence.collect(self.root, "server")

    def test_staging_cannot_change_during_the_last_digest(self):
        archive = self.staged / (PREFIX + "windows-amd64.zip")
        archive.write_bytes(b"fixture")
        (self.staged / (archive.name + ".sig")).write_bytes(b"public signature")
        original = evidence.fingerprint

        def change_archive(*args, **kwargs):
            result = original(*args, **kwargs)
            if result["path"].endswith(".sig"):
                archive.write_bytes(b"updated package")
            return result

        with mock.patch.object(evidence, "fingerprint", side_effect=change_archive):
            with self.assertRaisesRegex(ValueError, "changed"):
                evidence.staged_artifacts(self.root, VERSION, evidence.WINDOWS)

    def test_unexpected_file_during_collection_invalidates_staging(self):
        (self.staged / LINUX_ARCHIVE).write_bytes(b"fixture")
        original = evidence.fingerprint

        def add_file(*args, **kwargs):
            result = original(*args, **kwargs)
            (self.staged / "late").write_bytes(b"unexpected")
            return result

        with mock.patch.object(evidence, "fingerprint", side_effect=add_file):
            with self.assertRaises(ValueError):
                evidence.staged_artifacts(self.root, VERSION, evidence.LINUX)

    def test_rejects_missing_empty_and_extra_files_before_reading_unexpected_content(self):
        with self.assertRaises(ValueError):
            evidence.staged_artifacts(self.root, VERSION, evidence.LINUX)
        archive = self.staged / LINUX_ARCHIVE
        archive.touch()
        with self.assertRaises(ValueError):
            evidence.staged_artifacts(self.root, VERSION, evidence.LINUX)
        archive.write_bytes(b"package")
        (self.staged / "other").mkdir()
        with mock.patch.object(evidence, "fingerprint") as digest:
            with self.assertRaises(ValueError):
                evidence.staged_artifacts(self.root, VERSION, evidence.LINUX)
            digest.assert_not_called()

    def test_rejects_hardlinked_artifacts(self):
        os.link(self.root / "LICENSE", self.staged / LINUX_ARCHIVE)
        with self.assertRaises(ValueError):
            evidence.staged_artifacts(self.root, VERSION, evidence.LINUX)

    @unittest.skipIf(os.name == "nt", "Creating Windows symlinks may require elevation")
    def test_links_cannot_redirect_inputs_or_outputs(self):
        (self.staged / LINUX_ARCHIVE).symlink_to(self.root / "LICENSE")
        with self.assertRaises(ValueError):
            evidence.staged_artifacts(self.root, VERSION, evidence.LINUX)
        (self.root / "target/evidence").symlink_to(self.staged, target_is_directory=True)
        with self.assertRaises(ValueError):
            evidence.save(self.root, evidence.collect(self.root, "desktop"))
        redirected = self.root / "other"
        redirected.mkdir()
        (redirected / "target").symlink_to(self.root / "target", target_is_directory=True)
        with self.assertRaises(ValueError):
            evidence.staged_artifacts(redirected, VERSION, evidence.LINUX)

    def test_cli_errors_do_not_print_git_or_cargo_output_or_create_reports(self):
        stderr = io.StringIO()
        self.tree.side_effect = ValueError("Frozen Cargo dependency inventory unavailable")
        with mock.patch.object(evidence.release, "ROOT", self.root), \
                mock.patch("sys.argv", ["evidence.py", "server"]), contextlib.redirect_stderr(stderr):
            with self.assertRaises(SystemExit) as failed:
                evidence.main()
        self.assertEqual(failed.exception.code, 2)
        self.assertIn("Frozen Cargo", stderr.getvalue())
        self.assertNotIn(str(self.root), stderr.getvalue())
        self.assertFalse((self.root / "target/evidence").exists())


class GitTests(unittest.TestCase):
    def test_only_the_dirty_bit_survives_untracked_or_non_utf8_names(self):
        with mock.patch.object(subprocess, "check_output", side_effect=[b"f" * 64, b"?? \xfffile\n"]) as run:
            self.assertEqual(evidence.checkout(Path.cwd(), None), {"commit": "f" * 64, "dirty": True})
            self.assertIn("--untracked-files=normal", run.call_args.args[0])
            self.assertIs(run.call_args.kwargs["stderr"], subprocess.DEVNULL)


if __name__ == "__main__":
    unittest.main()
