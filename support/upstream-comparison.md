# Cursor BYOK：Next、Enhanced 与本仓库架构对比

**结论：** 本仓库已收敛至**客户端原生 Agent 循环 + 单一 NSH 桌面端 + 本地 CA/HTTPS 受管代理 + 四个纯 Rust 内置协议适配器 + 持久化 `/byok/v1/*` 外部 API**。与 [Cursor-BYOK-Next](https://github.com/sandogeek/cursor-byok-next) 相同，网关只负责单轮模型推理（`BidiAppend` + `RunInferenceSSE`）与辅助接口（`AvailableModels`、`WriteGitCommitMessage`），将工具调用、文件读写、MCP、Skills 和子代理调度交还给 Cursor 原生客户端；同时吸收了 [Cursor-BYOK-Enhanced](https://github.com/kingchen95272025/cursor-byok-enhanced) 在子代理选模继承、连接预算与流式容错上的工程经验，并彻底移除了旧 GPUI 桌面、服务端 `RunSSE` 整轮引擎、Deno 插件、VSIX 选区扩展和独立 CLI 等冗余路径。

## 1. 运行时职责对比

```text
Cursor-BYOK-Next      Cursor 客户端 Agent 循环 ──▶ 本地 CA/代理 ──▶ 桌面单轮推理服务 ──▶ 上游供应商
Cursor-BYOK-Enhanced  Cursor 整轮任务请求      ──▶ 本地 TLS 代理 ──▶ 服务端整轮引擎编排工具与检查点 ──▶ 上游供应商
本仓库（当前架构）     Cursor 客户端 Agent 循环 ──▶ 本地 CA/代理 ──▶ NSH + 内嵌 cursor-server 单轮推理 ──▶ 四个内置 Rust 协议适配器
                                                                 ▲
                      其他本机 CLI / 工具 ───────────────────────┴── 持久化 127.0.0.1:<port>/byok/v1/*（独立生命周期与凭据）
```

| 架构维度 | Cursor-BYOK-Next（参考 `v0.1.7`） | Cursor-BYOK-Enhanced（参考 `v1.0.5` / `v1.0.6`） | 本仓库（当前收敛架构） |
| --- | --- | --- | --- |
| **桌面外壳与后端** | 桌面应用 + 本地代理 | 桌面外壳 + 随包独立引擎版本 | 单一 NSH TSX 桌面（`apps/desktop/`）+ 进程内 `cursor-byok-native` 直连 `cursor_server::control::ControlService`，无 HTTP 管理端口 |
| **Cursor 接管机制** | 信任本地 CA + 开启受管代理，可选独立 Agents Window（默认关闭） | 本地 TLS 代理 + 服务端整轮 `RunSSE` 编排与检查点恢复 | 「系统设置 → Cursor 接入」初始化并信任本地 CA + 底栏单一「Cursor 接管」开关；下发 `BootstrapStatsig`（`agent_host_local_loop = true`），单一编辑器入口 |
| **Agent 循环归属** | 客户端原生循环 | 服务端引擎编排工具往返与检查点屏障 | 客户端原生循环（`BidiAppend` + `RunInferenceSSE`）；旧 `RunSSE` 对本地令牌明确返回 `unimplemented` |
| **上游协议与扩展** | 内置供应商适配与目录声明 | 内置适配 + 插件模型桥接 | 四个纯 Rust 内置适配器（OpenAI Chat、OpenAI Responses、Anthropic Messages、Google Gemini），无外部脚本/Deno 运行时依赖 |
| **凭据安全与轮换** | 本地配置与单文件导入导出 | 本地配置存储 | API Key 与外部 API 密钥强制存入操作系统凭据存储（SQLite 仅存 UUID 引用）；单渠道最多 32 份授权按次轮换，失败不自动跨授权重发 |
| **辅助模型能力** | 原生提交信息、`grokk` 与辅助选模 | 代码评审与动作审批模型配置 | 原生 `WriteGitCommitMessage` 提交信息模型、提示词与差异上限配置（关闭时直通官方）；不介入工具动作自动审批 |
| **本机外部接口** | 辅助 CLI 桥接 | 无头桥接模式 | 持久化 `127.0.0.1:<port>/byok/v1/{models,chat/completions,responses,messages}`，支持开机/启动自动恢复监听，独立于 Cursor 接管 |
| **可观测性与治理** | 调用列表、缓存与费用摘要 | 轻量模式与目录同步 | 20 秒截止时间的概览/趋势/365 天热力图单快照、百万行分页、精确调用/会话联查、发送尝试毫秒时间线、脱敏 JSON 导出与 120 秒两步式按时间清理 |

## 2. 上游公开版本演进对照记录

以下公开版本时间均为 **2026 年北京时间（Asia/Shanghai，UTC+8）**，根据上游 GitHub Release、标签与固定提交整理，作为架构演进参考基线：

### 2.1 Cursor-BYOK-Next（`v0.1.0` → `v0.1.7`）

| 时间 | 版本 / 提交 | 主要变化 | 本仓库对应取舍 |
| --- | --- | --- | --- |
| 12-07 16:30 | [`v0.1.0`](https://github.com/sandogeek/cursor-byok-next/releases/tag/v0.1.0) | 工具动作 Auto-Review、联网搜索/抓取、图片生成与本轮参数保留 | 保留本轮推理强度与快速标记提取；不替用户自动审批工具动作 |
| 12-08 18:34 | [`v0.1.1`](https://github.com/sandogeek/cursor-byok-next/releases/tag/v0.1.1) | 原生 Gemini、本地提交信息、后台更新检查 | 内置原生 Gemini 适配器（支持外部 API、三类测试与 Git 提交；Cursor Agent 目录标为 `supports_agent = false`）与原生提交信息接管 |
| 12-09 15:22 | [`v0.1.2`](https://github.com/sandogeek/cursor-byok-next/releases/tag/v0.1.2) | 修复并行工具参数交错丢帧 | `api/byok/output.rs` 与 `provider/` 按序号严格对齐并行工具块，重复索引或未开启工具直接判败 |
| 12-10 12:20 | [`v0.1.3`](https://github.com/sandogeek/cursor-byok-next/releases/tag/v0.1.3) | 重做调用列表、筛选、缓存与费用摘要 | SQLite 虚拟列索引支撑百万行调用筛选、Token 加权缓存命中率与调用时单价快照 |
| 12-12 01:46 | [`v0.1.4`](https://github.com/sandogeek/cursor-byok-next/releases/tag/v0.1.4) | `grokk`、辅助选模、隐藏官方模型、子代理策略 | 实现客户端子代理选模解析（`cursor/inference/subagent_models.rs`），不引入独立 `grok` 启动器，保留官方模型共存 |
| 12-13 00:32 | [`v0.1.5`](https://github.com/sandogeek/cursor-byok-next/releases/tag/v0.1.5) | 拉取目录使用当前草稿值并展示能力声明 | [ChannelSpecs.tsx](../apps/desktop/src/screens/ChannelSpecs.tsx) 与 [discovery.rs](../server/src/control/discovery.rs) 展示当前草稿有效声明，不自动覆盖模型上限 |
| 12-14 19:10 → 12-16 17:15 | [`v0.1.6`](https://github.com/sandogeek/cursor-byok-next/releases/tag/v0.1.6) → [`v0.1.7`](https://github.com/sandogeek/cursor-byok-next/releases/tag/v0.1.7) | 改进上游代理与 `http.noProxy` 保留，恢复默认关闭的独立 Agents Window，新增单文件配置备份与回滚 | 保持单一编辑器代理接管并在关闭/退出时精确恢复原设置；数据库迁移前强制创建一致性备份并校验回滚 |

### 2.2 Cursor-BYOK-Enhanced（`v1.0.2` → `v1.0.6` / `engine-0.2.40`）

| 时间 | 版本 / 标签 | 主要变化 | 本仓库对应取舍 |
| --- | --- | --- | --- |
| 12-09 12:05 → 19:47 | [`v1.0.2`](https://github.com/kingchen95272025/cursor-byok-enhanced/releases/tag/v1.0.2) → [`v1.0.3`](https://github.com/kingchen95272025/cursor-byok-enhanced/releases/tag/v1.0.3) | 后台子代理收尾、取消隐式 Anthropic `xhigh` 默认档位 | 目录默认变体不隐式注入推理强度或开启思考（见 `cursor/services/model_catalog.rs` 单测） |
| 12-14 11:57 → 12-15 12:05 | `0.2.25` → [`v1.0.4`](https://github.com/kingchen95272025/cursor-byok-enhanced/releases/tag/v1.0.4) | 服务端 Agent Review 预算、图片卡片引用与目录排序稳定 | 全局模型排序与默认模型完全解耦（`ModelOrder.tsx`），默认模型不会打乱目录顺序 |
| 12-15 12:26 → 15:24 | `0.2.33` → [`v1.0.5`](https://github.com/kingchen95272025/cursor-byok-enhanced/releases/tag/v1.0.5) | Task / Multitask 同模型父参数继承与跨模型任务覆盖 | 在客户端循环的 `RunInferenceSSE` 会话与子代理选模中保留参数继承与覆盖语义 |
| 12-16 05:22 → 20:31 | `engine-0.2.35` → [`engine-0.2.37`](https://github.com/kingchen95272025/cursor-byok-enhanced/releases/tag/engine-0.2.37) | 空目录待机、体积裁剪与 HTTP/1.1 整轮任务重连修复 | 移除整轮 `RunSSE` 路径，在 `RunInferenceSSE` 单轮流上通过序号重放（`cursor/transport/replay.rs`）避免断线重连重复发送上游请求 |
| 12-17 19:29 → 12-18 16:17 | [`v1.0.6`](https://github.com/kingchen95272025/cursor-byok-enhanced/releases/tag/v1.0.6) → `engine-0.2.40` | 分开配置代码评审与工具审批；修复整轮检查点编码 | 客户端自行管理会话历史与官方模型切换，网关不再维护服务端检查点编码 |
