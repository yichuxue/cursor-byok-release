# 发布到阿里云 OSS 更新渠道

Cursor BYOK v3.0.0 采用单一 Cargo 工作区 + 单 crate NSH 桌面应用架构（`apps/desktop`，crate 名 `nsh-app-cursor-byok`）。正式签名、凭据使用与对外发布须经仓库维护者明确授权后执行。

更新包与安装包托管在阿里云 OSS（`https://cursor-byok.oss-cn-guangzhou.aliyuncs.com`），更新渠道地址与公钥集中在 `support/release/channel.json`，并与 `apps/desktop/nsh.json` 的 `updater` 字段保持严格一致。

```text
GitHub Actions (.github/workflows/release.yml) / 本机发布流程
├── prepare         校验版本、标签、发布说明，并分别检查 OSS 与 GitHub Releases 未重复发布状态
├── checks          运行完整 ci.yml（repository + Rust 三平台 + macOS NSH check/test/build）
├── build-macos     macos-aarch64 / macos-x86_64：nsh package → Developer ID 签名与公证 → .app.tar.gz + .dmg + 离线证据
├── build-windows   windows-x86_64：build-windows.ps1 → release.py build-windows → .zip + NSIS setup.exe + 离线证据
├── publish-oss     汇总暂存产物 → 生成 latest.json 与 Ed25519 latest.json.sig → 上传 OSS → 匿名 HTTPS 回读验签
└── publish-github  汇总全平台安装包与 SHA256SUMS.txt → 渲染更新记录与下载表 → 草稿上传校验后正式发布 GitHub Release
```

## 发行配置与离线证据

发行前须保持以下清单、版本号与工具链配置同步，由 [check-release.mjs](.github/scripts/check-release.mjs) 和 [desktop-identity.mjs](.github/scripts/desktop-identity.mjs) 自动校验：

```text
cursor-byok/
├── Cargo.toml                                    # 单一 Cargo 工作区（apps/desktop、crates/cursor-protocol-extractor、crates/cursor-capture）
├── Cargo.lock                                    # 全工作区统一锁文件（nsh-app-cursor-byok 版本须与 nsh.json 一致）
├── apps/desktop/
│   ├── nsh.json                                  # name="Cursor BYOK", id="dev.cursorbyok.desktop", version, build, singleInstance=true, updater
│   ├── Cargo.toml                                # name="nsh-app-cursor-byok", version, 精确锁定 nsh-core / nsh-base = "=0.9.0"
│   └── icons/icon.ico                            # Windows NSIS 安装程序图标（build-windows 默认必需）
├── support/release/
│   ├── channel.json                              # updater_endpoints（/latest.json）、updater_pubkey、bundle_resources
│   ├── release.py                                # 构建、签名、NSIS 打包、清单生成与 OSS 发布工具
│   ├── build-windows.ps1                         # Windows 主机 NSH 打包脚本
│   └── evidence.py / inventory.py                # 离线依赖许可证据与暂存校验和工具
├── protocols/cursor/{agent_v1,aiserver_v1,run_inference}.proto
├── .github/workflows/{ci,release}.yml            # NSH_VERSION 须与 apps/desktop/Cargo.toml 一致
└── .github/release-notes/<版本>.md               # 首行 "# Cursor BYOK v<版本>"，含 zh-CN / en-US 区块标记
```

在仓库根目录执行以下命令可校验发行配置并生成离线依赖与许可证据（需要 Python 3.9+、Git、Rust 与本地 Cargo 缓存；不读取私钥、不联网、不上传）：

```sh
node .github/scripts/check-release.mjs --tag v<版本>
python3 -B support/release/evidence.py desktop
```

[evidence.py](support/release/evidence.py) 默认按 `rustc -vV` 的宿主目标解析；交叉构建须显式传入 `--target`。每次运行创建新目录并输出其相对路径：

```text
target/
├── evidence/desktop-<目标>-<随机标识>/   # 不进入安装包或 OSS 目录
│   ├── evidence.json                    # 版本、提交、工具链、输入摘要、依赖树与许可声明
│   └── SHA256SUMS                       # 仅 --staged：暂存归档与安装包的 SHA-256 摘要
└── publish/<版本>/                       # release.py 暂存的发布产物；evidence.py 只读
```

[inventory.py](support/release/inventory.py) 使用 `cargo tree --frozen` 解析根包 `nsh-app-cursor-byok`（锁文件为仓库根 `Cargo.lock`），覆盖默认特性与 `normal,build` 边，排除仅开发依赖；缓存不足时直接失败，不回退联网。

### 单平台暂存产物契约

[release.yml](.github/workflows/release.yml) 在 `build-macos`（`macos-aarch64`、`macos-x86_64`）与 `build-windows`（`windows-x86_64`）打包后、上传构件前执行 `--staged` 复核，并将 `evidence-<平台>` 与 `release-<平台>` 分别归档：

| 平台 | 必需文件（省略 `cursor-byok-<版本>-` 前缀） |
| --- | --- |
| macOS Apple Silicon (`aarch64-apple-darwin`) | `macos-aarch64.app.tar.gz`、`macos-arm64.dmg` |
| macOS Intel (`x86_64-apple-darwin`) | `macos-x86_64.app.tar.gz`、`macos-x64.dmg` |
| Windows x64 (`x86_64-pc-windows-msvc`) | `windows-amd64.zip`、`windows-x64-setup.exe` |

Windows NSIS 安装程序（`windows-x64-setup.exe`）由 `makensis` 生成：
- 卸载程序命名为 `$INSTDIR\unins000.exe`（对应 `nsh-updater` 0.9.0 的 `swap_into` 保留规则，确保应用内自动更新不会误删卸载程序）。
- `LICENSE` 与 `THIRD-PARTY-LICENSES.md` 直接安装到 `$INSTDIR` 根目录，与更新压缩包 `Cursor BYOK/` 目录布局一致。

在已有某平台暂存产物的构建机上复核校验和：

```sh
directory=$(python3 -B support/release/evidence.py desktop --target "$TARGET" --staged --commit "$EXPECTED_COMMIT") || exit 1
checksums="$PWD/$directory/SHA256SUMS"
(cd "target/publish/$VERSION" && shasum -a 256 -c "$checksums")
```

## 一次性准备

### 1. 更新清单签名密钥

在持有私钥的维护者机器上生成或校验密钥：

```bash
mkdir -p ~/.config/cursor-byok && chmod 700 ~/.config/cursor-byok
python3 -B support/release/release.py keygen --key ~/.config/cursor-byok/updater-private.key
```

- 将私钥全文备份到密码管理器；丢失私钥将导致已安装客户端无法验证后续更新清单。
- 公钥同步写入两处：
  - `support/release/channel.json` 的 `updater_pubkey`（Base64 编码的 minisign 公钥文本）
  - `apps/desktop/nsh.json` 的 `updater.publicKey`（32 字节原始 Ed25519 公钥的 Base64，由 `keygen` 自动打印并由 `check-release.mjs` 强校验）
- 执行 `python3 -B support/release/release.py keycheck` 可直接从私钥推导公钥并与 `channel.json` 核对；使用带口令的既有 minisign 私钥时，通过环境变量 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` 传入口令。
- 严禁将私钥放入仓库目录、提交历史或公开存储。

### 2. Apple Developer ID 签名与公证

未提供 `signing/` 材料时，`build-macos` 退回 `-`（ad-hoc）签名；提供材料（或在 CI 配置 `APPLE_CERT_P12_BASE64`、`APPLE_CERT_PASSWORD`、`APPLE_ID`、`APPLE_APP_SPECIFIC_PASSWORD`、`APPLE_TEAM_ID` Secrets）后，自动使用 Developer ID 签名、向 Apple 提交公证并将公证票据装订进 `.app` 与 `.dmg`：

```text
signing/                        # 已由 .gitignore 忽略，绝不提交
├── build.keychain-db           # 专用钥匙串，含 Developer ID Application 证书与私钥
├── keychain.password           # 钥匙串解锁密码
└── notary.env                  # APPLE_ID、APPLE_APP_SPECIFIC_PASSWORD（或 APPLE_PASSWORD）、APPLE_TEAM_ID
```

### 3. 阿里云 OSS 与上传凭据

1. 新建 OSS Bucket（当前为 `cursor-byok`，华南 1 广州 `oss-cn-guangzhou.aliyuncs.com`），关闭「阻止公共访问」并将读写权限设为**公共读**。
2. 创建仅拥有该 Bucket 读写权限的 RAM 用户与 AccessKey。
3. 在 `support/release/channel.json` 的 `updater_endpoints` 与 `apps/desktop/nsh.json` 的 `updater.url` 中保持 `https://cursor-byok.oss-cn-guangzhou.aliyuncs.com/latest.json`。
4. 本机发布时可通过环境变量或被 `.gitignore` 忽略的 `signing/oss.env`（`chmod 600`）提供凭据；CI 发布通过仓库 Secrets `OSS_ACCESS_KEY_ID`、`OSS_ACCESS_KEY_SECRET` 与 `TAURI_SIGNING_PRIVATE_KEY` 注入。

本机执行签名与 OSS 发布依赖 Python 包 `cryptography` 和 `oss2`；生成 Windows 安装程序需要 `makensis`（macOS 可通过 `brew install makensis` 安装，Windows CI 由 `choco install nsis` 保障）。

## 每次发布流程

`release.py` 的 `build-macos`、`build-windows` 与 `publish` 在执行打包、签名或上传前，都会先运行 `cargo test --locked -p nsh-app-cursor-byok --lib -- calls::` 验证 SQLite 调用存储测试，失败即中止（`--force` 不可跳过）。

### 方式 A：通过 GitHub Actions 自动构建并发布（推荐）

1. **更新版本与发布说明**：同步更新 `apps/desktop/nsh.json`（`version` / `build`）、`apps/desktop/Cargo.toml`（`version`）、`Cargo.lock`，并编写 `.github/release-notes/<版本>.md`（首行 `# Cursor BYOK v<版本>`，含 `<!-- lang:zh-CN -->` 与 `<!-- lang:en-US -->` 区块）。
2. **本机预检**：

   ```bash
   make check
   npm run preflight
   ```

3. **推送 `main`、核对同步并打标签**：将提交推送到 `origin/main` 后，先运行 `check-sync` 确认主远端与镜像（`upstream`）的 `main` 已同步到同一提交且尚无冲突标签，等待该提交的 `main` CI 通过后，再创建并推送注解标签，推标后可用 `check-sync --require-tag` 核对本地与双远端标签一致：

   ```bash
   git push origin main
   python3 -B support/release/release.py check-sync
   # 等待该提交的 main CI 通过后再打注解标签并推送：
   git tag -a v<版本> -m "Cursor BYOK <版本>"
   git push origin v<版本>
   python3 -B support/release/release.py check-sync --require-tag
   ```

   标签推送会自动触发 [`.github/workflows/release.yml`](.github/workflows/release.yml)：依次完成版本与双通道未发布校验、全套 CI、macOS arm64/x64 签名公证打包、Windows x64 zip + NSIS 安装程序打包、签名并发布到阿里云 OSS，以及将全平台安装包、`SHA256SUMS.txt` 与版本更新记录同步发布到 GitHub Releases。若需补发或重跑未完成发布的标签，可在 GitHub Actions 中手动触发 `workflow_dispatch` 并传入 `tag`。

### 方式 B：本机手动构建并发布

1. **构建并签名 macOS 产物**：

   ```bash
   make release-macos
   # Intel 目标：make release-macos MACOS_TARGET=x86_64-apple-darwin
   # 无桌面会话跳过 DMG：make release-macos MACOS_INSTALLER=
   ```

2. **构建 Windows 产物**：在 Windows 主机执行（无需私钥）：

   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File support\release\build-windows.ps1
   ```

   将生成的 `target\release\windows-app\` 目录（包含 `cursor-byok-desktop.exe`、同级 DLL 与 `nsh/` 运行时目录）用于 `release.py build-windows`（默认要求安装 `makensis` 以生成 `windows-x64-setup.exe`；若仅需更新 zip 可显式传 `--no-installer`）：

   ```bash
   make release-windows WINDOWS_EXE=/path/to/windows-app/cursor-byok-desktop.exe
   ```

3. **预览并发布到阿里云 OSS**：

   ```bash
   python3 -B support/release/release.py plan --dir target/publish
   make release-publish
   ```

   `publish` 会根据 `target/publish/<版本>/` 内的暂存归档生成 `latest.json`，使用私钥签发 `latest.json.sig` 并用 `updater_pubkey` 验签，先上传所有不可变版本文件、再上传 `latest.json.sig`、最后上传 `latest.json`，并以匿名 HTTPS 请求逐个验证可读性与清单签名。

## OSS 目录结构

```text
oss://cursor-byok/
├── latest.json                                       # 全平台 NSH 更新清单（Cache-Control: no-cache）
├── latest.json.sig                                   # latest.json 的 Ed25519 分离签名（Cache-Control: no-cache）
└── <版本>/                                            # 版本化产物（Cache-Control: public, max-age=31536000, immutable）
    ├── cursor-byok-<版本>-macos-aarch64.app.tar.gz
    ├── cursor-byok-<版本>-macos-arm64.dmg
    ├── cursor-byok-<版本>-macos-x86_64.app.tar.gz
    ├── cursor-byok-<版本>-macos-x64.dmg
    ├── cursor-byok-<版本>-windows-amd64.zip
    └── cursor-byok-<版本>-windows-x64-setup.exe
```

## 注意事项

- **已发布版本不可静默覆盖**：版本化产物带有长期不可变缓存头；若 OSS 已存在同名文件且内容不同，或远端版本高于当前待发版本，`release.py` 会直接拒绝上传。需修复内容时请递增版本号（覆盖已有版本必须经维护者明确授权并传 `--force`）。
- **更新渠道与公钥在构建时固化**：更换 `support/release/channel.json` 与 `apps/desktop/nsh.json` 中的更新地址或公钥后，旧版客户端需手动覆盖安装一次才能切换到新更新源。
