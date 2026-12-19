---
name: release
description: Prepare, authorize, publish, and verify Cursor BYOK NSH desktop releases on the self-hosted Aliyun OSS update channel. Use for version bumps, updater signing, release manifests, or release-readiness checks.
---

# Desktop Release

Releases are signed on the maintainer's Mac and published to Aliyun OSS via `support/release/release.py` (`keycheck`, `keygen`, `build-macos`, `build-windows`, `plan`, `publish`).

## Publication Authority

- Require explicit authorization from the repository owner before running `make release-publish` or writing to OSS.
- Never republish an existing version without explicit `--force` authorization.
- Never read, print, copy, or commit `~/.config/cursor-byok/updater-private.key`, `signing/*`, or `OSS_ACCESS_KEY_*`.

## Release Inputs

Keep desktop identity, server metadata, and updater channel synchronized across:

```text
cursor-byok/
├── apps/desktop/
│   ├── nsh.json                                  # name, id, SemVer version, build, singleInstance
│   └── ext/cursor-byok-native/Cargo.toml         # cursor-byok-native version + pinned =nsh-core
├── server/Cargo.toml                             # cursor-server library version (synced in Cargo.lock)
├── support/release/channel.json                  # updater_endpoints, updater_pubkey, bundle_resources
└── .github/release-notes/<version>.md            # First line "# Cursor BYOK v<version>"
```

## Validate

```bash
node .github/scripts/check-release.mjs
python3 support/release/release.py keycheck
make check
```
