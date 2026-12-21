# Cursor / Grok Build 沙盒与 `mbx` 编译缓存配置

在 macOS 上使用 Cursor / Grok Build 的 Agent 沙盒（Seatbelt）配合 [`mbx`](https://github.com/jdx/mr-boxington) 构建 Rust 工作区时，默认会遇到两个问题：

1. **沙盒禁止写入 `mbx` 缓存目录**：`mbx doctor` 报 `FAIL cache ~/Library/Caches/mbx is not writable`。
2. **沙盒注入内盘 `CARGO_TARGET_DIR`**：Cursor 会将 `CARGO_TARGET_DIR` 指向 `$TMPDIR/cursor-sandbox-cache/.../cargo-target`。
   - 一旦环境变量显式指定了 `CARGO_TARGET_DIR`，`mbx` 不会再自动 relocation 到工作区原本的 managed `target/`。
   - 若你的家目录与 `mbx` 缓存位于外置 APFS 卷，而系统 `$TMPDIR`（`/var/folders/...`）在内置卷，跨卷 APFS `clonefile` / hardlink 会失效，`mbx doctor` 会报 `cannot clone or link; every restored byte is copied`，命中缓存也退化为整份拷贝。

> 实测：在 `.cursor/sandbox.json` 中设置 `"enableSharedBuildCache": false` 并不能阻止 Cursor 向沙盒注入 `CARGO_TARGET_DIR`。

---

## `mbx` 的两层缓存

| 层 | 默认路径（macOS） | 作用 |
|---|---|---|
| Action store | `~/Library/Caches/mbx/actions` | 跨工作区、跨 checkout 共享的 rustc / cc 编译产物缓存 |
| Managed `target/` | `~/Library/Caches/mbx/targets/v1/...` | 工作区 `target` symlink 指向的托管构建目录与增量状态 |

---

## 方案一：复用 Action store + 同卷硬链/克隆（与本机终端不抢锁）

适合希望 Agent 沙盒与本机终端各自维护独立 `cargo-target`、互不抢 Cargo 目录锁，同时以零拷贝方式命中 `mbx` action store 的场景。

1. **在本地创建 `.cursor/sandbox.json`**（并加入 `.git/info/exclude`，不要提交包含本机绝对路径的文件）：

   ```json
   {
     "additionalReadwritePaths": [
       "/path/to/your/cursor-tmp",
       "/path/to/your/mbx/cache"
     ]
   }
   ```

   - macOS 下 `mbx` 缓存通常为 `~/Library/Caches/mbx`；若家目录在外置卷，填真实绝对路径（如 `/Volumes/<vol>/Users/<user>/Library/Caches/mbx`）。
   - `cursor-tmp` 需与 `mbx` 缓存在**同一 APFS 卷**，但不要放进 `Library/Caches/mbx` 目录内部。

2. **将 Cursor / Grok Build 进程的 `TMPDIR` 迁到同一卷**：

   ```bash
   mkdir -p /path/to/your/cursor-tmp
   TMPDIR=/path/to/your/cursor-tmp open -a "Cursor"
   ```

   如需从 Dock / Spotlight 启动也生效，可在当前登录会话执行 `launchctl setenv TMPDIR /path/to/your/cursor-tmp`（注意它会影响之后新启动的所有 GUI 应用）。

---

## 方案二：直接复用现有的 Managed `target/`

适合希望沙盒直接共用工作区 `target` symlink 指向的 managed `target/`（不需要改 `TMPDIR`）：

1. 在本地 `.cursor/sandbox.json` 中放行 `mbx` 缓存目录（并加入 `.git/info/exclude`）：

   ```json
   {
     "additionalReadwritePaths": [
       "/path/to/your/mbx/cache"
     ]
   }
   ```

2. 清除沙盒注入的 `CARGO_TARGET_DIR`：
   - 单次命令：`env -u CARGO_TARGET_DIR cargo check --workspace`
   - Agent 的 zsh **会**加载 `~/.zshenv`，但随后会 `eval` 上一轮 snapshot，把注入的 `CARGO_TARGET_DIR` 灌回来。因此除了在 `~/.zshenv` 里按前缀 `unset`，还要在 Agent 里用 `TRAPDEBUG` 在每条命令前再清一次（只匹配 `*/cursor-sandbox-cache/*`，不影响你自己设的 `CARGO_TARGET_DIR`）。用 `${CARGO_TARGET_DIR:-}`，避免 Agent dump 开着 `set -u` 时报 `parameter not set`：

     ```zsh
     if [[ "${CARGO_TARGET_DIR:-}" == */cursor-sandbox-cache/* ]]; then
       unset CARGO_TARGET_DIR
     fi
     if [[ -n "${CURSOR_AGENT:-}" || -n "${CURSOR_SANDBOX:-}" ]]; then
       TRAPDEBUG() {
         if [[ "${CARGO_TARGET_DIR:-}" == */cursor-sandbox-cache/* ]]; then
           unset CARGO_TARGET_DIR
         fi
         return 0
       }
     fi
     ```

> 开启 `mbx` 默认的 `target.lanes = true` 时，`cargo check` / `cargo clippy` 会走独立 lane，可与 `cargo build` / `cargo test` 并发；同类重构建同时运行仍会等待 Cargo 锁。

---

## 验证

在 Cursor / Grok Build Agent 沙盒终端中运行：

```bash
env | grep CARGO_TARGET_DIR
mbx doctor
```

确认：

- `cache` 为 `ok ... is writable`
- `restore` 为 `ok ... cloning is supported`（不再出现 `cannot clone or link; every restored byte is copied`）
