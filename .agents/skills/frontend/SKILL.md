---
name: frontend
description: Implement and review the Cursor BYOK NSH desktop frontend. Use for changes under apps/desktop involving navigation, layout, settings, lists, charts, themes, or native integration.
---

# Cursor BYOK Desktop

`apps/desktop` is the single shipping desktop application, built with NSH (`.tsx`) and an in-process Rust native extension (`ext/cursor-byok-native`) backed by `cursor_server`.

## Directory Architecture

```text
apps/desktop/
├── App.tsx                       # Creates the application-owned native Gateway
├── nsh.json                      # NSH app identity, window bounds, capabilities, and locales
├── theme.json                    # Light/dark theme design tokens
├── locales/                      # YAML locale catalogs (zh.yml, en.yml, pt.yml)
├── src/
│   ├── shell/
│   │   ├── Application.tsx       # Explicit quit lifecycle, system tray, and main window
│   │   ├── Desktop.tsx           # Top capsule navigation, subscriptions, and snapshots
│   │   ├── StatusBar.tsx         # Cursor takeover switch, proxy status, default model, theme
│   │   ├── UserGuide.tsx         # Offline 3-step setup guide dialog
│   │   └── Build.ts              # Installed vs development isolated-DB detection
│   ├── screens/                  # Overview, Calls, Models, Settings, ExternalApi, CommitSettings, etc.
│   ├── ui/                       # Redacted GatewayError mapping, Operation state, Scrollbar
│   └── fixtures/                 # In-memory Gateway and LaunchAtLogin fixtures for headless tests
├── ext/cursor-byok-native/       # Separate Cargo workspace; in-process Rust bridge to cursor-server
└── *.test.tsx                    # Headless UI integration tests
```

## Runtime & Ownership Boundaries

- Use the native `Gateway` (`cursor-byok/native`) in-process for all data reads and mutations; do not serialize desktop management calls over loopback HTTP.
- Closing the main window stops UI subscriptions while keeping the gateway alive in the background tray; only explicit application quit calls `gateway.shutdown()`.
- Keep native entry integration tests in `apps/desktop/ext/cursor-byok-native/src/tests/` with temporary databases and local fixtures.
- Never write sensitive commands or identifiers to the system clipboard automatically; provide explicit select-all actions (`area.selectAll()`) so the user copies with the OS shortcut.

## Validation

From the repository root, run `make check-nsh` (or `make dev-desktop` to launch in development mode with an isolated database). The `nsh` CLI version must match the pinned `nsh-core` version in `apps/desktop/ext/cursor-byok-native/Cargo.toml` (which is a separate Cargo workspace from the root workspace).
