# nsh 0.7.2 升级记录

状态：**已实施**（2026-11-27）。从 nsh 0.6.1（CLI + `nsh-*` crate）升到 **0.7.2**。
0.7.0 是窗口模型 v2 的大版本（606 个 PR），0.7.1 / 0.7.2 是其上的修复版本，因此直接落到 0.7.2，不停在 0.7.0。

上游参照：[nsh v0.7.0](https://github.com/longbridge/nsh/releases/tag/v0.7.0)、[v0.7.1](https://github.com/longbridge/nsh/releases/tag/v0.7.1)、[v0.7.2](https://github.com/longbridge/nsh/releases/tag/v0.7.2) 的发行说明与 `nsh-core` / `nsh-js` / `nsh-testing` 的 0.6.1 → 0.7.2 源码对照。

## 1. 版本钉：一处来源，三处一致

`nsh` 每次运行都会把 `.nsh/rust/` 里的 crate 改写成 CLI 自己的版本，所以 CLI、`Cargo.toml`、`Cargo.lock` 必须是同一个版本，否则只有部分 runner 被重定向。

| 位置 | 0.6.1 | 0.7.2 | 原因 |
|---|---|---|---|
| `apps/desktop/Cargo.toml` 的 6 个直接依赖 | `"0.6.1"`（caret） | `"=0.7.2"`（精确） | caret 语义会解析到 `0.7.x` 最新的传递依赖；`nsh check` 实测把 `nsh-i18n` / `nsh-macros` / `nsh-package` / `nsh-updater` 锁到 0.7.2，而 CLI 是 0.7.0。精确钉后整棵 nsh 依赖树同版本 |
| `Cargo.lock` 的全部 12 个 `nsh-*` | 0.6.1 | 0.7.2 | `cargo update -p nsh-core …`；传递依赖逐个 `--precise` |
| `.github/actions/install-nsh/action.yml` `default` | 0.6.1 | 0.7.2 | CI 安装的 CLI |
| `ci.yml` / `release.yml` 的 `NSH_VERSION` | 0.6.1 | 0.7.2 | 同上 |
| `check-release.mjs` 的 `nsh-core = "=?…"` 正则 | 已支持可选 `=` | 不变 | 原正则本来就接受 `=`，`node .github/scripts/check-release.mjs` 通过 |
| 工作区 `rust-version` | 1.97 | 1.97 | 0.7.2 的 `rust-version` 仍是 1.97，MSRV 未变 |

`hashes.json` 里 `0.6.1` 字样的文档（`PLUGIN_RUNTIME_VM.md`、`PLUGIN_UI_EXTENSIONS*.md`、`CURSOR_UI.md`、`BUILTIN_MAGPIE_PACKAGING.md`）是带日期的实测记录或当时依据的源码版本，属于历史事实，不改写。

## 2. 唯一的运行时破坏性变化：窗口模型 v2 与静默启动

### 2.1 变化

| | 0.6.1 | 0.7.2 |
|---|---|---|
| `nsh.json` `window.defaultVisible: false` | 主窗口启动时隐藏，直到 app `show()` / `focus()` | **被解析但无任何效果** |
| 主窗口何时出现 | 由 runner 按 `defaultVisible` 决定 | app 根的首帧 `OpenWindow` 即显示 |
| `MainWindowOptions::visible_at_launch()` | `default_visible != Some(false)` | 恒 `false`（宿主永不显示，不再是用户窗口） |
| headless 测试的主窗口初始态 | 按 `defaultVisible` 置为隐藏 | 总是隐藏，直到 app 发 `Show` / `Focus` |

证据（0.7.2 源码）：`nsh-core/src/desktop/window.rs` 的 `MainWindowOptions::default_visible` 文档“parsed for compatibility and has no effect in window model v2”；`nsh-js/src/window.rs` 的 `finish_implicit` 对 plain root 的隐式 `main` 窗口无条件发 `OpenWindow`。

本应用是托盘应用：**静默启动 = 启动时只有托盘图标、没有窗口**，原本完全依赖 `defaultVisible: false`。升级后不改代码，静默启动会直接弹出主窗口。

### 2.2 改动

`src/screens/Cursor.tsx`，`Cursor` 组件渲染期内同步调用：

```tsx
if (platform.desktop && props.silentStart) window.hide();
```

为什么必须在渲染期同步调用：`nsh-js` 的 `WindowRef.hide()` 在隐式首窗口尚未打开时，把请求暂存进 `pending.requests`，`finish_implicit` 在 `OpenWindow` 之后立刻下发。所以窗口不会先显示再隐藏，没有闪现。

同一段里的 Dock 图标联动 effect 原本靠“普通启动初始隐藏、mount 后 `focus()` 才显示”来跳过首次状态报告（`wasOpen === undefined` 分支）。在窗口模型 v2 下，`open_window()` 在等待首帧（`first_frame`）期间仍会先报告一次 `visible: false` 的初始 `WindowState`，若把 `wasOpen` 直接设成 `!silentStart`，普通启动会在首帧前误发一次 `window:closed`。因此保留 `wasOpen = silentStart ? false : undefined`，并在 `!open && !silentStart` 且 `wasOpen === undefined` 时等待首次显示后再开始追踪开闭切换：

| 启动方式 | `wasOpen` 初值 | 首帧前初始状态 | 是否同步 Dock | 之后 |
|---|---|---|---|---|
| 普通启动 | `undefined` | `visible: false`（跳过）→ `visible: true`（置 `wasOpen = true`） | 否 | 关闭 → `closed`，托盘 / Dock `reopen` → `open` |
| 静默启动 | `false` | `visible: false` | 否（与初值相同） | 托盘 / Dock `reopen` → `open` |

同时，0.7 窗口模型 v2 中 `nsh-platform-macos` 的 `applicationShouldHandleReopen:hasVisibleWindows:` 不再自动取消最小化或显示主窗口，而是只向根派发 `WindowEvent::Reopen`（对应 TSX 的 `Application.on("reopen")`）。`Cursor.tsx` 需显式注册 `Application.on("reopen", reopen)`（开发模式注册 `() => window.focus()`），使点击 Dock 栏图标与托盘点击、Windows/Linux 二次启动共用同一重开路径；`reopen()` 在调用 `setPresence(true)` 时先更新 `wasOpen = true`，避免随后的 `window.state()` `effect` 重复触发 `window:open`。

`App.tsx` 先在 macOS 非开发模式下 `await desktop.restore()`，再在 `!silentStart` 时调用 `mainWindow?.focus()`，确保静默启动在主窗口尝试聚焦之前已完成 `Accessory` 策略同步。

### 2.3 必须保持的不变量

- **静默启动时首帧之前窗口已隐藏**，不能先显示再隐藏。靠渲染期同步 `hide()`；改成 `effect` / `setTimeout` 里调用会闪窗。
- **`wasOpen` 初值必须与启动方式一致**，否则首次状态报告会多发一次 `window:open` / `window:closed`，macOS 的 Dock 图标状态与窗口不同步。

## 3. 核对过、不受影响的 0.7 破坏性变化

| 0.7 变化 | 本应用 | 结论 |
|---|---|---|
| `<Window>` / `Window.open` 的窗口不再随主窗口关闭；Rust desktop root 必须声明 `window()` | 本应用是 TSX 根（`mount(() => <Cursor/>)`），plain root 仍得到隐式 `main` 窗口；只用一个窗口 | 不受影响 |
| `applicationShouldHandleReopen` 不再自动显示主窗口（只触发 `Application.on("reopen")`） | `Cursor.tsx` 仅绑了 `Tray.set` 未订阅 `Application.on("reopen")`，导致 0.7.2 后点击 Dock 图标无响应 | **已修**，见 §2.2 |
| `application.quitMode` 默认 `platform`（macOS 关最后一个窗口继续运行，Win/Linux 退出） | 本应用 `closeOnPress: false` + `closePress → hide()`，从不真正关闭窗口；托盘菜单用 `{ role: "quit" }` | 不受影响 |
| `Speech` 移到 `nsh-extra` | 未使用 | 不受影响 |
| `Clipboard.writeText` / `write` 用返回值报告结果：`"written" \| "failed" \| "requested"`，不再静默 | 三处复制（CA 命令、数据目录路径、调用详情）都只 `await` 后无条件显示“已复制” | **已修**，见 §3.1 |
| `checkForUpdate` 在 `updater` feature 关闭但配置了更新时 reject | `nsh.json` 配了 `updater.github`，打包 runner 自带 `updater`；`src/screens/updates.ts` 已有 `catch` | 不受影响，`updates.test.ts` 通过 |
| 公开结构体新增字段（`AppOptions`、`EngineConfig`、`Bundle`、`Policy`、`Limits`…） | `view_host/*.rs` 的字面量都以 `..<Type>::default()` 收尾（如 `..AppOptions::default()`），新增字段自动取默认值 | 编译通过，未改 |
| 马克·点击不再把键盘焦点移到被按控件 | 自绘 `Button` / `Switch`，不依赖点击获得焦点 | 未发现受影响的测试 |
| `nsh check` 要求目录有 `tsconfig.json` | `plugins/build-in/magpie/ui/` 没有（宿主 `apps/desktop/` 有） | 见 §5 |

### 3.1 剪贴板写入结果

0.7.2 的 `Clipboard.writeText(text): Promise<ClipboardWrite>`，`ClipboardWrite = "written" | "failed" | "requested"`：`"written"` 是系统剪贴板接受了，`"failed"` 是它拒绝了，`"requested"` 是平台不回传结果（iOS、Android、Linux、终端）。

本应用三处复制原本是 `await Clipboard.writeText(x); copied.set(true);`，只靠 `catch` 处理失败。写入被拒绝时 0.7 不 reject，界面照样显示“已复制”，剪贴板里却没有内容。0.6.1 下同样如此，只是 0.7 之前没有结果可接。

改动：`src/ui/Record.tsx` 新增 `copyText(text)`，三处复制都改走它。

```ts
if ((await Clipboard.writeText(text)) === "failed") {
  throw new Error(t("common.clipboardRefused"));
}
```

- **只把 `"failed"` 当失败。** 不能把“非 `written`”当失败：Linux 每次都返回 `"requested"`，那样 Linux 上复制永远报错。
- 抛错而不是返回布尔值，是为了接上三处已有的 `catch`：`Cursor.tsx` 显示 `takeover.error.copy`（`复制失败：%{message}`），`SystemSettings.tsx` 把 message 写进 `error`，`Record.tsx` 的 `CodeBlock` 把 `copied` 置回 `false`。文案 `common.clipboardRefused` 只放 `locales/`。

测试 `剪贴板拒绝写入时报告失败，平台不回传结果时仍视为已复制` 覆盖 `"failed"` 与 `"requested"` 两个分支；去掉 `copyText` 的判断后该测试失败。

不变量：**`"requested"` 必须算成功**，否则 Linux 上复制功能整体报错。

## 4. 构建守卫：内置 Magpie 缺 UI bundle 时明确失败

`apps/desktop/plugin_compile.rs` 的 `build_bundled_magpie` 在写 `hashes.json` 之前，校验 `plugin.json` 声明的 `entry` 与 `ui.entry` 都在包里；缺了就返回错误，给出重建命令。

为什么：`plugins/build-in/magpie/ui/bundle.js` 是 `nsh build --release` 的产物，不在 git 里。它缺失时 `build.rs` 原本不报错，而是产出一个违反自身清单（`ui.entry: "ui/bundle.js"`）的包，并把 `hashes.json` 里两个版本的 `ui/bundle.js` 条目抹掉。结果是 `cargo test` 约 20 个测试连带失败，错误信息是 `plugin ui.entry 'ui/bundle.js' not found in archive`，指向安装流程而不是真正的原因。

守卫不改变打包内容，只把“悄悄产出坏包”变成“构建失败并说明原因”。校验放在写 `hashes.json` 之前，失败时哈希表保持原样。

这不是 nsh 升级引入的问题，0.6.1 下同样存在；升级过程中它让 `nsh test` 看起来失败了 22 个，所以一并修掉。

## 5. Magpie UI 在 0.7.2 下的产物

`plugins/build-in/magpie/ui/` 用 0.7.2 的 CLI 构建：

- `nsh build --release` → `bundle.js` 4251 B，SHA-256 `7d0951c1…f13121`，与 `BUILTIN_MAGPIE_PACKAGING.md` 记录的 0.6.1 release 构建结果**逐字节一致**。UI bundle 与 nsh 版本解耦，升级不需要重新生成已发布的 bundle。

`nsh check` 在该目录报 `has no tsconfig.json`（0.7 新增要求，0.6.1 没有）。Magpie UI 目前只走 `nsh build`，`build` 不做类型检查，所以未处理；给 Magpie UI 补类型检查属于 `BUILTIN_MAGPIE_PACKAGING.md` 的范围。

## 6. 验证

本机（macOS arm64，`nsh 0.7.2 (0c29b5e)`，CLI 与 crate 同版本）：

- `nsh check` 退出码 0，无类型错误。编译阶段有 2 条 `dead_code` warning（`src/plugins/view_host/mod.rs` 的 `MAX_HOST_PAYLOAD_BYTES`、`payload_exceeds_limit`）：`view_host/bridge.rs` 另有一份同名函数，`mod.rs` 这份在 `nsh check` 的编译配置下没有调用方。这是分支既有问题，不是升级引入的；`cargo clippy … -D warnings` 的特性组合下不触发。
- `nsh build` 退出码 0，无 warning，`nsh.json` 无未知 key 告警
- `nsh test` 退出码 0：301 项，300 通过、1 跳过（`Visual.test.tsx` 的明暗主题渲染，需真实渲染后端）。通过项按文件：Rust 264（`src/lib.rs` 260、`tests/plugin_compile.rs` 4），TS 36（`App.test.tsx` 30、`updates` 4、`record` 1、`callSync` 1）
- `cargo fmt --all -- --check`、`cargo clippy --locked --workspace --all-targets --all-features -- -D warnings`、`deslop-please --all-features` 全绿
- `cargo test --locked --workspace --all-targets` 全部通过
- `node .github/scripts/check-release.mjs`、`node --test .github/scripts/*.test.mjs`（8 项）通过

## 7. 已知问题（未在本次处理）

| 问题 | 后果 | 归属 |
|---|---|---|
| `plugins/build-in/magpie/ui/bundle.js` 是未跟踪的构建产物，CI 没有构建它的步骤 | **干净检出下构建失败**（§4 的守卫）。升级前是悄悄产出坏包并让约 20 个测试连带失败，现在错误信息指明了重建命令，但 CI 仍然红 | 需要决定：bundle 入库 / CI 加构建步骤 / `BUILTIN_MAGPIE_PACKAGING.md` 的方案 A。本机验证用的是 `nsh build --release` 的产物（见 §5） |
| `build.rs` 在构建成功时也会回写 `plugins/build-in/magpie/hashes.json`（`ui/bundle.js` 的 dev 哈希被换成 release 哈希） | 每次跑 `nsh check` / `build` / `test`、`cargo clippy` / `test` 都把源树弄脏 | `BUILTIN_MAGPIE_PACKAGING.md`（方案 A，未实施） |
| `nsh check` 要求目录有 `tsconfig.json`，`plugins/build-in/magpie/ui/` 没有 | 该目录下 `nsh check` 报错 | Magpie UI 只走 `nsh build`，见 §5 |

## 8. 插件 View 在 0.7 窗口模型下另开窗口（已移除）

> **更新（2026-11-28）**：按 [PLUGIN_DECLARATIVE_UI.md](PLUGIN_DECLARATIVE_UI.md) 迁移至声明式 UI 后，不再启动子 `AppView`；`vendor/nsh/`、根 `Cargo.toml` 的 `[patch.crates-io]`、`apps/desktop/.cargo/config.toml`、`plugin-nsh-view` 及 `nsh-engine` / `nsh-platform-*` 依赖均已彻底移除，桌面端回归纯上游 NSH 0.7.2。

<details>
<summary>原 0.7.2 临时 vendor 方案记录（历史存档）</summary>

0.7 的 `mount()` 对桌面 plain root 无条件发隐式 `OpenWindow`。GPUI 的 `AppView` 用 `AppOptions::inline_root` + `nsh_engine::with_inline_root` 把根画进宿主 surface；macOS / Linux / Windows 的 `AppView::load` 把 `EngineConfig.context` 写死成默认值，所以嵌入式插件 View 会弹出带交通灯的独立窗口。

处理：vendor 三端 0.7.2 平台 crate（`vendor/nsh/`），补上与 GPUI 相同的 `inline_root`；`plugin-nsh-view` 创建子 `AppView` 时打开它。standalone `run_app` 仍清掉该标志。根 `Cargo.toml` 的 `[patch.crates-io]` 覆盖本仓库 workspace；`nsh run` / `nsh package` 生成的 `.nsh/rust` 是独立 workspace，靠 `apps/desktop/.cargo/config.toml` 的 `paths` 覆盖（放在应用目录，避免根 workspace 吃到 `[paths]`）。

证据：`plugin_inline_root_keeps_plain_mount_inside_the_host_surface` 断言 `OpenWindow` 为 0；对照项 `desktop_plain_mount_opens_an_implicit_window_without_inline_root` 为 1。

</details>

