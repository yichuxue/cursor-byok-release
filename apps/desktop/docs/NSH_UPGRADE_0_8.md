# nsh 0.8.1 升级记录

状态：**已实施**（2026-12-07）。从 nsh 0.7.2（CLI + `nsh-*` crate）升到 **0.8.1**。
0.8.1 是 0.8.0 的修复版本：108 项性能与 bug 修复，没有新增公开 API，也没有相对 0.8.1 的破坏性变更；破坏性变更集中在 0.8.0，因此直接落到 0.8.1，不停在 0.8.0。

上游参照：[nsh v0.8.0](https://github.com/longbridge/nsh/releases/tag/v0.8.0)、[v0.8.1](https://github.com/longbridge/nsh/releases/tag/v0.8.1) 的发行说明与 `nsh-core` / `nsh-js` / `nsh-testing` 的 0.7.2 → 0.8.1 源码对照。

## 1. 版本钉：一处来源，四处一致

`nsh` 每次运行都会把 `.nsh/rust/` 里的 crate 改写成 CLI 自己的版本，所以 CLI、`Cargo.toml`、生成的 `.nsh/rust`、CI 必须是同一个版本，否则只有部分 runner 被重定向。

| 位置 | 0.7.2 | 0.8.1 | 原因 |
|---|---|---|---|
| `apps/desktop/Cargo.toml` 的 `nsh-core` / `nsh-base` | `"=0.7.2"` | `"=0.8.1"`（精确） | caret 语义会解析到 `0.8.x` 最新的传递依赖；精确钉后整棵 nsh 依赖树同版本 |
| `Cargo.lock` 的 `nsh-core` / `nsh-base` / `nsh-macros` | 0.7.2 | 0.8.1 | `cargo update -p nsh-core … --precise 0.8.1`；生成依赖同时带入 `bytemuck`、`skrifa` / `read-fonts` / `font-types`，移除 `ttf-parser` 与旧版 `windows-sys` |
| `.nsh/rust/Cargo.lock` 的全部 `nsh-*` | 0.7.2 | 0.8.1 | `nsh check` 重写生成 workspace；`.nsh/` 不提交 |
| `.nsh/rust/*/Cargo.toml` 的 `nsh-*` 依赖 | `=0.7.2` | `=0.8.1` | 同上 |
| `.github/actions/install-nsh/action.yml` `default` | 0.7.2 | 0.8.1 | CI 安装的 CLI |
| `ci.yml` / `release.yml` 的 `NSH_VERSION` | 0.7.2 | 0.8.1 | 同上 |
| 工作区 `rust-version` | 1.97 | 1.97 | 0.8.1 的 `rust-version` 仍是 1.97，MSRV 未变 |
| `.github/scripts/check-release.mjs` | 检查 `nsh-core = "=0.8.1"` 与 action / workflow 的版本 | 不变 | 原正则本来就接受 `=`；`node .github/scripts/check-release.mjs` 通过 |

### 1.1 macOS 的 CLI 更新路径

0.8.0 的发行说明记录了一个 0.7.x → 0.8.0 的安装 bug：`nsh update` 会把新版本装到 `~/nsh`，而不是原来的 `~/.nsh`，导致 PATH 上的 `nsh` 失效。本机实测确实如此：

```text
nsh update
✓ updated to nsh 0.8.1
# 之后 which nsh 找不到 nsh，~/nsh/bin/nsh --version = 0.8.1

mv ~/nsh ~/.nsh
nsh --version
# nsh 0.8.1 (98b97b1)
```

这不是应用代码问题，但升级步骤必须包含这一步；否则后续 `nsh check` / `nsh test` / `nsh package` 都会找不到 CLI。

## 2. 0.8.0 的破坏性变更与本应用

| 0.8.0 破坏性变更 | 本应用 | 结论 |
|---|---|---|
| `auth_session` / `open_auth_session` / `Command::AuthSession` 移到 `nsh-oauth2` | 全仓无引用 | 不受影响 |
| `SegmentedControl`、`Switch`、`DateTimePicker` 离开 `nsh/mobile` | 本应用使用 `src/ui/` 自绘控件，不依赖 `nsh/mobile` | 不受影响 |
| `Share` 移到 `nsh-extra` | 未使用 | 不受影响 |
| Rust 元素改名：`element::Stack` → `NavStack`，`Screen` → `NavPage`，`Modal` → `Dialog`；`ops::Dialog` → `AlertDialogRequest` | 只使用 `nsh_core::element::PropEnum` 与 `run_on_main_thread` | 不受影响 |
| 没有 `<Window>` 的应用在窗口关闭时退出，macOS 也一样，除非设置 `application.quitMode` | 主窗口 `closeOnPress: false`，`closePress` 只 `hide()`；托盘退出走 `{ role: "quit" }`，不真正关闭窗口 | 代码不变；关闭 / 最小化 / `reopen` / 静默启动回归测试全部通过 |
| `window.defaultVisible` 从窗口模型 v2（0.7）起被解析但无任何效果：宿主永不显示，窗口由 app 根 / `<Window>` 在首帧打开 | 0.7 已改为 `Cursor` 渲染期 `window.hide()`；本次删掉 `nsh.json` 与 `test-fixtures/nsh.json` 里的死键 | 配置与文档不再暗示它控制静默启动 |
| 构建检查更严格：未解析 import、无 assets 目录的 `assets!`、无 build path 的 UI set 会失败 | 不写 `assets!`，当前没有 Magpie 插件目录；`nsh check` / `nsh build` 通过 | 不受影响 |
| `WebSocket` 需要 `websocket` feature | 未使用原生全局 `WebSocket` | 不受影响 |
| Rust-only build 不再编译 `nsh-updater` | 打包 runner 仍带 updater，`nsh/updater` 正常 | 不受影响 |
| 桌面 alert 不再调暗窗口、打开时聚焦第一个控件 | 使用自绘 `src/ui/Dialog.tsx`，不是 NSH 的 `AlertDialog` | 不受影响 |

## 3. 唯一的代码改动：i18n 类型收紧

0.8.0 从 `locales/` 生成类型安全的 `translations.d.ts`，`t()` 的键从 `string` 收窄为 `keyof Translations`。两处依赖动态字符串的调用因此失败：

| 文件 | 0.7.2 | 0.8.1 | 原因 |
|---|---|---|---|
| `src/screens/Overview.tsx` | ``t(`overview.calendar.months.m${tick.monthIndex + 1}`)`` | `MONTH_KEYS[tick.monthIndex] ?? MONTH_KEYS[0]` | 模板字符串是 `string`，推断不出字面量键；改成 12 个字面量键的 `as const` 数组 |
| `src/ui/Record.tsx` | `Record<CallStatusView, string>` | `Record<CallStatusView, TranslationKey>` | `t(CALL_STATUS_LABEL[status])` 需要已知键；`TranslationKey` 来自 `nsh/i18n` |

不变量：**不把键强制断言成 `keyof Translations`，也不把 `t()` 的参数退回 `string`。** 这两处都保留类型检查，月份键与调用状态键都来自静态集合。

## 4. 验证

本机（macOS arm64，`nsh 0.8.1 (98b97b1)`，CLI 与 crate 同版本，Rust 1.100.0）：

- `nsh check` 退出码 0，无类型错误；只有既有的 `cargo::unused_dependencies` 警告（`nsh-base` 被生成的平台入口调用，不能删）
- `nsh test` 退出码 0：420 项，418 通过、2 跳过（`test-fixtures/Visual.test.tsx` 的明暗主题渲染，需真实渲染后端）。覆盖托盘关闭 / 最小化 / `Application.on("reopen")` / 静默启动 / Windows 与 Linux 关闭隐藏
- `nsh build` 退出码 0：443.7 KB js、1.8 MB bytecode、1 asset，无警告
- `cargo fmt --all -- --check` 通过
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` 通过；唯一的 manifest 警告是 `unused dependency nsh-base`，属于生成入口的已知假阳性
- `cargo test --workspace --all-targets` 全部通过（`nsh test` 的 Rust 部分为 348 项）
- `deslop-please --all-features` 输出 `deslop-please: ok`
- `node .github/scripts/check-release.mjs` 通过；`node --test .github/scripts/*.test.mjs` 20 项通过

## 5. 未处理

- 0.8.0 的新功能（DataTable/Editor/GPUView 等）本应用没有使用，不做迁移。
- `nsh check` 的 `unused dependency nsh-base` 是 cargo 对生成平台入口的静态判断，删掉会让 `nsh run` / `nsh package` 的生成入口无法调用 `nsh_base::registry()`；保留依赖与注释。
- `docs/NSH_UPGRADE_0_7.md` 里的 0.7.2 内容是历史事实，不改写。