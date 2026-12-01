---
name: release
description: Prepare, authorize, publish, and verify Cursor BYOK GPUI desktop releases on the self-hosted Aliyun OSS update channel. Use for version bumps, updater signing, release manifests, or release-readiness checks.
---

# Desktop Release

Releases are signed on the maintainer's Mac and published to Aliyun OSS via `support/release/release.py` (`keycheck`, `keygen`, `build-macos`, `build-windows`, `plan`, `publish`).

## Publication Authority

- Require explicit authorization from the repository owner before running `make release-publish` or writing to OSS.
- Never republish an existing version without explicit `--force` authorization.
- Never read, print, copy, or commit `~/.config/cursor-byok/updater-private.key` or `OSS_ACCESS_KEY_*`.

## Release Inputs

Keep the desktop version and updater channel synchronized across:

```text
cursor-byok/
├── Cargo.lock                            # cursor-byok-desktop lock entry
├── apps/desktop/
│   ├── Cargo.toml                        # package.version + [package.metadata.cursor_byok]
│   └── src/update/mod.rs                 # MACOS_UPDATE_ENDPOINT, PORTABLE_UPDATE_ENDPOINT, UPDATER_PUBLIC_KEY_BASE64
└── .github/release-notes/<version>.md    # First line "# Cursor BYOK v<version>"
```

## Validate

```bash
python3 support/release/release.py keycheck
make check
```
