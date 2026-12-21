# Cursor BYOK

<img align="right" src="./apps/desktop/assets/icon.svg" width="72" alt="">

Use your own model API in **Cursor** / **Grok Build**. Add a provider, pick its model in the editor’s model picker, and start chatting. Supported chat APIs are OpenAI Chat Completions, OpenAI Responses, Anthropic Messages, and Gemini GenerateContent.

[Install](#install) · [Quick start](#quick-start) · [Build from source](#build-from-source) · [简体中文](./README-CN.md)

> Unofficial project, not affiliated with Cursor.

## Install

Cursor BYOK v3.0.0 is distributed via its self-hosted Aliyun OSS channel (`https://cursor-byok.oss-cn-guangzhou.aliyuncs.com`), with Ed25519-signed update manifests (`latest.json` + `latest.json.sig`) and built-in in-app updates. You do not need Rust or NSH to run a packaged build.

- **macOS 14+** — Apple Silicon (`cursor-byok-3.0.0-macos-arm64.dmg`) or Intel (`cursor-byok-3.0.0-macos-x64.dmg`). Release builds are signed with an Apple Developer ID certificate and notarized with Apple.
- **Windows 10 version 1809 or later** — x64 per-user NSIS installer (`cursor-byok-3.0.0-windows-x64-setup.exe`, localized in Simplified Chinese and English) or portable zip (`cursor-byok-3.0.0-windows-amd64.zip`).
- **Linux** — build from source below (requires GTK 4.14+ and glibc 2.39+, for example Ubuntu 24.04).

Direct release downloads follow the OSS layout:

```text
https://cursor-byok.oss-cn-guangzhou.aliyuncs.com/
├── latest.json                                       # Signed update manifest
├── latest.json.sig                                   # Detached Ed25519 signature
└── 3.0.0/
    ├── cursor-byok-3.0.0-macos-arm64.dmg             # macOS Apple Silicon installer
    ├── cursor-byok-3.0.0-macos-x64.dmg               # macOS Intel installer
    ├── cursor-byok-3.0.0-macos-aarch64.app.tar.gz    # macOS Apple Silicon updater archive
    ├── cursor-byok-3.0.0-macos-x86_64.app.tar.gz     # macOS Intel updater archive
    ├── cursor-byok-3.0.0-windows-x64-setup.exe       # Windows x64 NSIS installer
    └── cursor-byok-3.0.0-windows-amd64.zip           # Windows x64 updater / portable archive
```

## Quick start

1. **Add a model.** Under **Providers → Add provider**, enter a name, your provider’s base URL, and an API key. Use **Fetch models** or enter a model ID manually, select the matching API protocol (or use **Detect APIs**), and save. If you already use [Magpie](https://github.com/yetone/magpie), you can enable the built-in **Local Magpie** provider instead to sync your local models read-only.
2. **Trust the local CA.** Open the **Cursor** status card at the bottom of the sidebar and select **Initialize CA**. Choose **Install local CA…**, review the command, and run it in your terminal. Return to the app and refresh. The app never asks for your administrator password directly.
3. **Enable takeover.** Once the CA is ready, turn on the takeover switch in the status card. This writes a managed loopback proxy entry to Cursor’s `settings.json` and, when a standard Cursor installation is found, adds a self-contained proxy hook to its background `agent-host-daemon` (`daemon.cjs`) with a SHA-256 verified local backup so Agents Window routes through the local proxy without injecting proxy environment variables into Cursor’s main process. Turning takeover off removes the hook and preserves changes outside the managed block. **Running Agents Window processes do not automatically switch proxies.** Finish active tasks before toggling takeover, then restart Cursor.
4. **Verify the first call.** In the editor’s model picker, select the model you added and send a message. Open **Calls** in Cursor BYOK to inspect which model handled the request and whether it succeeded. If the model is missing from the picker, verify that the provider, key, and model are all enabled.

Additional built-in tools in **System settings** and the takeover sheet:
- **`grokk` launcher** — optional shell wrapper for native Grok CLI (`grok`) that routes through the local proxy without altering `grok`.
- **Remote-SSH proxy** — configures `~/.ssh/config` hosts with per-developer tunnel ports and `LC_CURSOR_BYOK` isolation for shared Linux servers.
- **Configuration backup** — exports and restores portable JSON backups with optional secret redaction or password encryption (`PBKDF2-HMAC-SHA256` + `AES-256-GCM`).

## Usage and cost

**Overview** summarizes calls recorded on this machine. Filter by model or date range to inspect call counts, token usage, cache hit rate, and actual/estimated cost. Open **Calls** to inspect individual requests.

![Overview showing token usage, cache hit rate, estimated cost, and daily activity](./images/overview.png)

## What stays on your machine

- **Traffic.** The local proxy decrypts HTTPS only for `*.cursor.sh` on loopback. Only allowlisted RPCs are routed to the local service; all other hosts are tunneled without decryption. When you use a custom model, its configured provider API receives the prompt and attached context.
- **Files.** Release builds store data in `~/.cursor-byok/` by default (`providers.json` holds provider keys; `ca/` holds the local CA certificate and private key; `calls.db` holds call records). Never share `providers.json` or `ca/`. If detailed logging is enabled in **System settings**, `calls.db` can store request and response bodies even though authorization headers are stripped.
- **Turning takeover off.** Use the sidebar switch. The app removes its managed loopback proxy entry and `daemon.cjs` hook before stopping the proxy, without disturbing unrelated proxy settings.

## Build from source

This repository uses a single Cargo workspace (`Cargo.toml`) with three crates:

```text
cursor-byok/
├── apps/desktop/                    # nsh-app-cursor-byok — NSH TSX + Rust desktop app
├── crates/cursor-capture/           # Standalone loopback protocol capture/debugger CLI
├── crates/cursor-protocol-extractor/# Cursor protobuf schema extractor CLI
├── protocols/cursor/                # Cursor protobuf definitions
└── support/release/                 # Aliyun OSS build, signing, NSIS, and evidence tooling
```

Install [rustup](https://rustup.rs/) (Rust 1.97+, stable recommended), Node.js 22+, and the pinned [NSH CLI 0.9.0](https://github.com/longbridge/nsh/releases/tag/v0.9.0) (matching `nsh-core` in [`apps/desktop/Cargo.toml`](./apps/desktop/Cargo.toml)). For Linux build prerequisites (`build-essential`, `cmake`), see [`.github/workflows/ci.yml`](./.github/workflows/ci.yml).

From the repository root:

```sh
make dev-desktop    # launches apps/desktop with `nsh run`
make check          # runs release config, script/python tests, fmt, clippy, cargo test, and nsh check/test/build
```

Development builds use `~/.cursor-byok-dev/` by default, isolated from release data. Set `CURSOR_BYOK_DATA_DIR` to override the data directory. See [`RELEASING.md`](./RELEASING.md) for signing, notarization, Windows NSIS packaging, and OSS release procedures.

## Further reading

- [Desktop app crate](./apps/desktop/README.md) — NSH build/test commands and native binding layout.
- [Custom providers](./apps/desktop/docs/CUSTOM_PROVIDERS.md) and [Local Magpie](./apps/desktop/docs/LOCAL_MAGPIE.md) — API protocols, model discovery, and multi-key rotation.
- [System settings](./apps/desktop/docs/SYSTEM_SETTINGS.md) and [call logging](./apps/desktop/docs/MODEL_CALLS.md) — model picker options, backup/restore, and log retention.
- [Local takeover](./apps/desktop/docs/CURSOR_TAKEOVER.md), [inference routing](./apps/desktop/docs/LOCAL_LOOP.md), and [protocol notes](./docs/protocol/README.md) — how an editor request reaches a provider.
- [Protocol capture CLI](./crates/cursor-capture/README.md) — standalone loopback debugger for Cursor RPCs.
- [Sandbox build cache](./docs/cursor-sandbox-mbx.md) — using `mbx` inside sandboxed agent environments.
- [Releasing](./RELEASING.md) — Developer ID signing, notarization, Windows NSIS packaging, and Aliyun OSS publishing.

## Credits and license

Built on the local takeover architecture from [hainuoli/cursor-byok](https://github.com/hainuoli/cursor-byok) and [leookun/cursor-byok](https://github.com/leookun/cursor-byok). [Magpie](https://github.com/yetone/magpie) inspired the provider screens. Thanks to the [LINUX DO](https://linux.do/) community.

[MIT License](./LICENSE) · [Third-party notices](./THIRD-PARTY-LICENSES.md) · [Report a vulnerability privately](./SECURITY.md)
