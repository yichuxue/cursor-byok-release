import contextlib
import io
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import inventory


class InventoryTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="inventory (fixture) ")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.manifest = self.root / "apps/desktop/Cargo.toml"
        self.target = "aarch64-apple-darwin"
        self.header = f"nsh-app-cursor-byok v3.0.0 ({self.manifest.parent})\t\n"
        runner = mock.patch.object(inventory.subprocess, "run")
        self.run_command = runner.start()
        self.addCleanup(runner.stop)

    def collect(self, rows):
        self.run_command.return_value = subprocess.CompletedProcess(
            "cargo", 0, stdout=rows.encode("utf-8"),
        )
        return inventory.dependencies(self.root, self.manifest, "nsh-app-cursor-byok", self.target)

    def test_frozen_default_features_for_one_target_including_build_but_not_dev(self):
        self.collect(self.header)
        self.run_command.assert_called_once_with(
            [
                "cargo", "tree", "--frozen", "--color", "never", "--manifest-path",
                str(self.manifest), "--target", self.target, "--package", "nsh-app-cursor-byok",
                "--prefix", "none", "--edges", "normal,build", "--format", "{p}\t{l}",
            ],
            cwd=self.root, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, timeout=60,
        )

    def test_stable_deduplication_retains_versions_expressions_and_unknowns(self):
        expression = "(MIT OR Apache-2.0) AND Unicode-3.0"
        rows = [
            "versioned v1.2.3-rc.1+build.9\tMIT/Apache-2.0\n",
            "versioned v1.0.0\tApache-2.0 WITH LLVM-exception\n",
            f"serde_derive v1.0.0 (proc-macro)\t{expression}\n",
            f"serde_derive v1.0.0 (proc-macro)\t{expression} (*)\n",
            "absent v0.2.0\t\n",
            "absent v0.2.0\t (*)\n",
        ]
        first = self.collect(self.header + "".join(rows))
        self.assertEqual(first, self.collect(self.header + "".join(reversed(rows))))
        self.assertEqual(first, [
            dict(name="absent", version="0.2.0", source="crates.io", license=None),
            dict(name="nsh-app-cursor-byok", version="3.0.0", source="workspace", license=None),
            dict(name="serde_derive", version="1.0.0", source="crates.io", license=expression),
            dict(name="versioned", version="1.0.0", source="crates.io",
                 license="Apache-2.0 WITH LLVM-exception"),
            dict(name="versioned", version="1.2.3-rc.1+build.9", source="crates.io",
                 license="MIT/Apache-2.0"),
        ])
        self.assertNotIn(str(self.root), json.dumps(first))

    def test_desktop_crate_accepts_both_crate_and_workspace_manifests(self):
        self.run_command.return_value = subprocess.CompletedProcess(
            "cargo", 0, stdout=self.header.encode("utf-8"),
        )
        crate_records = inventory.dependencies(
            self.root, self.manifest, "nsh-app-cursor-byok", self.target,
        )
        self.assertEqual([record["source"] for record in crate_records], ["workspace"])

        self.run_command.return_value = subprocess.CompletedProcess(
            "cargo", 0, stdout=self.header.encode("utf-8"),
        )
        root_records = inventory.dependencies(
            self.root, self.root / "Cargo.toml", "nsh-app-cursor-byok", self.target,
        )
        self.assertEqual([record["source"] for record in root_records], ["workspace"])

    def test_rejects_nonpublic_sources_unsafe_license_and_conflicting_records(self):
        for invalid in [
            "private v1.2.3 (https://private.invalid/repository#1234)\tMIT",
            "private v1.2.3 (registry `private`)\tMIT",
            f"private v1.2.3 ({self.root}/apps/desktop)\tMIT",
            f"nsh-app-cursor-byok v1.2.3 ({self.root}/private)\tMIT",
            f"cursor-server v0.1.0 ({self.root}/server)\t",
            f"cursor-byok-native v0.1.0 ({self.root}/apps/desktop/ext/cursor-byok-native)\t",
            f"cursor-capture v0.1.0 ({self.root}/crates/cursor-capture)\t",
            "nsh-app-cursor-byok v3.0.0\tMIT",
            "private v1.2.3\thttps://private.invalid/license",
            "private v1.2.3\t/private/path",
            "private v1.2.3\tC:\\private\\license",
            "private v1.2.3\tMIT\nprivate v1.2.3\tGPL-3.0",
            "private v1.2.3\tMIT\tignored",
            "invalid private data",
        ]:
            with self.assertRaises(ValueError) as error:
                self.collect(self.header + invalid)
            self.assertNotIn("private", str(error.exception))
            self.assertNotIn(str(self.root), str(error.exception))

    def test_accepts_nested_license_groups_and_legacy_slash_expressions(self):
        expressions = [
            ("wrapped", "(MIT)"),
            ("nested_left", "((MIT OR Apache-2.0) AND Unicode-3.0)"),
            ("nested_right", "(MIT OR (Apache-2.0 WITH LLVM-exception))"),
            ("nested_both", "((MIT OR Apache-2.0) AND (BSD-3-Clause OR Zlib))"),
            ("slash_compact", "MIT/Apache-2.0/BSD-3-Clause"),
            ("slash_spaced", "MIT / Apache-2.0"),
            ("slash_grouped", "(MIT/Apache-2.0)"),
            ("slash_pair_grouped", "(MIT)/(Apache-2.0)"),
            ("slash_nested", "((MIT / Apache-2.0) OR (BSD-3-Clause WITH LLVM-exception))"),
        ]
        rows = "".join(f"{name} v1.0.0\t{expression}\n" for name, expression in expressions)
        records = self.collect(self.header + rows)
        by_name = {record["name"]: record["license"] for record in records}
        for name, expression in expressions:
            self.assertEqual(by_name[name], expression)

    def test_rejects_unbalanced_or_malformed_license_groups(self):
        for expression in [
            "(MIT",
            "MIT)",
            "(MIT OR Apache-2.0",
            "MIT OR Apache-2.0)",
            "((MIT OR Apache-2.0)",
            "(MIT OR Apache-2.0))",
            "MIT OR (Apache-2.0",
            "MIT) OR (Apache-2.0",
            "(MIT)) OR ((Apache-2.0)",
            "MIT/(Apache-2.0",
            "MIT)/Apache-2.0",
            "MIT)/(Apache-2.0",
            "()",
            "() OR MIT",
            "MIT OR ()",
            ")MIT(",
            "(MIT)(Apache-2.0)",
            "(MIT) (Apache-2.0)",
            "MIT /Apache-2.0",
            "MIT/ Apache-2.0",
            "MIT//Apache-2.0",
        ]:
            with self.subTest(expression=expression):
                with self.assertRaises(ValueError) as error:
                    self.collect(self.header + f"pkg v1.0.0\t{expression}\n")
                self.assertEqual(str(error.exception), "Invalid dependency license expression")

    def test_empty_or_wrong_tree_rejected(self):
        for rows in ["", "wrong v0.1.0\tMIT\n", "nsh-app-cursor-byok v3.0.0\t"]:
            with self.assertRaises(ValueError):
                self.collect(rows)

    def test_invalid_invocation_never_starts_cargo(self):
        for manifest, package, target in [
            (Path("apps/desktop/Cargo.toml"), "nsh-app-cursor-byok", self.target),
            (self.root / "outside/Cargo.toml", "nsh-app-cursor-byok", self.target),
            (self.root / "server/Cargo.toml", "cursor-server", self.target),
            (self.manifest, "nsh-app-cursor-byok", "all"),
            (self.manifest, "nsh-app-cursor-byok", "--all-features"),
            (self.manifest, "nsh-app-cursor-byok", "/private/target.json"),
            (self.manifest, "cursor-server", self.target),
            (self.manifest, "cursor-byok-native", self.target),
            (self.manifest, "unknown", self.target),
        ]:
            with self.assertRaises(ValueError):
                inventory.dependencies(self.root, manifest, package, target)
        self.run_command.assert_not_called()

    def test_cargo_failure_does_not_echo_input_or_return_partial_data(self):
        private = "https://private.invalid/metadata"
        for failure in [
            OSError(private),
            subprocess.TimeoutExpired(private, 60, output=private.encode()),
            subprocess.CompletedProcess(private, 1, self.header.encode(), private.encode()),
            subprocess.CompletedProcess(private, 0, b"\xff"),
        ]:
            self.run_command.side_effect = [failure]
            output = io.StringIO()
            with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
                with self.assertRaises(ValueError) as error:
                    inventory.dependencies(self.root, self.manifest, "nsh-app-cursor-byok", self.target)
            self.assertEqual(output.getvalue(), "")
            self.assertNotIn(private, str(error.exception))
            self.assertNotIn(str(self.root), str(error.exception))


if __name__ == "__main__":
    unittest.main()
