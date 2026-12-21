# nsh 0.9.0 升级记录

状态：**已实施**（2026-12-11）。从 nsh 0.8.1（CLI + `nsh-*` crate）升到 **0.9.0**。

0.9.0 是自 v0.8.0 起 **883 个 PR** 的版本，主题是“Rust 与 TSX 共用一套 API”和“真实体量下的性能与体积”。破坏性变更集中在 Rust 侧的改名与若干被删除的弃用别名；本应用只用 `nsh_core::element::PropEnum` / `run_on_main_thread` / `font_family` 与 `prelude`，**本次升级不需要改任何 Rust 或 TSX 业务代码**。

上游参照：[nsh v0.9.0](https://github.com/longbridge/nsh/releases/tag/v0.9.0) 的发行说明与 `nsh-core` / `nsh-base` / `nsh-macros` 的 0.8.1 → 0.9.0 源码对照。

## 1. 版本钉：一处来源，四处一致

`nsh` 每次运行都会把 `.nsh/rust/` 里的 crate 改写成 CLI 自己的版本，所以 CLI、`Cargo.toml`、生成的 `.nsh/rust`、CI 必须是同一个版本，否则只有部分 runner 被重定向。

| 位置 | 0.8.1 | 0.9.0 | 原因 |
|---|---|---|---|
| `apps/desktop/Cargo.toml` 的 `nsh-core` / `nsh-base` | `"=0.8.1"` | `"=0.9.0"`（精确） | 精确钉住，整棵 nsh 依赖树同版本 |
| `Cargo.lock` 的 `nsh-core` / `nsh-base` / `nsh-macros` | 0.8.1 | 0.9.0 | `cargo update -p nsh-core -p nsh-base -p nsh-macros`；`nsh-base` 新增 `regex-cursor`、`regex-syntax`（streaming Markdown 与 RichEditor 的增量解析），`nsh-core` 去掉 `slab` |
| `.nsh/rust/Cargo.lock` 的全部 `nsh-*` | 0.8.1 | 0.9.0 | `nsh check` 按 CLI 版本重写生成 workspace；`.nsh/` 不提交 |
| `.github/actions/install-nsh/action.yml` `default` | 0.8.1 | 0.9.0 | CI 安装的 CLI |
| `ci.yml` / `release.yml` 的 `NSH_VERSION` | 0.8.1 | 0.9.0 | 同上；缓存 key 里带 `NSH_VERSION`，自动失效 |
| 工作区 `rust-version` | 1.97 | 1.97 | 0.9.0 五个 crate 的 `rust-version` 仍是 1.97，MSRV 未变（本机与 CI 仍跑 1.100.0） |
| `.github/scripts/check-release.mjs` | 校验 `nsh-core` 与 action / workflow 三方一致 | 不变 | 正则本来就接受 `=`；`node .github/scripts/check-release.mjs` 通过 |
| `README.md` / `README-CN.md` / `apps/desktop/README.md` / `docs/GITHUB_CI.md` | 0.8.1 | 0.9.0 | 文案跟随 CLI 版本 |
| `App.test.tsx` 的 `shellInfo` mock | `nshVersion: "0.8.1"` | `"0.9.0"` | 三处 `shellInfo` fixture 与真实运行的版本一致 |

### 1.1 CLI 的升级路径变了

0.9 交换了 `nsh update` 与 `nsh upgrade` 的职责：

| 0.8 | 0.9 |
|---|---|
| `nsh update` 升级 NSH 自己 | `nsh upgrade [stable\|nightly]` 升级 NSH 自己 |
| 无 | `nsh update [NAME]…` 升级 `nsh.lock` 里的 nshm（同 `cargo update`） |

因此从 0.8.x 升 0.9.0 必须**最后一次**用旧语义的 `nsh update`：

```text
nsh update
✓ updated to nsh 0.9.0 (24aaed6)
which nsh        # 仍是 ~/.local/bin/nsh -> ~/.nsh/bin/nsh
nsh --version    # nsh 0.9.0 (24aaed6)
```

0.7 → 0.8 时 `nsh update` 把新版本装到 `~/nsh`（见 `NSH_UPGRADE_0_8.md` §1.1）；0.9.0 这次装回 `~/.nsh`，软链不变，不需要再 `mv`。之后的升级用 `nsh upgrade`。

## 2. 0.9.0 的破坏性变更与本应用

| 0.9.0 破坏性变更 | 本应用 | 结论 |
|---|---|---|
| Rust 侧剪贴板改名：`set_clipboard` / `clipboard_string` / `clipboard_has_string` → `set_clipboard_text` / `clipboard_text` / `clipboard_has_text`，`ModuleContext::set_clipboard` 同步 | 剪贴板走 TSX 的 `nsh` API（`setClipboardText` 等），Rust 侧无调用 | 不受影响 |
| `VirtualList` / `virtual_list()` → `List` / `list()` | Rust 侧只导出 `#[class]` / `#[module]` / `#[component]`，不自绘列表；TSX 侧 0.8 起就叫 `List`（`src/screens/Calls.tsx`） | 不受影响 |
| 弃用的 `Stack` / `Screen` / `Modal` 别名删除，只用 `NavStack` / `NavPage` / `Dialog` | Rust 元素只用到 `PropEnum`、`run_on_main_thread`、`font_family` | 不受影响 |
| `If::new` / `Each::new` → `when` / `each`；`nsh_testing::MobilePlatform` → `Platform` | 无引用；测试用 `nsh/test` 的 TSX 驱动 | 不受影响 |
| `MainWindowOptions::default_visible` 删除，`nsh.json` 的 `window.defaultVisible` 被忽略并告警 | 0.8 已删掉该键；静默启动由 `desktop.json` + `Cursor` 渲染期 `window.hide()` 控制 | 配置无需再改；`nsh check` 没有该告警 |
| RichEditor `listMarker` part → `bulletMarker` / `orderedMarker` | 不用 RichEditor | 不受影响 |
| GPUI 的 `open_app_window` 改为 async | 不用 GPUI 嵌入 | 不受影响 |
| TSX 应用“大多无需改动”，需自查 RichEditor、`ios:` 前缀、更严格的检查 | `nsh check` 重跑后类型检查为零错误，无需改写 | 不受影响 |

不变量：**不保留 0.8 的别名。** 后续若用到这些 API 一律按 0.9 的名字写。

## 3. 技能同步

`.agents/skills/nsh` 与 `.agents/skills/nsh-design-guides` 按 [nsh-upgrade](../../.agents/skills/nsh-upgrade/SKILL.md) 从 tag `v0.9.0` 整体替换（`rsync --delete`，`diff -rq` 为空）。相对 0.8.1 的实质变化：

| 主题 | 变化 |
|---|---|
| Rust 命名 | 参考文档里的 `virtual_list` / `Screen` 全部改为 `list` / `NavPage`，与 crate 改名同步 |
| 新 API | `nsh_core::data_dir()` / `cache_dir()`（本应用自带 `~/.cursor-byok-next`，不用） |
| 混合应用 | `AnimatedValue` ↔ `AnimatedRef` 的高频数值桥（本应用没有逐帧 Rust 动画） |
| 设计准则 | 新增“桌面应用要有完整应用菜单”一条：macOS 用 `Menu.setApplicationMenu`，命令与 `keymap` 同源 |
| 流程 | 新增“NSH 本身有 bug 时上游修复并提 PR”的约定 |

## 4. 验证

本机（macOS arm64，`nsh 0.9.0 (24aaed6)`，CLI 与 crate 同版本，Rust 1.100.0）：

- `nsh check` 退出码 0，无类型错误；唯一的告警是既有的 `unused dependency nsh-base`（生成的平台入口调用 `nsh_base::registry()`，不能删）
- `nsh test` 退出码 0：535 项，529 通过、6 跳过（`test-fixtures/Visual.test.tsx` 的明暗主题渲染，需真实渲染后端）
- `nsh build` 退出码 0：632.0 KB js、2.5 MB bytecode、1 asset
- `nsh package --target macos` 退出码 0：release runner 重建 6m8s，产出 `Cursor-BYOK-Next-0.1.3-macos-aarch64.tar.gz` 与 `.app`
- `cargo fmt --all -- --check` 通过
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` 通过（同上唯一 manifest 告警）
- `cargo test --workspace --all-targets --exclude nsh-app-cursor-byok-next` 通过：69 项（`cursor-capture` 30、`cursor-protocol-extractor` 39）
- `deslop-please --all-features` 输出 `deslop-please: ok`
- `node .github/scripts/check-release.mjs` 通过；`node --test .github/scripts/*.test.mjs` 25 项通过

本机注意：`providers::local_magpie::tests::watcher_updates_in_memory_models_on_atomic_rename_without_persisting_them` 在沙箱里跑会超时（fsevents 被拦），在正常 shell 里 0.8 秒通过；与 0.9 无关，CI 不受影响。

## 5. 未处理

- **应用菜单**：0.9 的设计准则要求桌面应用用 `Menu.setApplicationMenu` 给出完整菜单（App / File / Edit / View / Window / Help），命令与 `keymap` 同源。本应用目前没有应用菜单，也没有 `keymap` 快捷键，这是一次独立的界面改动（菜单模型 + 每项的命令与状态），不与版本升级混在一起。
- `data_dir()` / `cache_dir()` 不用：本应用的数据目录由 `harness.json` 与 `src/harness/storage.rs` 自己管（`~/.cursor-byok-next`），换成 NSH 的目录会让已有的 CA / `providers.json` / `calls.db` 迁移一次，没有收益。
- 0.9 的性能与体积改动（`ReadonlyListSource`、`MarkdownStream`、容器查询、`keymap` 等）都是新能力，本应用没有对应的界面需求，不迁移。
- `docs/NSH_UPGRADE_0_7.md` / `NSH_UPGRADE_0_8.md` 里的旧版本内容是历史事实，不改写。