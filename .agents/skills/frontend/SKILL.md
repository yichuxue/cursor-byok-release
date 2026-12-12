---
name: frontend
description: Implement and review the Cursor BYOK pure-Rust GPUI desktop frontend. Use for changes under apps/desktop involving routing, page layout, window chrome, settings UI, virtualized lists, charts, themes, or GPUI view architecture.
---

# Cursor BYOK GPUI Desktop

Build on `gpui-kit` (`gpui` + `gpui-base` + `gpui-component`) and the theme/state architecture in `apps/desktop/src`.

## In-Process Control Boundary

- Call `cursor_server::control::ControlService` directly in-process via `DesktopRuntime::call(|control| async move { ... })` (`apps/desktop/src/runtime.rs`). Do not serialize desktop UI calls over loopback HTTP.
- Keep `gpui-kit` on default features (`gpui-pre`, `component`, `assets`, `x11`) without enabling `tree-sitter` features (because `crates/semble-core` already links C `tree-sitter`).
- Keep GPUI in `QuitMode::Explicit` (`gpui_kit::application().with_quit_mode(gpui_kit::QuitMode::Explicit)` in `apps/desktop/src/main.rs`) and destroy the GPUI `Window` (`cx.on_window_closed` -> `notify_main_window_closed` in `apps/desktop/src/platform/window.rs`) when the user closes the window so GPU textures and view entities are freed while staying resident in the background system tray on macOS, Windows, and Linux; recreate `RootView` on tray/reopen wake.

## Module & View Structure

```text
apps/desktop/src/
├── main.rs            # Single-instance guard, StartupDiagnostics, DesktopRuntime, GPUI app loop
├── runtime.rs         # Multi-thread Tokio runtime + oneshot GPUI <-> ControlService bridge
├── assets.rs          # Bundled MDI SVG icons, provider logos, and HFKos number font
├── theme.rs           # Emerald Dark/Light Palette + typography/layout tokens
├── i18n.rs            # Embedded locales/{zh-CN,en-US,pt-BR}.json + sys-locale + ui-preferences.json
├── format.rs          # Compact numbers, USD, durations, timestamps, host & plugin text helpers
├── state/             # Entity<AppState> and Entity<UpdateState>
├── platform/          # window, tray, single_instance, autostart, macos_dock, terminal
├── update/            # OSS manifest checker + minisign verifier + macOS/Windows self-replacement
├── ui/                # Reusable primitives: button, capsule, card, form, icon, modal, page, pagination, select, switch, tabs, toast
├── shell/             # 44px TitleBar header, RootView route switcher + toast/modals, 34px status bar
└── pages/             # home, calls, models (incl. editor + presets), plugins, settings
```

## Layout & Typography Invariants

- Keep `TitleBar` (`header.rs`) and `status_bar.rs` fixed (`flex-shrink: 0`) outside each page's scroll container; only the active page body (`min_h_0().flex_1()`) scrolls.
- Use `v_virtual_list` for unbounded tables (`pages/calls/mod.rs`).
- Source all font sizes and radii from `theme.rs`.

## Validation

```bash
cargo fmt --all -- --check
cargo clippy --package cursor-byok-desktop --all-targets -- -D warnings
cargo test --package cursor-byok-desktop
```
