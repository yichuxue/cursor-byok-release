# Contributing

Issues and pull requests are welcome. Keep each change focused, follow the existing directory structure, and describe the problem and validation results. Use Conventional Commits, such as `fix: correct model selection` or `docs: clarify setup`.

欢迎提交 Issue 和 Pull Request。每次改动保持聚焦，遵循现有目录结构，并说明解决的问题及验证结果。提交信息使用 Conventional Commits。

## Development

The root [Cargo workspace](Cargo.toml) contains the desktop app (`apps/desktop`) and two CLI tools (`crates/cursor-protocol-extractor` and `crates/cursor-capture`). Install Rust stable 1.97+, Node.js 22+, and NSH CLI 0.9.0 to match the exact `nsh-core` and `nsh-base` pins in [`apps/desktop/Cargo.toml`](apps/desktop/Cargo.toml).

根 Cargo 工作区包含桌面应用和两个命令行工具。请安装 Rust stable 1.97+、Node.js 22+ 和 NSH CLI 0.9.0。CLI 版本须与桌面应用精确锁定的 `nsh-core` 和 `nsh-base` 一致。

Run the following commands from the repository root. / 以下命令均在仓库根目录执行。

```bash
make dev-desktop
```

`make dev-desktop` runs `make check-nsh-version` before calling `nsh run` in `apps/desktop`. Before opening a pull request, install Python 3.9+, rustfmt and Clippy, then run the full checks.

`make dev-desktop` 先执行 `make check-nsh-version`，再进入 `apps/desktop` 执行 `nsh run`。提交 PR 前，请安装 Python 3.9+、rustfmt 和 Clippy，运行完整检查。

```bash
make check
```

[`make check`](Makefile) verifies release configuration, runs Node.js and Python tests, checks and tests the Rust workspace, collects dependency and license evidence, then runs `make check-nsh` (`nsh check`, `nsh test`, `nsh build`).

`make check` 校验发布配置，运行 Node.js 和 Python 测试，检查并测试 Rust 工作区，收集依赖与许可信息，最后执行 NSH 检查、测试和构建。

## Dependency updates

[Dependabot](.github/dependabot.yml) checks GitHub Actions and the root Cargo workspace for version updates on Mondays at 09:00 Asia/Shanghai.

Dependabot 每周一北京时间 09:00 检查 GitHub Actions 和根 Cargo 工作区的版本更新。

| Group / 分组 | Version updates | 版本更新范围 |
| --- | --- | --- |
| GitHub Actions · `actions` | Minor and patch updates | 次版本和补丁更新 |
| Cargo · `protobuf` | All versions of `prost`, `prost-*` and `protoc-bin-vendored*` | 这些 Protobuf 依赖的所有更新，包括主版本升级 |
| Cargo · `patches` | Patch updates excluding the Protobuf group, `sqlx*`, `json5` and `nsh-*` | 补丁更新，排除 Protobuf 组、`sqlx*`、`json5` 和 `nsh-*` |

Dependabot ignores `nsh-*` crates. When upgrading NSH, update the CLI, the exact crate pins and `NSH_VERSION` in both [CI](.github/workflows/ci.yml) and [release](.github/workflows/release.yml) workflows together.

Dependabot 忽略 `nsh-*`。升级 NSH 时，须同步更新 CLI、桌面应用锁定的 crate 版本和两个工作流中的 `NSH_VERSION`。

All updates require passing CI and maintainer review. Check affected behavior for patches, run regression checks for minor upgrades, and review migrations for major upgrades as well. Keep Protobuf code generation and runtime versions compatible.

For sensitive changes, verify Cursor protocol encoding, SQLite migration/storage behavior, preservation of Cursor settings, or NSH desktop startup/tray/shutdown behavior as applicable. Check Node.js requirements when upgrading docs build tools. A green CI run does not replace these checks, and dependency PRs are not automatically merged.

所有更新都需要通过 CI 和维护者审查。补丁更新需检查受影响的行为，次版本升级需做运行时回归测试，主版本升级还需审查迁移方案。注意 Protobuf 代码生成与运行时的兼容性，涉及协议、数据库、Cursor 配置或 NSH 桌面生命周期时需补充对应验证。

## Releases

Keep the desktop version (`MAJOR.MINOR.PATCH`) in [`apps/desktop/nsh.json`](apps/desktop/nsh.json) in sync with the `nsh-app-cursor-byok` package version in [`apps/desktop/Cargo.toml`](apps/desktop/Cargo.toml) and the root [`Cargo.lock`](Cargo.lock). In `nsh.json`, keep `"rust": "."` and use a positive safe integer for `build`.

桌面应用版本号（`MAJOR.MINOR.PATCH`）须在 `apps/desktop/nsh.json`、`apps/desktop/Cargo.toml` 和根目录 `Cargo.lock` 的 `nsh-app-cursor-byok` 条目中保持一致。`nsh.json` 中的 `rust` 保持为 `"."`，`build` 须为正安全整数。

Start `.github/release-notes/MAJOR.MINOR.PATCH.md` with `# Cursor BYOK vMAJOR.MINOR.PATCH`. Include both language blocks, delimited by `<!-- lang:zh-CN -->` and `<!-- /lang:zh-CN -->`, and by `<!-- lang:en-US -->` and `<!-- /lang:en-US -->`.

发布说明文件名使用版本号，首行标题中的版本号带 `v` 前缀。中文和英文区块都须包含对应的起止标记。

Run `node .github/scripts/check-release.mjs` to check the release configuration alone. Pushing a `v*` tag or manually selecting an existing tag triggers the `Release desktop app` workflow. It verifies that the tag matches the desktop version (`vMAJOR.MINOR.PATCH`) and points to a commit on `main`. See [`RELEASING.md`](RELEASING.md) for signing and publication to Aliyun OSS and GitHub Releases.

可单独运行 `node .github/scripts/check-release.mjs` 校验发布配置。推送 `v*` 标签或手动指定已有标签可触发发布工作流。工作流会核对标签与桌面版本是否一致，并确认标签指向的提交已包含在 `main` 中。签名及发布至阿里云 OSS 和 GitHub Releases 的流程见 [`RELEASING.md`](RELEASING.md)。

Updater signing uses a minisign private key (`TAURI_SIGNING_PRIVATE_KEY` in GitHub Actions or a local key file outside Git). Its derived public key must match `updater_pubkey` in `support/release/channel.json`. Keep a secure backup of the private key outside Git; changing it breaks signature verification for existing update manifests. These signatures are separate from Apple notarization and Windows code signing.
