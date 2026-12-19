# 发布到自己的更新渠道

Cursor BYOK 桌面端采用单一 NSH 应用架构（`apps/desktop/` + 进程内原生扩展 `ext/cursor-byok-native` + 内嵌网关库 `server/`）。正式签名、凭据使用、数据恢复和对外发布须经仓库维护者明确授权后执行。

更新包托管在阿里云 OSS 上，更新渠道配置与签名公钥集中在 `support/release/channel.json`。手动发布流程为：构建并签名 → 暂存 → 生成清单并验签 → 上传并匿名回读验证。GitHub Actions 的矩阵构建仅归档构建产物与离线证据，不执行 OSS 发布。

```text
Mac（持有更新私钥）                                 Windows（不接触私钥）
├── make release-macos   构建并签名 macOS 更新包      └── 构建 NSH exe（及可选安装包），拷回 Mac
├── make release-windows 打包 Windows 更新包并签名
└── make release-publish 生成清单、上传、匿名读回验证
```

## 发行配置与离线证据

发行前须保持以下清单与版本一致，由 [check-release.mjs](.github/scripts/check-release.mjs) 和 [desktop-identity.mjs](.github/scripts/desktop-identity.mjs) 自动校验：

```text
cursor-byok/
├── apps/desktop/
│   ├── nsh.json                                # name="Cursor BYOK", id="dev.cursorbyok.desktop", version, build, singleInstance=true
│   └── ext/cursor-byok-native/Cargo.toml       # cursor-byok-native 版本，精确锁定 =nsh-core 并依赖 ../../../../server
├── server/Cargo.toml                           # cursor-server 库版本（与根 Cargo.lock 一致）
├── support/release/channel.json                # updater_endpoints（/latest.json）、updater_pubkey、bundle_resources
├── protocols/cursor/{agent_v1,aiserver_v1,run_inference}.proto
└── .github/release-notes/<版本>.md             # 首行必须为 "# Cursor BYOK v<版本>"
```

在仓库根目录执行以下命令可生成离线依赖与许可声明证据（使用 Python 3.9+、Git、Rust 和已有 Cargo 缓存，不签名、不读取私钥、不联网、不上传）：

```sh
node .github/scripts/check-release.mjs
python3 -B support/release/evidence.py server
python3 -B support/release/evidence.py desktop
```

[清单工具](support/release/evidence.py)默认按 `rustc -vV` 的宿主目标解析；交叉构建须显式传入 `--target`。每次运行创建一个新目录并在标准输出打印其相对路径：

```text
target/
├── evidence/<组件>-<目标>-<随机标识>/  # 不进入安装包或 OSS 目录
│   ├── evidence.json                  # 版本、来源、工具链、输入摘要、依赖和许可声明
│   └── SHA256SUMS                     # 仅 --staged：暂存安装包与签名文件的 SHA-256 摘要
└── publish/<版本>/                    # release.py 暂存的发布产物；清单工具只读
```

| 组件参数 | 解析根包 | 锁文件 |
| --- | --- | --- |
| `server` | `cursor-server` | `Cargo.lock` |
| `desktop` | `cursor-byok-native`（桌面原生桥接层） | `apps/desktop/ext/cursor-byok-native/Cargo.lock` |

[依赖枚举](support/release/inventory.py)使用 `cargo tree --frozen` 的单包、单目标、默认特性及 `normal,build` 边，包含根包，排除仅开发依赖。缓存不足时直接失败，不回退联网。

### 复核单平台暂存产物

[发行工作流](.github/workflows/release.yml)目前在 GitHub Actions 矩阵中构建 `macos-aarch64` 与 `macos-x86_64`，在打包后、归档前单独运行 `--staged` 复核（不向该步骤传入签名凭据），将 `evidence-<平台>` 与 `release-<平台>` 分开归档；Windows x64 通过 `support/release/build-windows.ps1` 在 Windows 主机构建后拷回 Mac 执行 `make release-windows` 打包与签名。

| 平台与构建方式 | 必需文件（省略 `cursor-byok-<版本>-`） | 可选 |
| --- | --- | --- |
| macOS Apple Silicon（CI `macos-aarch64` / 本机） | `macos-aarch64.app.tar.gz`、同名 `.sig`、`macos-arm64.dmg` | 无 |
| macOS Intel（CI `macos-x86_64` / 本机） | `macos-x86_64.app.tar.gz`、同名 `.sig`、`macos-x64.dmg` | 无 |
| Windows x64（Windows 主机 `build-windows.ps1` + Mac 签名） | `windows-amd64.zip`、同名 `.sig` | `windows-x64-setup.exe` |

在已有该平台暂存产物的构建机上复核：

```sh
directory=$(python3 -B support/release/evidence.py desktop --target "$TARGET" --staged --commit "$EXPECTED_COMMIT") || exit 1
checksums="$PWD/$directory/SHA256SUMS"
(cd "target/publish/$VERSION" && shasum -a 256 -c "$checksums")
```

## 一次性准备

### 1. 更新包签名密钥

在持有私钥的 Mac 上执行：

```bash
mkdir -p ~/.config/cursor-byok && chmod 700 ~/.config/cursor-byok
python3 support/release/release.py keygen --key ~/.config/cursor-byok/updater-private.key
```

- 将私钥文件全文（以及已有加密私钥的口令）备份到密码管理器；丢失私钥将无法向已安装客户端签发受信任更新包。
- 对应公钥（Base64）保存在 `support/release/channel.json` 的 `updater_pubkey`。运行 `python3 support/release/release.py keycheck` 会直接从私钥推导出公钥并与 `channel.json` 核对（不信任 `.pub` 文件），不一致时会直接打印应填入的值；`build-macos` / `build-windows` 生成 `.sig` 后也会立即用 `updater_pubkey` 验签。
- `release.py keygen` 默认生成无口令 minisign 密钥对；若使用带口令加密的既有 minisign 私钥，构建与 `keycheck` 时通过环境变量 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` 提供口令。
- 严禁将私钥放入仓库目录、聊天记录或云端存储。

### 2. Apple 开发者证书签名与公证（可选）

未提供 `signing/` 材料时，macOS 应用使用 `-`（ad-hoc）签名；放上材料后，`make release-macos` 会使用 Developer ID 签名、提交 Apple 公证并将票据装订进 `.app` 和 `.dmg`：

```text
signing/                        # 已被 .gitignore 忽略，绝不提交
├── build.keychain-db           # 专用钥匙串，含 Developer ID Application 证书与私钥
├── keychain.password           # 该钥匙串密码
└── notary.env                  # 公证凭据：APPLE_ID、APPLE_PASSWORD（或专用密码）、APPLE_TEAM_ID
```

### 3. 阿里云 OSS 与上传凭据

1. 新建 bucket（如 `cursor-byok`，华南 1 广州），关闭「阻止公共访问」并将读写权限设为**公共读**。
2. 创建仅拥有该 bucket 读写权限的 RAM 用户与 AccessKey。
3. 更新地址配置在 `support/release/channel.json` 的 `updater_endpoints`（指向 `https://<bucket>.<endpoint>/latest.json`）。
4. AccessKey 可保存在已被 `.gitignore` 忽略的 `signing/oss.env`（`chmod 600`）或通过环境变量导出：

```bash
OSS_ACCESS_KEY_ID=...
OSS_ACCESS_KEY_SECRET=...
```

发布脚本依赖 Python 包 `cryptography`（签名与验签）和 `oss2`（上传）。

## 每次发布流程

`make release-macos`、`make release-windows`、`make release-publish` 都会先运行 `cargo test --locked --package cursor-server --lib store::migrations::` 验证 SQLite 迁移与自动备份保护；测试失败会在签名和上传前中止，`--force` 也不能跳过。

1. **更新版本号与发布说明**：更新 `apps/desktop/nsh.json` 的 `version`（如需同步调整 `build` 或 `server/Cargo.toml` 版本，确保 `Cargo.lock` 同步），并新建 `.github/release-notes/<版本>.md`，首行写 `# Cursor BYOK v<版本>`。先运行：

   ```bash
   node .github/scripts/check-release.mjs --tag v<版本>
   make check
   ```

2. **构建并签名 macOS 包**：在 Mac 上运行 `make release-macos`（无桌面会话时可加 `MACOS_INSTALLER=` 跳过 DMG；Intel 目标可传 `MACOS_TARGET=x86_64-apple-darwin`）。脚本使用 `nsh` 打包桌面应用、调用 `codesign`（及可选公证）、生成更新包签名并暂存到 `target/publish/<版本>/`。
3. **构建并签名 Windows 包**：在 Windows 构建机上运行（无需私钥）：

   ```bat
   powershell -NoProfile -ExecutionPolicy Bypass -File support\release\build-windows.ps1
   ```

   脚本读取 `apps/desktop/nsh.json` 版本号并执行 `nsh package --target windows --arch x64`，输出 `target\release\cursor-byok-desktop.exe` 及 SHA-256。将可执行文件（及可选安装器 `setup.exe`）拷回 Mac 后签名打包：

   ```bash
   make release-windows WINDOWS_EXE=/path/cursor-byok-desktop.exe WINDOWS_SETUP=/path/to/setup.exe
   ```

4. **预览并发布到 OSS**：

   ```bash
   python3 support/release/release.py plan --dir target/publish
   make release-publish
   ```

   工具会根据暂存产物生成 `latest.json` 和 `portable-latest.json`，用 `support/release/channel.json` 中的公钥校验所有 `.sig`，上传到 OSS，并以匿名 HTTP 请求逐个读回验证公开可访问性。macOS 与 Windows 可分批发布：同一版本下内容未变的已上传文件会自动跳过。

## 介绍页与在线文档站

`site/` 是手写静态产品介绍页，`apps/docs/` 是基于 Next.js + Fumadocs 的静态使用教程站（部署在介绍页下的 `docs/` 路径）：

```text
https://agent.yichuxue.com/cursor-byok/            # 产品介绍页（site/main.js 自动读取 OSS latest.json / portable-latest.json 填充版本与下载链接）
https://agent.yichuxue.com/cursor-byok/docs/       # 在线使用教程（按浏览器语言进入中文或英文）
```

桌面应用底栏的书本按钮直接打开内置离线三步接入指南（`apps/desktop/src/shell/UserGuide.tsx`），无需联网即可查看。

每次发布或更新文档后部署静态站点：

```bash
npm --prefix apps/docs run check
rsync -rlp --exclude .DS_Store site/ jianyun-idc:/root/app/cursor-byok/
rsync -rlp --delete apps/docs/out/ jianyun-idc:/root/app/cursor-byok/docs/
ssh jianyun-idc 'rsync -a --delete /root/app/cursor-byok/ /var/www/cursor-byok/'
```

## OSS 目录结构

```text
oss://cursor-byok/
├── latest.json                               # macOS 更新清单（Cache-Control: no-cache）
├── portable-latest.json                      # Windows 更新清单（Cache-Control: no-cache）
└── <版本>/                                    # 版本化产物（public, max-age=31536000, immutable）
    ├── cursor-byok-<版本>-macos-aarch64.app.tar.gz
    ├── cursor-byok-<版本>-macos-aarch64.app.tar.gz.sig
    ├── cursor-byok-<版本>-macos-arm64.dmg
    ├── cursor-byok-<版本>-windows-amd64.zip
    ├── cursor-byok-<版本>-windows-amd64.zip.sig
    └── cursor-byok-<版本>-windows-x64-setup.exe
```

## 注意事项

- **已发布的版本文件不可篡改**：版本化产物带有长期不可变缓存头；若远端已存在同名文件且字节不一致，`release.py` 会直接拒绝上传。需修复内容时请递增版本号。
- **更新渠道与公钥在发布时固化**：更换 `support/release/channel.json` 中的地址或公钥后，已安装的旧版客户端需手动覆盖安装一次才能切换到新更新源。
