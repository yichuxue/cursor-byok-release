# Cursor BYOK desktop app

An NSH mixed application in the root Cargo workspace: `App.tsx` is the TSX entry, and this directory is the Rust crate (`nsh-app-cursor-byok`, configured via `"rust": "."` in `nsh.json`) behind `cursor-byok/native`. The crate owns the loopback proxy, local CA, `RunInference` local loop, Agents Window `daemon.cjs` hook, Remote-SSH manager, custom providers, encrypted configuration backups, and SQLite call log; the TSX screens mirror and control that state.

```sh
nsh run                      # run this machine's desktop window (~/.cursor-byok-dev)
nsh check                    # cargo check of the crate, then TSX type checking
nsh test                     # crate tests, then *.test.tsx headless UI tests
nsh build                    # compile the NSH bundle
nsh package --target macos   # or windows / linux
```

From the repository root, prefer `make dev-desktop` and `make check` so the pinned NSH version and workspace checks run together. See the repository [README](../../README.md) for product usage, [RELEASING.md](../../RELEASING.md) for signed macOS/Windows packaging, and `docs/` for architecture and parity notes.

`nsh check` regenerates `.nsh/types/cursor-byok/native.d.ts` from `src/lib.rs`; that file is generated and gitignored. NSH's declarations and guides come from the `nsh` CLI (`0.9.0`); `nsh-core` and `nsh-base` in `Cargo.toml` are pinned to that exact version.
