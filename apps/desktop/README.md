# Cursor BYOK · NSH 桌面端

Cursor BYOK 桌面端基于 NSH 构建，通过进程内原生扩展 `ext/cursor-byok-native` 直接调用 `cursor_server::control::ControlService`，提供 Cursor 本地 HTTPS 代理接管、渠道与模型管理、持久化外部 API、用量概览与调用明细核对。

## 目录结构

```text
apps/desktop/
├── App.tsx                       # 创建应用级原生 Gateway 实例并启动桌面宿主
├── nsh.json                      # NSH 应用清单、窗口尺寸与能力声明
├── theme.json                    # 浅色/深色主题设计令牌
├── locales/                      # 界面多语言目录（zh.yml、en.yml、pt.yml）
├── src/
│   ├── shell/
│   │   ├── Application.tsx       # 显式退出生命周期、系统托盘与主窗口管理
│   │   ├── Desktop.tsx           # 顶部导航、状态订阅、快照同步与写操作编排
│   │   ├── StatusBar.tsx         # Cursor 接管开关、代理接入状态、默认模型与主题切换
│   │   ├── UserGuide.tsx         # 离线三步接入教程弹窗
│   │   └── Build.ts              # 正式版与开发版独立库识别
│   ├── screens/
│   │   ├── Overview.tsx          # Token 消耗、缓存命中率、调用趋势与 365 天热力图
│   │   ├── Calls.tsx             # 调用明细分页、来源/状态/指标筛选与详情弹窗
│   │   ├── CallAttempts.tsx      # 单次调用的发送尝试时间线、授权编号与计费明细
│   │   ├── CallIdentifiers.tsx   # 调用 ID 与会话 ID 选择及会话联查
│   │   ├── CallExport.tsx        # 脱敏调用元数据 JSON 导出
│   │   ├── Models.tsx            # 渠道授权、模型启停、默认模型、排序、上限与定价
│   │   ├── ModelTest.tsx         # 文本响应、工具调用与图片输入三类连接测试
│   │   ├── Settings.tsx          # 语言/外观、默认模型预检、Cursor 接入证书、存储与系统偏好
│   │   ├── ExternalApi.tsx       # 持久化本机外部 API（/byok/v1/*）端口与密钥管理
│   │   ├── CommitSettings.tsx    # Cursor 原生 Git 提交信息模型、提示词与差异上限配置
│   │   ├── Diagnostics.tsx       # 本地脱敏诊断报告生成
│   │   ├── Storage.tsx           # 统计与详细记录按时间只读预览及永久清理
│   │   ├── Recording.tsx         # 详细内容记录状态查看与关闭
│   │   ├── GlobalPricing.tsx     # 全局默认 Token 单价配置
│   │   ├── UpgradeBackups.tsx    # 数据库升级备份清单查看
│   │   └── LaunchAtLogin.tsx     # 系统登录时启动设置
│   ├── ui/                       # Gateway 错误脱敏映射、长耗时操作状态与滚动条样式
│   └── fixtures/                 # 无头 UI 测试使用的内存态 Gateway 与系统登录项模拟
├── ext/cursor-byok-native/       # 独立 Cargo 工作区：进程内 Rust 桥接层
└── *.test.tsx                    # NSH 无头桌面集成测试用例
```

## 主执行路径

```text
用户操作 (NSH TSX)
  ──▶ DesktopGateway (App.tsx / src/shell/Desktop.tsx)
        ├── initializeCa() / setCursorEnabled(enabled)
        │     └── 生成本地 CA 证书 ──▶ 用户在系统信任根证书 ──▶ 启动 127.0.0.1 HTTPS 代理并写入 Cursor 设置
        ├── configureExternalApi(enabled, port, apiKey)
        │     └── SQLite 保存端口与自动启动状态 + 系统凭据存储保存密钥 ──▶ 监听 127.0.0.1:<port>/byok/v1/*
        ├── discoverChannel / saveChannel / channelGrants / testModel
        │     └── 渠道凭据存入系统凭据存储 ──▶ 模型目录拉取与受控连接测试
        └── snapshot() / overview(...) / callPage(...) / callAttempts(...)
              └── 订阅 onChange 事件驱动刷新，关窗暂停 UI 订阅，仅显式退出时调用 shutdown()
```

## 核心流程

### 1. Cursor 代理接管与本地根证书

1. 在「Cursor 模型」添加服务商渠道、勾选或手填模型 ID 并保存，按需执行文本、工具调用或图片输入测试。
2. 在「系统设置 → Cursor 接入」查看本地 CA 证书状态（`missing` / `invalid` / `untrusted` / `ready`）：
   - 证书缺失或损坏时点击「初始化证书」生成本地根证书；
   - 证书尚未受系统信任时，使用卡片上的全选按钮复制终端信任命令（应用从不自动写入剪贴板）并在系统中完成信任。
3. 根证书就绪后，打开底栏「Cursor 接管」开关：
   - 若证书尚未受信任时尝试打开开关，界面不会启动接管，而是自动跳转到「系统设置 → Cursor 接入」提示先完成证书信任；
   - 接管开启后，底栏状态按实况显示 `待验证`（代理已就绪，等待首次 Cursor 请求）、`已接入`（已观测并转发请求）或 `需信任证书`（运行期证书状态降级）。

### 2. 持久化外部 API（`/byok/v1/*`）

- 仅监听 `127.0.0.1`，独立于 Cursor 接管运行，暴露 `/models`、`/chat/completions`、`/responses` 和 `/messages`。
- 端口与启用状态持久化在本地数据库，独立访问密钥（32–128 位 `A–Z`、`a–z`、`0–9`、`_`、`-`）保存在系统凭据存储中。
- 已启用时下次启动应用自动恢复监听；若自动启动因端口占用或凭据不可用失败，卡片直接展示脱敏后的本地化错误提示。
- 点击「设置」可修改端口或轮换密钥（已有保存密钥时留空即可保留原密钥）；点击「停止」关闭监听并停用自动启动，同时保留已保存的端口与密钥以便随时重开。

### 3. Git 提交信息配置

- 在「系统设置 → Git 提交信息」选择已启用模型、配置自定义提示词（或恢复当前语言的内置提示词）及差异字符上限（1,000–40,000 Unicode 字符）。
- 仅用于接管开启后响应 Cursor 原生 Git 提交信息生成请求，不会更改全局默认模型。
