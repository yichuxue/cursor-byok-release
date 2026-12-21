# Security

Security fixes target the latest release. Update to that release before reporting a vulnerability.

Please report vulnerabilities privately to the repository maintainers (via the repository's private security advisory channel rather than public issues). Include the affected version, impact, and reproduction steps, and remove API keys, access tokens, and private conversation content before sending.

安全修复面向最新版本。请通过仓库私密安全公告渠道向维护者私下报告漏洞（勿在公开 Issue 中披露），附上受影响版本、影响范围和复现步骤，并移除 API 密钥、Token 和私人对话内容。

## What this app does that matters

- **Local CA & loopback proxy:** Cursor BYOK generates a local CA and asks you to trust it so it can decrypt `*.cursor.sh` HTTPS traffic on loopback. The CA private key stays in `~/.cursor-byok/ca/` (or `~/.cursor-byok-dev/ca/` in development) and never leaves your machine.
- **Cursor settings & Agents Window hook:** Takeover writes a managed loopback proxy entry into Cursor's `settings.json` and, when enabled, appends a delimited hook to `agent-host-daemon` (`daemon.cjs`) with a SHA-256 verified backup. Cleanup only removes managed blocks written by this app and preserves unrelated user or enterprise settings.
- **Credentials & backups:** Provider API keys stay in the local data directory (`~/.cursor-byok/providers.json`) and are excluded from call logs (authorization headers are stripped). Optional encrypted configuration backups use `PBKDF2-HMAC-SHA256` + `AES-256-GCM` with `0o600` atomic writes on Unix.

## Release signing and updates

- **Updater manifests:** Releases are hosted on Aliyun OSS (`https://cursor-byok.oss-cn-guangzhou.aliyuncs.com`). Update manifests (`latest.json`) are accompanied by detached Ed25519 signatures (`latest.json.sig`) verified against `updater.publicKey` in `apps/desktop/nsh.json` (derived from `support/release/channel.json`). The app refuses any manifest with an invalid signature or mismatched artifact SHA-256.
- **macOS signing & notarization:** Official macOS releases (`.app.tar.gz` and `.dmg`) are signed with an Apple Developer ID Application certificate and notarized with Apple. Local builds without `signing/` credentials fall back to ad-hoc signing (`-`).
