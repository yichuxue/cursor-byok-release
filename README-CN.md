# Cursor BYOK

<img align="right" src="./apps/desktop/assets/icon.svg" width="72" alt="">

在 **Cursor** / **Grok Build** 里使用你自己的模型 API。添加供应商后，就能在编辑器的模型选择器里选中它并直接对话。支持 OpenAI Chat Completions、OpenAI Responses、Anthropic Messages 和 Gemini GenerateContent 四种对话协议。

[安装](#安装) · [快速上手](#快速上手) · [从源码运行](#从源码运行) · [English](./README.md)

> 本项目为非官方项目，与 Cursor 无关。

## 安装

Cursor BYOK v3.0.0 通过自托管阿里云 OSS 渠道（`https://cursor-byok.oss-cn-guangzhou.aliyuncs.com`）分发，附带 Ed25519 签名的更新清单（`latest.json` 与 `latest.json.sig`）并内置应用内自动更新。使用发布版不需要安装 Rust 或 NSH。

- **macOS 14 及以上**：Apple 芯片选 `cursor-byok-3.0.0-macos-arm64.dmg`，Intel 芯片选 `cursor-byok-3.0.0-macos-x64.dmg`。正式发行包均经 Apple Developer ID 证书签名并完成 Apple 公证。
- **Windows 10 1809 及以上**：提供中英文每用户 NSIS 安装程序 `cursor-byok-3.0.0-windows-x64-setup.exe`，以及便携/更新归档 `cursor-byok-3.0.0-windows-amd64.zip`。
- **Linux**：可参考下方步骤从源码构建（需要 GTK 4.14+ 与 glibc 2.39+，例如 Ubuntu 24.04）。

OSS 发布目录结构如下：

```text
https://cursor-byok.oss-cn-guangzhou.aliyuncs.com/
├── latest.json                                       # 签名更新清单
├── latest.json.sig                                   # 分离式 Ed25519 签名
└── 3.0.0/
    ├── cursor-byok-3.0.0-macos-arm64.dmg             # macOS Apple Silicon 安装镜像
    ├── cursor-byok-3.0.0-macos-x64.dmg               # macOS Intel 安装镜像
    ├── cursor-byok-3.0.0-macos-aarch64.app.tar.gz    # macOS Apple Silicon 自动更新归档
    ├── cursor-byok-3.0.0-macos-x86_64.app.tar.gz     # macOS Intel 自动更新归档
    ├── cursor-byok-3.0.0-windows-x64-setup.exe       # Windows x64 NSIS 安装程序
    └── cursor-byok-3.0.0-windows-amd64.zip           # Windows x64 自动更新 / 便携压缩包
```

## 快速上手

1. **添加模型。** 打开「供应商 → 添加供应商」，填写名称、供应商的 Base URL 和 API Key。点击「获取模型」勾选模型或手动输入模型 ID；选择协议（不确定可点「检测协议」）后保存。若本机已使用 [Magpie](https://github.com/yetone/magpie)，也可直接启用内置的 **Local Magpie** 只读同步模型。
2. **信任本地 CA。** 点击侧栏底部的「Cursor」状态卡，选择「初始化 CA」，再点「安装本地 CA…」。核对命令后在终端执行，回到应用刷新状态。应用不会直接索要管理员密码。
3. **开启接管。** CA 就绪后打开状态卡上的接管开关。应用会向 Cursor 的 `settings.json` 写入托管本地回环代理配置；检测到标准安装目录中的后台 `agent-host-daemon`（`daemon.cjs`）时，会先生成带 SHA-256 校验的本地备份再追加自包含代理钩子，使 Agents Window 无需向 Cursor 主进程注入代理环境变量即可走本地代理。停用时会移除钩子并保留托管块之外的改动。**已经运行的 Agents Window 后台进程不会自动切换代理**，请先完成在途任务，切换接管后重启 Cursor。
4. **验证第一次调用。** 在编辑器的模型选择器里选中刚添加的模型并发送消息。回到 Cursor BYOK 的「调用记录」查看实际处理的模型与完成状态。若选择器里未出现该模型，请确认供应商、密钥和模型均已启用。

「系统设置」与接管弹窗还内置以下能力：
- **`grokk` 启动器**：面向原生 Grok CLI（`grok`）的可选 Shell 包装器，走本地代理而不改动原命令。
- **远程 SSH 代理**：扫描 `~/.ssh/config` 主机，为共享 Linux 账号下的每位开发者配置独立隧道端口与 `LC_CURSOR_BYOK` 隔离环境。
- **配置备份与恢复**：支持单文件 JSON 导出与导入，可选脱敏分享或密码加密（`PBKDF2-HMAC-SHA256` + `AES-256-GCM`）。

## 查看用量和费用

「概览」汇总本机记录的调用数据。按模型或时间范围筛选，可查看调用次数、Token 用量、缓存命中率与实际/预估费用；排查单次请求请打开「调用记录」。

![概览：Token 用量、缓存命中率、预估费用与每日活动](./images/overview.png)

## 接管范围与本地数据

- **流量范围。** 本地代理仅在回环地址上解密 `*.cursor.sh` 的 HTTPS 流量，只有白名单内的 RPC 会转入本地推理服务；其余主机流量仅做隧道转发，不解密。使用自定义模型时，提示词和附带上下文会发往你配置的供应商 API。
- **本地文件。** 发布版默认使用 `~/.cursor-byok/`（`providers.json` 存放供应商密钥，`ca/` 存放本地 CA 证书和私钥，`calls.db` 存放调用记录）。请勿分享 `providers.json` 或 `ca/`。在「系统设置」开启详细记录后，尽管鉴权请求头会被过滤，请求与响应正文仍会保存在 `calls.db` 中。
- **停用接管。** 关闭侧栏开关即可。应用会**先移除自己写入的托管代理配置与 `daemon.cjs` 钩子，再停止本地代理**，不会影响其他代理设置。

## 从源码运行

本仓库采用单一 Cargo 工作区（`Cargo.toml`），包含三个 crate：

```text
cursor-byok/
├── apps/desktop/                    # nsh-app-cursor-byok — NSH TSX + Rust 桌面应用
├── crates/cursor-capture/           # 独立本地回环协议抓包与调试 CLI
├── crates/cursor-protocol-extractor/# Cursor protobuf 协议提取 CLI
├── protocols/cursor/                # Cursor protobuf 协议定义
└── support/release/                 # 阿里云 OSS 构建、签名、NSIS 与离线证据脚本
```

需安装 [rustup](https://rustup.rs/)（Rust 1.97+，推荐使用最新 stable）、Node.js 22+ 以及固定版本的 [NSH CLI 0.9.0](https://github.com/longbridge/nsh/releases/tag/v0.9.0)（与 [`apps/desktop/Cargo.toml`](./apps/desktop/Cargo.toml) 中的 `nsh-core` 一致）。Linux 编译依赖（`build-essential`、`cmake`）见 [`.github/workflows/ci.yml`](./.github/workflows/ci.yml)。

在仓库根目录执行：

```sh
make dev-desktop    # 在 apps/desktop 下运行 nsh run
make check          # 执行发布校验、脚本与 Python 测试、fmt、clippy、cargo test 与 nsh check/test/build
```

开发版默认使用 `~/.cursor-byok-dev/`，与正式版数据隔离；也可通过 `CURSOR_BYOK_DATA_DIR` 覆盖数据目录。签名、公证、Windows NSIS 打包与阿里云 OSS 发布流程见 [`RELEASING.md`](./RELEASING.md)。

## 延伸阅读

- [桌面应用说明](./apps/desktop/README.md)：NSH 构建/测试命令与原生绑定结构。
- [自定义供应商](./apps/desktop/docs/CUSTOM_PROVIDERS.md)与 [Local Magpie](./apps/desktop/docs/LOCAL_MAGPIE.md)：协议选择、模型发现与多密钥轮询。
- [系统设置](./apps/desktop/docs/SYSTEM_SETTINGS.md)与[调用记录](./apps/desktop/docs/MODEL_CALLS.md)：模型选择器选项、加密备份恢复与日志保留。
- [本地接管](./apps/desktop/docs/CURSOR_TAKEOVER.md)、[推理路由](./apps/desktop/docs/LOCAL_LOOP.md)与[协议笔记](./docs/protocol/README.md)：从编辑器请求到供应商调用的完整路径。
- [协议抓包工具](./crates/cursor-capture/README.md)：独立回环调试代理。
- [沙盒构建缓存](./docs/cursor-sandbox-mbx.md)：在 Agent 沙盒内使用 `mbx` 加速编译。
- [发布指南](./RELEASING.md)：Apple Developer ID 签名公证、Windows NSIS 打包与阿里云 OSS 发布。

## 致谢与许可

本地接管架构承接自 [hainuoli/cursor-byok](https://github.com/hainuoli/cursor-byok)（上游为 [leookun/cursor-byok](https://github.com/leookun/cursor-byok)）。供应商界面设计参考了 [Magpie](https://github.com/yetone/magpie)。感谢 [LINUX DO](https://linux.do/) 社区。

[MIT 许可证](./LICENSE) · [第三方许可声明](./THIRD-PARTY-LICENSES.md) · [私下报告安全漏洞](./SECURITY.md)
