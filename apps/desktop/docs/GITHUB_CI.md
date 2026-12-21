# 移植记录：GitHub 配置与发布线

上游实现：`cursor-byok/.github/`（`workflows/ci.yml`、`workflows/release.yml`、`scripts/*.mjs`、`dependabot.yml`、`CODEOWNERS`、`ISSUE_TEMPLATE/`、`pull_request_template.md`、`release-notes/`）+ 上游仓库根的 `LICENSE`、`THIRD-PARTY-LICENSES.md`、`SECURITY.md`。
本移植：本仓库的 `.github/`、同三个根文件，以及 `apps/desktop/src/screens/updates.ts` 的应用内更新检查。

范围：**把上游的检查与发布流水线换成 nsh 的打包模型**。上游发 Tauri 应用（npm + tauri-action + updater-json），本仓库发 NSH 应用（`nsh check/test/build/package` + `nsh update-manifest`），因此 workflow 的每一步都要重写，脚本与模板只迁移规则。

## 目录映射

```text
cursor-byok/.github/                          cursor-byok-nsh/.github/
├── workflows/ci.yml            127  4 个 job   workflows/ci.yml       仓库检查 / 三平台 Rust / 按范围打包
├── workflows/release.yml       355  Tauri     workflows/release.yml  5 平台并行 nsh package + 复用 CI 产物 + 签名清单
├── scripts/check-release.mjs    55             scripts/check-release.mjs  应用版本、NSH 与 Rust 工具链对齐
├── scripts/*.test.mjs           41             scripts/check-updater-manifest.test.mjs 168  manifest 校验规则
│                                               scripts/clean-nsh-target.test.mjs      97  apps/desktop/target 缓存裁剪测试
├── scripts/generate-portable-update.mjs   71   ─   Windows 便携包，nsh 没有对应概念
├── scripts/normalize-tauri-update.mjs    107   ─   Tauri latest.json 的 API URL 改写，nsh 自己写
├── dependabot.yml               75             dependabot.yml   77  github-actions + cargo 两组（无 npm）
├── CODEOWNERS                    1             CODEOWNERS        1  换 owner
├── ISSUE_TEMPLATE/*             30             ISSUE_TEMPLATE/* 28  文案改名 + 安全链接
├── pull_request_template.md      6             pull_request_template.md 11
└── release-notes/1.0.1、1.1.0      ─            release-notes/0.0.1.md 23  本仓库首个版本

新增（上游没有的对应物）：
  .github/actions/package-desktop/action.yml       共用桌面打包 composite action（缓存 + 裁剪 + 校验）
  .github/scripts/ci-plan.mjs                      按变更分级，生成构建矩阵、平台列表和下载链接
  .github/scripts/find-ci.mjs                      核对 main 运行、任务结论和未过期的正式归档
  .github/scripts/ci-plan.test.mjs                 分级、矩阵和发布复用回归测试
  .github/scripts/clean-nsh-target.mjs        104  保存 cache 前裁剪 apps/desktop/target 中的自研 crate 与产物
  .github/scripts/check-updater-manifest.mjs  132  清单 ↔ 归档 的一致性（上游由 Tauri 保证）
  .github/scripts/local-release-probe.sh       54  本机跑 finalize 的清单半步

应用侧（上游是 Tauri updater 命令 + `shared/store/updateStore.ts`）：
  apps/desktop/src/screens/updates.ts         更新状态镜像 + 检查/下载，`nsh/updater`；发现新版本打开 changelog dialog
  apps/desktop/src/screens/UpdateDialog.tsx   更新说明弹窗（Markdown notes + 稍后 / 重启以更新）
  apps/desktop/src/ui/Markdown.tsx            `nsh/base` TextView 的应用层样式
  apps/desktop/src/screens/updates.test.ts    状态 + dialog 开关 + notes 去标记
  apps/desktop/src/screens/SystemSettings.tsx  “更新”卡片：检查 / 安装 / 查看更新内容
```

行数为 `wc -l` 实测（`@` 号省略），含注释与空行。

根文件：

```text
cursor-byok/                    cursor-byok-nsh/
├── LICENSE            21 MIT     LICENSE             20 MIT（版权行改为 sandogeek）
├── THIRD-PARTY-LICENSES.md 29    THIRD-PARTY-LICENSES.md 33（保留 leehainuo + leookun 两条 MIT）
└── SECURITY.md        13         SECURITY.md         17（改为本仓库实际能力：CA、代理、密钥、签名清单）
```

## 主路径

`ci-plan.mjs` 比较 PR 合并结果与 base SHA，或 main push 前后的两个 SHA。按整次推送判断，重命名同时检查旧路径与新路径。只在 `repository` 取完整历史。范围如下：

- `docs`：仅根目录、`docs/`、`apps/desktop/docs/`、`.github/release-notes/` 中的 Markdown。保留仓库检查，不编译。
- `smoke`：普通代码变更。三端检查、Linux 测试及 Linux x86_64 试打包；仅这条路径覆盖 `CARGO_PROFILE_RUNNER_LTO=off` 和 `CARGO_PROFILE_RUNNER_CODEGEN_UNITS=16`。缓存使用 `nsh-smoke-v1-*`，不上传发布产物。
- `full`：`apps/desktop/nsh.json`（含版本变更）、Cargo 清单与锁文件、`build.rs`、Rust 工具链、根 `.cargo/` 或 `.github/{actions,workflows,scripts}/` 变化，或无法确定差异、手动运行 CI。额外跑 actionlint 和五平台正式打包；仅 `main` 上传可复用产物。版本提交后如果又修改了代码，可以在 `main` 手动运行 CI 预制最终 SHA 的包。
- `checks`：Release 显式传入 `skip_package: true`，强制执行仓库检查和三平台检查、Linux 测试，不依据调用方事件类型决定是否打包。

```text
push / PR / workflow_dispatch
└── ci.yml
    ├── repository（ubuntu，5 min → 10 min）
    │   ├── node .github/scripts/check-release.mjs
    │   │   ├── nsh.json version 是稳定 SemVer，build 是正整数
    │   │   ├── .github/release-notes/<version>.md 存在且首行是 "# Cursor-BYOK-Next v<version>"
    │   │   ├── nsh.json name / id 固定；updater.github / updater.publicKey 形状正确
    │   │   ├── nsh.json、apps/desktop/Cargo.toml 与 Cargo.lock 的桌面版本相同
    │   │   ├── nsh-core、nsh-base、rust-toolchain.toml 与两个 workflow 对应版本一致
    │   │   └── protocols/cursor/{agent_v1,aiserver_v1}.proto 非空
    │   ├── npm ci、图标校验和测试、node --test .github/scripts/*.test.mjs
    │   └── ci-plan.mjs → scope、package_matrix（full 另跑 actionlint）
    ├── rust（非 docs；ubuntu-24.04 / macos-15 / windows-latest，45 min）
    │   ├── Rust 1.100.0；Linux 装 cmake + mold
    │   ├── Swatinem/rust-cache（仅依赖）+ actions/cache（nsh-check-v2-*）
    │   ├── native-shell/setup-nsh@v1.0.0（精确版本 0.9.0；RUNNER_TOOL_CACHE + actions/cache）
    │   ├── cargo fmt --all -- --check（仅 Linux）
    │   ├── cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
    │   ├── deslop-please --all-features
    │   ├── cargo test --locked --workspace --all-targets --exclude nsh-app-cursor-byok-next（仅 Linux）
    │   ├── cd apps/desktop && nsh check / nsh build / nsh test（test 仅 Linux，写 JUnit）
    │   └── main 缓存未精确命中时裁剪后保存；测试失败但已生成报告也可保存依赖，保留失败退出码
    └── package（smoke 仅 Linux x86_64；full 并行验证以下五个平台，60 min）
        ├── macos-aarch64（macos-15, --arch arm64）/ macos-x86_64（macos-15, --arch x86_64 + rust target x86_64-apple-darwin）
        ├── linux-x86_64（ubuntu-24.04）/ linux-aarch64（ubuntu-24.04-arm）/ windows-x86_64（windows-latest）
        ├── 调用 ./.github/actions/package-desktop（试打包与正式包缓存隔离；仅 main 写大缓存）
        └── 仅 main 的 full 上传 package-<platform>（保留 7 天，已压缩归档不再压缩）
```

```text
tag v<version> / workflow_dispatch(tag, force_rebuild)
└── release.yml
    ├── prepare（ubuntu）
    │   ├── 只允许 repository owner 触发
    │   ├── NSH_UPDATE_KEY 存在且是 44 字符 base64（nsh keygen .secret 的形状）
    │   ├── check-release.mjs --tag v<version>
    │   ├── tag 指向的 commit 在 origin/main 上
    │   ├── 该 tag 尚未 published（draft 允许复用）
    │   ├── ci-plan.mjs 输出完整平台矩阵和平台列表
    │   └── find-ci.mjs 只接受同 SHA、main push 或手动 CI 成功记录（force_rebuild=true 时不用）
    │       ├── 仓库检查和三端 Rust 实际通过 → ci_passed=true；纯文档运行不算
    │       └── 同一轮另有五个成功打包任务及未过期的 package-* → reuse_run_id
    ├── checks → ci.yml（ref = tag 的 commit，skip_package: true；若 ci_passed=true 则跳过）
    ├── publish（与 checks 并行，5 平台矩阵，60 min；若 reuse_run_id 非空则跳过）
    │   ├── 调用 ./.github/actions/package-desktop（直接复用 main CI 写入的 nsh-pkg-v3-* 缓存）
    │   └── 仅上传单个 updater 归档 release-<platform>
    └── finalize（ubuntu，15 min，always() 且要求 prepare 成功、checks/publish 均成功或 skipped）
        ├── 若 reuse_run_id 非空则跨 run 下载 package-*，否则下载本 run 的 release-* → dist/
        ├── gh release create --draft（已存在 draft 则复用）
        ├── 按 prepare 输出的平台列表校验 5 份归档齐全后一次性 gh release upload --clobber
        ├── nsh update-manifest dist/*.tar.gz dist/*.zip --notes ... --key ... -o dist
        ├── node check-updater-manifest.mjs（id、version、每平台 url/size/sha256，且不多不少）
        ├── 先传 latest.json.sig，再传 latest.json
        ├── 写下载表（五个平台）→ gh release edit --notes-file
        └── gh release edit --draft=false --latest
```

## 逐项差异与原因

| 文件 / 步骤 | 上游 | 本仓库 | 原因 |
|---|---|---|---|
| `ci.yml` 的 frontend job | `npm ci` + `npm audit` + `npm run check` | `npm ci` 与图标检查进 repository；应用改用 `nsh check` / `nsh build` | 根 npm 工程供脚本使用；TSX 的编译器由 NSH 提供，打包检查还能发现缺失资源。 |
| `ci.yml` 的 rust job | Linux 只跑 `cargo clippy/test` | 三平台 clippy + Linux 测试，并加 `nsh check/build/test` | 桌面 crate 有 `cfg(windows)` / `cfg(unix)` 分支，只在自身平台编译；`nsh test` 同时跑 crate 的 `cargo test` 与 `*.test.tsx`。 |
| Rust 工具链 | 跟随 `stable` | 根 `rust-toolchain.toml` + 三个 job 都钉 `1.100.0` | 首次公开跑时 CI 的 stable 已到 1.100，新增 `clippy::assert_is_empty` 让 `-D warnings` 失败，而本机 1.98 看不到。工具链不钉就等于让 CI 结论随上游发版漂移；只钉在 workflow 里也不行——本地 `cargo clippy` 会继续走 rustup 默认 stable，于是同一个提交本地绿、CI 红。现在本地与 CI 共用 `rust-toolchain.toml` 的 `channel`，workflow 的 `RUST_TOOLCHAIN` 只负责缓存 key 与 `dtolnay/rust-toolchain` 的显式安装，改版本要一起改。`rust-version` 仍是最低支持版本（`1.97`），钉住的是检查用的那一个。 |
| `ci.yml` 新增 package job | 无 | 普通代码 Linux 验证，发布候选和构建输入变化五平台并行 | 提前发现打包问题，不为每次普通提交重复构建所有正式包。 |
| `ci.yml` 的 release 依赖 | release 调 `ci.yml` | 同 | 保留：发布必须跑同一套检查。 |
| nsh 版本 | Tauri 版本由 `Cargo.toml` 决定 | `ci.yml` / `release.yml` 的 `NSH_VERSION` == `apps/desktop/Cargo.toml` 的 `nsh-core` | nsh 会按 CLI 版本重写 `.nsh/rust` 的 `nsh-*` 依赖；CLI 与 Cargo 不一致时行为在同一 runner 上静默改变，所以 `check-release.mjs` 对齐 Cargo 与两个 workflow。精确版本交给 `setup-nsh`，不再自维护一份 action 默认值。 |
| nsh CLI 安装 | 无对应（Tauri 不装 nsh） | `native-shell/setup-nsh@1c198b17`（v1.0.0，SHA 钉住）；删掉本地 `install-nsh` | 自写安装器每个 job 都 curl 同一份 release 且不缓存。官方 action 是零 Node 启动的 composite：精确版本零次 GitHub API、`RUNNER_TOOL_CACHE` + `actions/cache@v6` 两级缓存、并发下归档与 `.sha256`、Unix 上 pigz / Windows 上 `tar.exe`。 |
| `check-release.mjs` | 校验 `package.json` / `package-lock.json` / `tauri.conf.json` / `src-tauri/Cargo.toml` / updater endpoints / `bundle.resources` | 校验 `nsh.json`（version/build/name/id/updater）+ crate 版本 + nsh 版本对齐 + proto 存在 + release-notes | Tauri 的版本载体与 updater 地址在本仓库都不存在；版本唯一来源变成 `nsh.json`，release-notes 由 workflow 直接读文件。 |
| `generate-portable-update.mjs` | 为 Windows 便携包签名并写 `portable-latest.json` | 删除 | NSH 的 updater 用一份 `latest.json` 覆盖所有平台，`nsh update-manifest` 自己算 sha256/size；没有“便携包另一条清单”这个第二来源。 |
| `normalize-tauri-update.mjs` | 把 Tauri 写的 API asset URL 改写成公开下载 URL | 删除 | nsh 写清单时直接使用归档文件名（相对 `latest.json`），不存在需要改写的 API URL。 |
| 新增 `check-updater-manifest.mjs` | 由 Tauri 保证清单与产物一致 | 逐平台比对 url / size / sha256，且拒绝多出来的平台 | `nsh update-manifest` 只读它拿到的文件；workflow 若漏上传或多上传，必须在发布前失败，而不是让客户端下载到错误产物。 |
| `release.yml` 的平台矩阵 | 4 项（linux-x86_64 / windows-x86_64 / macos-aarch64 / macos-x86_64）× 各自 runner | 5 项并行（`macos-aarch64` / `macos-x86_64` / `linux-x86_64` / `linux-aarch64` / `windows-x86_64`） | `nsh 0.7.2` 的 `nsh package --target macos` 默认只打宿主机架构（需 `--arch x86_64` 才打 Intel），`--target linux` 也只打宿主机架构（`linux-aarch64` 需 `ubuntu-24.04-arm`）。拆成 5 个并行 job 既补齐五平台归档，也避免单台 `macos-15` 串行编两份架构。 |
| `package-desktop` + `clean-nsh-target.mjs` | 无 | 共用打包、按 profile 隔离缓存、裁剪自研产物 | NSH 独立工作区缓存 `apps/desktop/.nsh/rust` 与 `apps/desktop/target`；根 `target` 由 rust-cache 管理。`nsh-pkg-v3-*` 保留正式优化，`nsh-smoke-v1-*` 降低试打包编译成本，`nsh-check-v2-*` 供检查使用。只在 main 回写大缓存，依赖哈希忽略本地版本变化。 |
| `release.yml` 拓扑与复用 | 串行调用，不复用 CI 产物 | `checks` 与 `publish` 并行，分开判断是否需要检查和构建 | 调用的工作流继承调用方事件，故显式使用 `skip_package: true`。纯文档、试打包和过期产物均不能直接发布；只有完整检查和五平台产物都可复用时才跳过两者。 |
| `ci.yml` / `package-desktop` 平台加速 | Linux 用默认 `ld` 并安装未使用的 WebKitGTK/GStreamer；Windows 默认开启 Defender | Linux 仅装 `libgtk-4-dev` + `mold`；Windows 尝试关闭 Defender 实时扫描；仅上传单平台版本归档 | 本应用未使用 `WebView` 或 `Sound`，省去约 45 秒 `apt` 安装且用 `mold` 提速链接；`package`/`publish` 只上传 `Cursor-BYOK-Next-*-<platform>.*`，避免多架构在 `merge-multiple` 时互相覆盖通用名包与目录。 |
| `ci-plan.mjs` | 分散在矩阵 `platform` 字段 | 集中定义五平台 | 试打包、正式打包、归档校验、本机探针和下载表共用同一列表，避免漂移。 |
| macOS DMG 单独重命名上传 | 有 | 无 | `nsh package --target macos` 产出 `.app` 与 updater 归档；没有 DMG，也没有第二套命名。 |
| 更新签名 | `TAURI_SIGNING_PRIVATE_KEY`（minisign） | `NSH_UPDATE_KEY`（Ed25519，`nsh keygen`） | nsh updater 的密钥模型；公钥写进 `nsh.json` 的 `updater.publicKey`。 |
| 上传顺序 | tauri-action 一次性上传 | 先归档，再 `latest.json.sig`，最后 `latest.json` | 客户端读 `releases/latest/download/latest.json`；清单先到、归档未到会让客户端校验失败。 |
| dependabot | github-actions + npm(apps/desktop) + cargo | github-actions + cargo | 桌面应用不使用 npm；cargo 新增 `nsh` 分组（`nsh` / `nsh-*`），因为 CLI 版本必须跟着一起动。 |
| release-notes | 每个版本一份，标题 `# Cursor BYOK v<version>` | 同，标题 `# Cursor-BYOK-Next v<version>` | `check-release.mjs` 用标题对齐 `nsh.json` 版本。 |
| 应用内更新 | 前端 `updateStore.ts` + Tauri updater 命令 | `src/screens/updates.ts` + `UpdateDialog.tsx` + `nsh/updater` + 系统设置“更新”卡片 | Rust 侧拥有更新状态（`nsh/updater` 一次只跑一个检查/下载），TSX 只镜像 signal；字段名沿用 nsh 的 `AppUpdate`。检查到新版本（启动或设置页「检查更新」）弹出 `UpdateDialog`：标题 / 自当前版本以来的说明 + `ui/Markdown`（`nsh/base` `TextView`）渲染清单里的 Markdown notes，「稍后」关掉弹窗但保留已发现的版本，「查看更新内容」可再打开。「重启以更新」下载后立刻 `installAndRestart`，不再等退出。 |

## 必须保持的不变量

上游的检查与发布规则里，本仓库仍然成立的：

1. **版本只有一个来源。** `nsh.json` 的 `version` 决定归档名、清单、release tag 和 release-notes 文件名；`check-release.mjs` 在任何不一致时失败。
2. **发布只由 repository owner 触发，且 tag 必须已在 `main` 的历史里。**
3. **同一版本不重复发布。** 已 published 则失败；draft 允许复用。
4. **发布前跑完整 CI。** `checks` job 复用 `ci.yml`，ref 固定为 tag 的 commit。
5. **清单与产物必须一致。** `check-updater-manifest.mjs` 拒绝缺平台、多平台、url 改名、size / sha256 不符。
6. **签名公钥只出现在仓库里，私钥只在 secret 里。** `nsh.json` 的 `updater.publicKey`；`NSH_UPDATE_KEY` 只进 `$RUNNER_TEMP`，用完即删，不落仓库、不进日志。
7. **归档在清单之前上传。** 顺序见 `finalize`。
8. **draft → 补全 → 发布。** 只有全部资产到位才 `--draft=false --latest`。

## 与上游不同、且本仓库特有的约束

- **`NSH_UPDATE_KEY` 需要用户自己配。** 本机密钥在 `~/.nsh-keys/cursor-byok-nsh/update.{pub,secret}`；`.pub` 已写进 `apps/desktop/nsh.json`，`.secret` 通过 `gh secret set NSH_UPDATE_KEY < ~/.nsh-keys/cursor-byok-nsh/update.secret` 配到仓库。丢失 `.secret` 只能换钥并重新发布一个应用构建（公钥写在已安装的应用里）。
- **macOS 归档未公证。** `nsh package --target macos` 是 ad hoc 签名；Gatekeeper 可能要求用户确认首次启动，`SECURITY.md` 里写明。
- **Linux 与 Windows 的归档在同一 workflow 里跨 runner 汇总。** 因此 `finalize` 必须在 ubuntu 上跑 `nsh`（CLI 的 update-manifest 是跨平台的），不能用发布机本地的 CLI 版本。

## 本机验证（不依赖 GitHub）

```sh
# 发版硬性预检：把 CI 在本机平台会跑的检查全部跑一遍，并在打标签前
# 校验 Git 形状、标签不存在、nsh / Rust 版本与仓库钉住的一致。
npm run preflight
```

`npm run preflight`（`scripts/preflight-release.mjs`）按顺序执行：工作区干净、当前在 `main`、`HEAD` 是 `origin/main` 的后代、`v<version>` 本地与远端都不存在 → `check-release.mjs --tag` → 图标检查与脚本测试 → `cargo fmt --check` → `cargo clippy ... -D warnings` → `deslop-please --all-features` → workspace 测试 → `nsh check` / `nsh build` / `nsh test`。任一失败即停，不写出任何发布结论。

它只证明宿主平台：其他平台的 `cfg` 分支不在本机参与编译，Linux / Windows clippy 与五平台 `nsh package` 仍由 CI 负责。本机另有清单半步：

```sh
# 清单半步：用 nsh package 的产物跑 finalize 的核心
nsh package --target macos -o "$TMPDIR/out"     # 本机会写 macos-aarch64 与 macos-x86_64 两个归档
# 其余平台的归档可以先用占位文件，只验证清单/校验逻辑
.github/scripts/local-release-probe.sh ~/.nsh-keys/cursor-byok-nsh/update.secret "$TMPDIR/out"
```

`nsh package` 与 `nsh update-manifest` 的结果都已在本机跑通：归档名是 `Cursor-BYOK-Next-<version>-<platform>.<ext>`，清单 `platforms` 的 key 是 `nsh_updater::platform()` 的 `<os>-<arch>`，五个平台齐全。