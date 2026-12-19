# Contributing

Issues and pull requests are welcome. Keep each change focused, follow the existing directory structure, and describe the problem and validation results. Use Conventional Commits, such as `fix: correct model selection` or `docs: clarify setup`.

欢迎提交 Issue 和 Pull Request。每次改动保持聚焦，遵循现有目录结构，并说明解决的问题及验证结果。提交信息使用 Conventional Commits。

## Development

Install Rust stable, Node.js 22+, and the pinned NSH CLI (`0.9.0`, matching `apps/desktop/ext/cursor-byok-native/Cargo.toml`).

```bash
make dev-desktop
```

Before opening a pull request:

```bash
make check
```

## Dependency updates

Dependabot checks on Mondays at 09:00 Asia/Shanghai across GitHub Actions, `apps/docs` (npm), the root Cargo workspace (`server/`), and `/apps/desktop/ext/cursor-byok-native` (Cargo). Ordinary patch updates are grouped; ordinary minor and major updates get individual PRs. Protobuf packages (`prost`, `prost-*`, `protoc-bin-vendored*`) are grouped by family at every version level, including major upgrades. `sqlx*` and `json5` stay out of the general root Rust patch group, and `nsh-*` crates in `cursor-byok-native` are excluded from automated bumps so pinned crate versions stay aligned with the pinned NSH CLI version. Security updates remain enabled and are not included in version-update groups.

All updates require passing CI and maintainer review. Patch updates need checks of affected behavior; minor updates need runtime regression checks; major updates also need a migration review. Protobuf code generation and runtime versions must remain compatible, and NSH CLI + `nsh-*` crate upgrades must be updated and verified together.

For sensitive changes, verify Cursor protocol encoding, SQLite migration/storage behavior, preservation of Cursor settings, or NSH desktop startup/tray/shutdown behavior as applicable. Check Node.js requirements when upgrading docs build tools. A green CI run does not replace these checks, and dependency PRs are not automatically merged.

依赖更新按普通补丁、独立版本升级和关联依赖家族组织。所有更新都需要 CI 和维护者审查；涉及协议、数据库、Cursor 配置或 NSH 桌面生命周期时，需补充对应的运行验证。

## Releases

Desktop identity and version live in `apps/desktop/nsh.json`; `server/Cargo.toml` (`cursor-server`) must stay aligned with `Cargo.lock`, and `apps/desktop/ext/cursor-byok-native/Cargo.toml` must stay linked to `../../../../server` with an exact `=nsh-core` pin.

Write the release notes in `.github/release-notes/MAJOR.MINOR.PATCH.md` (first line `# Cursor BYOK vMAJOR.MINOR.PATCH`).

Run `node .github/scripts/check-release.mjs` and `make check` (which runs Rust checks, docs build, and `make check-nsh` / `nsh build`).

The maintainer tags `vMAJOR.MINOR.PATCH` after CI passes on `main`. The `Release desktop app` workflow validates the tag commit on `main`, runs CI, and archives signed macOS (`macos-aarch64`, `macos-x86_64`) build artifacts and offline evidence (Windows x64 is built on a Windows host via `support/release/build-windows.ps1` and signed on Mac). Ordinary commits do not publish releases. To recover an unpublished release after fixing the workflow, run `Release desktop app` manually from `main` with its existing tag; published versions are rejected. OSS publication is run locally by the maintainer (see `RELEASING.md`).

Updater signing uses a minisign private key (`TAURI_SIGNING_PRIVATE_KEY` in GitHub Actions or a local key file outside Git). Its derived public key must match `updater_pubkey` in `support/release/channel.json`. Keep a secure backup of the private key outside Git; changing it breaks signature verification for existing update manifests. These signatures are separate from Apple notarization and Windows code signing.
