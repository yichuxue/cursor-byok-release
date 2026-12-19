<div align="center">

# cursor-byok

Bring your own model APIs to Cursor.

[Download](https://github.com/leehainuo/cursor-byok/releases) · [Report an Issue](https://github.com/leehainuo/cursor-byok/issues) · [中文说明](./README-CN.md)

[![Release](https://img.shields.io/github/v/release/leehainuo/cursor-byok?style=flat-square)](https://github.com/leehainuo/cursor-byok/releases)
[![License](https://img.shields.io/badge/license-MIT-blue?style=flat-square)](./LICENSE)
![Platforms](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey?style=flat-square)

</div>

![Connect cursor-byok to a wide range of model APIs](./images/en-brand-1.png)

![cursor-byok dashboard](./images/en-home-1.png)

## About

cursor-byok is an open-source local model gateway and native NSH desktop application for Cursor. Connect your own API keys and channels while keeping Cursor's native client-side Agent loop, tool calling, Skills, MCP, subagents, and official account coexistence.

See the [desktop architecture](./apps/desktop/README.md), [embedded gateway library](./server/README.md), [system design](./DESIGN.md), [verification matrix](./support/verification.md), and [upstream comparison](./support/upstream-comparison.md).

## Features

- **Native Cursor Agent takeover:** Initialize and trust a local CA certificate in **System settings → Cursor integration**, then flip a single **Cursor takeover** switch in the status bar to route custom models through a managed `127.0.0.1` HTTPS proxy and restore Cursor settings cleanly when turned off.
- **Four built-in protocols:** First-class Rust adapters for **OpenAI Chat Completions** (`/v1/chat/completions`), **OpenAI Responses** (`/v1/responses`), **Anthropic Messages** (`/v1/messages`), and **Google Gemini** (`generateContent` / `streamGenerateContent`, supported in the External API, Model Tests, and Git Commit generation).
- **Channel & key management:** Discover provider catalogs, manage up to 32 round-robin credentials per channel stored in your OS credential store (macOS Keychain, Windows Credential Manager, Linux Secret Service), configure context/output limits and custom token pricing, and run controlled text, tool-call, and image-input tests.
- **Persistent local External API (`/byok/v1/*`):** Expose `GET /byok/v1/models` and `POST /byok/v1/{chat/completions,responses,messages}` on `127.0.0.1:<port>` for other local tools with a dedicated access key, persisted port, and optional auto-start independent of Cursor takeover.
- **Native Git commit messages & observability:** Route Cursor's native Git commit message button to a dedicated BYOK model, track token usage, cache hit rates, 365-day activity heatmaps, and per-attempt send timelines, and export redacted call metadata as JSON.

![cursor-byok model settings](./images/en-model-1.png)

## How It Works

```text
Cursor client (native client-side Agent loop, tools, MCP, Skills)
    │
    │ 127.0.0.1 HTTPS proxy (local CA)
    │ AvailableModels + BidiAppend / RunInferenceSSE + WriteGitCommitMessage
    ▼
cursor-byok NSH desktop & embedded cursor-server
    │                                   ▲
    │                                   │ 127.0.0.1:<port>/byok/v1/*
    │                                   └── Local CLI / external apps (Bearer key)
    ▼
Your configured providers (OpenAI Chat · OpenAI Responses · Anthropic · Gemini)
```

cursor-byok injects client-loop bootstrap flags so Cursor runs its own native Agent tool loop locally and invokes cursor-byok for single-turn model inference. Official Cursor models continue to pass through to Cursor's official upstream, while API keys stay in your operating system's credential store and call metadata is stored in a local SQLite database.

## Why This Project

Many Agent products bundle their tool capabilities with a fixed set of models, subscriptions, and billing options, leaving users limited to the channels offered by the platform.

cursor-byok returns model choice to the user. Developers can make full use of the APIs and credits they already have, choose the models and providers that fit their needs, and inspect every outbound send attempt locally.

## Acknowledgements

Based on [leookun/cursor-byok](https://github.com/leookun/cursor-byok), independently maintained by [leehainuo](https://github.com/leehainuo). Thanks to the original author and all contributors.

Released under the [MIT License](./LICENSE). Upstream copyright and license notices are preserved in [Third-Party Licenses](./THIRD-PARTY-LICENSES.md).
