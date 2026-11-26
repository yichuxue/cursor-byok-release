---
name: release
description: Prepare, authorize, publish, and verify Cursor BYOK desktop releases on the self-hosted Aliyun OSS update channel. Use for version bumps, updater signing, release manifests, or release-readiness checks.
---

# Desktop release

Releases are signed on the maintainer's Mac and published to Aliyun OSS; `.github/workflows/release.yml` is the upstream's GitHub flow and is not used here. `RELEASING.md` is the step-by-step procedure and `support/release/release.py` is the tool that the `make release-*` targets call (`keycheck`, `build-macos`, `build-windows`, `plan`, `publish`).

## Publication authority

- The repository owner authorizes releases. Require an explicit instruction before `make release-publish` or any other write to the bucket. Preparing a commit, staging artifacts, or running `make release-macos` does not authorize publication.
- Never republish an existing version. `release.py publish` refuses to replace a version already on OSS; pass `--force` only on an explicit instruction.
- Never print, copy, or commit the updater private key (`~/.config/cursor-byok/updater-private.key`) or its password, and do not read the key file. Build and signing steps take the key from `UPDATER_KEY` and its password, if any, from `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`; nothing prompts for it. When a password is needed and is not in the environment, hand the command to the maintainer to run.
- OSS credentials come from `OSS_ACCESS_KEY_ID` and `OSS_ACCESS_KEY_SECRET`. Never place them in a file in this repository.
- Updater signing is distinct from Apple code signing and Windows code signing. The build is ad-hoc signed and not notarized; do not claim platform trust that was not configured and verified.

## Release inputs

Keep the desktop version identical in these files; leave the independent server version unchanged:

```text
cursor-byok/
├── Cargo.lock                            # Desktop package lock entry
├── apps/desktop/
│   ├── package.json                      # Frontend package version
│   ├── package-lock.json                 # Frontend lock and root package versions
│   └── src-tauri/
│       ├── Cargo.toml                    # Desktop Rust package version
│       ├── tauri.conf.json               # App version, updater endpoint and public key
│       └── src/update/mod.rs             # Windows portable manifest endpoint
└── .github/release-notes/<version>.md    # First line "# Cursor BYOK v<version>"; becomes the update notes
```

Use stable SemVer, `MAJOR.MINOR.PATCH`, and never republish a version. The updater channel is `plugins.updater.endpoints` in `tauri.conf.json`: an OSS default-domain HTTPS URL ending in `/latest.json`. `src/update/mod.rs` must name the same channel for `portable-latest.json`. Both are baked into the app at build time, so changing them requires a rebuild and one manual reinstall.

## Prepare and validate

1. Inspect local changes and preserve unrelated work.
2. Update the version in the files above and write the release notes.
3. Run `python3 support/release/release.py keycheck` and confirm the local key matches the shipped public key.
4. Run `make check`. `check-release.mjs` verifies versions, the updater channel, licenses, and protocol inputs.

## Publish and verify

After publication is explicitly authorized, follow `RELEASING.md`:

1. `make release-macos` builds and signs the macOS updater bundle on the maintainer's Mac.
2. `make release-windows WINDOWS_EXE=... [WINDOWS_SETUP=...]` packages an executable built on Windows and signs it on the Mac, so the key never leaves the Mac.
3. `python3 support/release/release.py plan --dir target/publish` regenerates the manifests from the staged artifacts, verifying every signature against the shipped public key, and shows exactly what will be uploaded. Review it with the maintainer.
4. `make release-publish` does the same and then uploads, then fetches every object anonymously. Report the two manifest URLs and the verified object count. If the anonymous check fails with HTTP 403, the bucket is not public-read or still has block public access on.

## Intro page and tutorial

`site/` is the static intro page. `site/main.js` fills the current version and the macOS DMG / Windows Setup links from `latest.json` and `portable-latest.json`; the `url` inside each manifest is the in-app updater artifact, not the visitor download. The links in `site/index.html` are only the no-JavaScript fallback, so a version bump does not require an HTML deploy. `apps/docs/` is the tutorial at `/cursor-byok/docs/`, a static Next.js export that the app's "使用教程" menu entry opens; review its installation page, in both languages, when system requirements, signing, or the update flow change. After both platforms are published, offer to update the tutorial when those facts changed, rerun `node support/screenshots.mjs` if the UI changed, and deploy as described in the "介绍页和教程" section of `RELEASING.md`. Deploying writes to the maintainer's server, so it needs the maintainer's go-ahead each time.
