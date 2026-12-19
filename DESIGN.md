# Cursor BYOK · 系统架构设计

**结论：** 本仓库已收敛为单一 NSH 桌面应用架构（`apps/desktop/` + 进程内桥接 `ext/cursor-byok-native` + 内嵌网关库 `server/`）。应用通过本地根证书与 `127.0.0.1` 受管 HTTPS 代理注入 `BootstrapStatsig`（`agent_host_local_loop = true`），由 Cursor 客户端在本地驱动原生 Agent 循环，并通过 `AvailableModels`、`BidiAppend` + `RunInferenceSSE` 与 `WriteGitCommitMessage` 接入本地渠道模型；同时提供与接管开关解耦、端口与启用态持久化的本机外部 API（`/byok/v1/*`）。所有过渡期与旧架构路径（GPUI、服务端 `RunSSE` 整轮循环、Deno 插件、`semble-core` 本地检索、独立 CLI / Docker / `deployment.json`、`grok`、VSIX 选区扩展与手动差异评审弹窗）均已彻底移除。

术语定义见 [CONTEXT.md](CONTEXT.md)，验证与基准记录见 [工程验收矩阵](support/verification.md)，同源分支取舍见 [上游对比](support/upstream-comparison.md)。

## 1. 仓库目录即架构

以下行数统计均为当前代码库实测总行数（含空行，不含 `target/`、`node_modules/`、`.next/`、`out/` 等构建产物；标注“生产”者已排除文件名或路径含 `test` 的测试代码）：

```text
cursor-byok/
├── apps/
│   ├── desktop/                         # 唯一桌面应用（纯 NSH TSX + 进程内 Rust 原生扩展）
│   │   ├── App.tsx                      # 5 行：创建应用级原生 Gateway 并挂载 Application 外壳
│   │   ├── nsh.json                     # 22 行：应用身份（dev.cursorbyok.desktop）、窗口约束与能力声明
│   │   ├── theme.json                   # 浅色/深色语义主题令牌
│   │   ├── locales/{zh,en,pt}.yml       # 简体中文、英语、巴西葡萄牙语三语词表（各约 718 行）
│   │   ├── src/
│   │   │   ├── shell/                   # 819 行：Application（托盘与显式退出）、Desktop（导航与快照订阅）、StatusBar（接管开关与状态）、UserGuide（离线三步指南）、Build
│   │   │   ├── screens/                 # 5,834 行：Overview、Calls、CallAttempts、CallIdentifiers、CallExport、Models、ChannelForm、ChannelGrants、ChannelSpecs、ModelTest、ModelLimitsForm、ModelPricingForm、ModelBatch、ModelOrder、Settings、ExternalApi、CommitSettings、GlobalPricing、Storage、Recording、Diagnostics、UpgradeBackups、LaunchAtLogin
│   │   │   ├── ui/                      # 78 行：脱敏错误映射（GatewayError）、异步操作锁（Operation）、滚动条（Scrollbar）
│   │   │   └── fixtures/                # 1,236 行：无头 UI 与 AppKit 布局检查使用的内存态 Gateway 夹具
│   │   ├── ext/cursor-byok-native/      # 独立 Cargo 工作区：NSH <-> cursor_server 进程内 Rust 桥接层
│   │   │   └── src/                     # 生产 3,743 行 + 集成测试 12,610 行
│   │   └── *.test.tsx                   # 无头桌面交互与多语言布局测试
│   └── docs/                            # Next.js + Fumadocs 静态用户手册站点（中英双语 .mdx / .en.mdx）
├── server/                              # 内嵌 Rust 网关库（cursor_server），无独立 [[bin]]
│   ├── migrations/                      # 35 个按序执行的 SQLx SQLite 迁移（至 1025_call_context_window.sql）
│   ├── src/                             # 生产 55,953 行（含内联与子测试文件共 72,714 行）
│   │   ├── app/                         # 生产 1,550 行：DesktopGateway 生命周期、内部业务监听与持久化 ExternalApi 控制器
│   │   ├── local_app/                   # 2,407 行：本地 CA 管理、127.0.0.1 MITM HTTPS 代理（hudsucker/rcgen）与 Cursor 设置原子写入/还原
│   │   ├── control/                     # 生产 3,819 行：进程内 ControlService（无 HTTP 管理端口）
│   │   ├── api/                         # 生产 7,675 行：api::cursor（Cursor RPC 路由与官方代理）+ api::byok（/byok/v1/* 协议网关）
│   │   ├── cursor/                      # 生产 11,477 行：Connect/Protobuf 编解码、并发预算、RunInferenceSSE 单轮会话、模型目录合并与 Git 提交服务
│   │   ├── calls/                       # 生产 2,500 行：渠道授权轮换、单次调用执行、取消仲裁与用量合并
│   │   ├── model/                       # 2,726 行：渠道/模型结构、跨协议消息与工具投影、额外参数白名单与 Token 估算
│   │   ├── provider/                    # 生产 6,102 行：OpenAiChat、OpenAiResponses、Anthropic、Gemini 适配器、8 MiB 有界 SSE 解析与 ProviderRecorder
│   │   ├── network.rs + network/        # 729 行：连接池化 HTTP 客户端与出站代理支持
│   │   └── store/                       # 生产 16,726 行：SQLite 单实例锁、迁移自动备份与核验、系统凭据存储、20 秒概览/热力图快照、百万行分页、脱敏导出与两步清理
│   └── tests/                           # 协议帧、Git 提交、错误生命周期、外部 API 与 Gemini 集成测试
├── protocols/cursor/                    # 7 份 Cursor Protobuf 契约文件（共 61,697 行；prost-build 编译 agent_v1.proto 与 run_inference.proto，并校验 aiserver_v1.proto 的 Bidi/ErrorDetails 定义）
├── site/                                # 静态产品下载介绍页（自动读取 OSS 更新清单）
└── support/
    ├── appkit/                          # macOS AppKit 真实后台窗口布局与导航时延检查
    ├── release/                         # OSS 更新包构建、签名、验签、离线依赖证据与发布脚本
    ├── verification.md                  # 工程验收与基准矩阵
    └── upstream-comparison.md           # Next、Enhanced 与本仓库架构对比
```

### 已移除的旧模块与过渡路径

| 已删除路径 / 概念 | 移除原因与当前替代方案 |
| --- | --- |
| GPUI 桌面端（原 `apps/desktop/Cargo.toml`、`src/pages/`、`gpui-kit`） | 桌面端统一收敛到单一 NSH 应用（`apps/desktop/`），不再维护双桌面技术栈或过渡期退役清单（`support/retirement.md` 已删除）。 |
| 服务端整轮 Agent 循环（原 `server/src/cursor/{run,compile,checkpoint}/` 及 `.agents/skills/cursor-prefix-stability/`） | 改为注入 `agent_host_local_loop = true` 使用 Cursor 原生客户端 Agent 循环；`AgentService/RunSSE` 对本地令牌明确返回 Connect `unimplemented`。 |
| Deno 插件运行时（原 `server/plugins/`、`server/src/plugin/`） | 收敛为四个高可靠纯 Rust 内置协议适配器（`OpenAiChat`、`OpenAiResponses`、`Anthropic`、`Gemini`）与渠道多授权轮换。 |
| 本地向量检索（原 `crates/semble-core/`） | 代码库索引与语义搜索直接沿用 Cursor 官方原生索引服务，网关不再内嵌本地 tree-sitter / 向量索引。 |
| 独立 CLI / 容器 / 清单部署（原 `cursor-server` 二进制、`Dockerfile`、`deployment.json`、`grok`、`review`、`migrate-credentials`） | `cursor-server` 收敛为纯内嵌库 crate；本机工具统一通过桌面端持久化的 `127.0.0.1:<port>/byok/v1/*` 外部 API 接入。 |
| VSIX 选区扩展与手动差异弹窗（原 `apps/cursor-extension/`、`sendSelection`、手动粘贴 `git diff` 评审/提交弹窗及 `support/cursor-compatibility.md`） | Cursor 通过本地 CA + HTTPS 代理直接在原生模型选择器与原生 Git 提交按钮中使用已启用模型，无需双端配对码或额外 VSIX 扩展。 |

## 2. 主执行路径与所有权边界

```text
┌────────────────────────────────────────────────────────────────────────────────────────┐
│                           Cursor 客户端（用户原有账号可并存）                              │
│   原生 Agent 工具循环 · 文件编辑 · 终端 · MCP · Skills · 模型选择器 · 原生 Git 提交按钮    │
└───────────────────────────────┬─────────────────────────────────────────▲──────────────┘
                                │ HTTPS (api2.cursor.sh 等 Cursor 域名)     │
                                ▼                                         │
┌─────────────────────────────────────────────────────────────────────────┴──────────────┐
│                     Cursor BYOK 桌面进程 (NSH + cursor-byok-native)                     │
│                                                                                        │
│  [1] NSH UI (src/shell + src/screens) ◀── watch::Sender 事件驱动快照 ──▶ ControlService  │
│        │                                                                   │           │
│        │ initializeCa / setCursorEnabled                                   │           │
│        ▼                                                                   ▼           │
│  [2] CursorHarness (local_app/)                                    Store (SQLite +     │
│        ├─ 本地根证书生成 & 系统钥匙串/证书库信任检测                   OS 凭据存储)      │
│        ├─ 改写/还原 Cursor 代理配置                                        ▲           │
│        └─ 127.0.0.1 MITM HTTPS 代理 ──▶ CursorApi (127.0.0.1:<service_port>)│           │
│             ├─ BootstrapStatsig ──▶ 注入 agent_host_local_loop = true      │           │
│             ├─ AvailableModels  ──▶ 官方目录缓存 + 本地已启用 BYOK 模型合并  │           │
│             ├─ BidiAppend + RunInferenceSSE                                │           │
│             │    ├─ 本地 BYOK 模型 ──▶ InferenceService ──▶ calls 授权轮换 ─┼──┐        │
│             │    └─ 官方模型       ──▶ CursorProxy 直通官方上游             │  │        │
│             └─ WriteGitCommitMessage                                       │  │        │
│                  ├─ 已选提交模型   ──▶ CommitService ──────────────────────┼──┤        │
│                  └─ 关闭           ──▶ CursorProxy 直通官方上游             │  │        │
│                                                                            │  │        │
│  [3] 持久化外部 API (127.0.0.1:<ext_port>/byok/v1/*)                       │  │        │
│        ▲   GET /models · POST /chat/completions · /responses · /messages   │  │        │
│        │   独立 Bearer / x-api-key 鉴权 · 128 连接上限 · 共用 64 并发名额 ──┼──┤        │
│  其他本机 CLI / 工具                                                       │  ▼        │
│                                                                      ProviderRouter    │
│                                                                      + ProviderRecorder│
└────────────────────────────────────────────────────────────────────────────┼───────────┘
                                                                             │ HTTPS / HTTP
                                                                             ▼
                       用户配置的上游模型供应商（OpenAI Chat · Responses · Anthropic · Gemini）
```

## 3. 核心状态机与并发边界

### 3.1 本地 CA 与 Cursor 接管生命周期

| 本地 CA 状态 (`caState`) | 接管开关 (`cursorEnabled`) | 观测标记 (`editor_inference_observed`) | 界面展示状态 | 运行期行为与边界 |
| --- | --- | --- | --- | --- |
| `missing` / `invalid` | `false` | `false` | **未开启**（设置卡显示未生成/无效） | 不启动代理，不修改 Cursor 设置；点击底栏开关会拦截并跳转至「系统设置 → Cursor 接入」提示先初始化并信任证书。 |
| `untrusted` | `false` | `false` | **未开启**（设置卡展示终端信任命令） | 根证书已保存在本机 `ca/` 目录，等待用户在终端执行信任命令并刷新；应用绝不自动写系统剪贴板。 |
| `ready` | `false` | `false` | **未开启**（设置卡提示可开启底栏开关） | 证书已受系统信任，随时可一键开启接管。 |
| `ready` | `true` | `false` | **待验证** | 启动 `127.0.0.1` HTTPS 代理并原子写入 Cursor 代理设置；应用重启时若开关原本开启且 CA 仍为 `ready`，自动恢复代理监听。 |
| `ready` | `true` | `true` | **已接入** | 本次接管周期内已完成至少一次本地 BYOK `RunInferenceSSE` 推理输出；Cursor 进程全部退出重启或重新切换开关时重置为 `false`。 |
| `untrusted` / `invalid`（运行中降级） | `true` | 任意 | **需信任证书** | 界面告警根证书状态降级，提示前往系统设置修复信任或重新初始化。 |

- **关窗与显式退出区分**：关闭桌面主窗口仅销毁前端视图订阅，网关内部回环服务、Cursor HTTPS 代理和外部 API 继续在系统托盘后台驻留；点击托盘「退出」或系统退出命令才调用 `DesktopGateway::shutdown()`，还原 Cursor 代理配置并排空连接。

### 3.2 持久化外部 API（`/byok/v1/*`）状态矩阵

| 持久化开关 (`enabled`) | 运行态 (`running`) | 监听端口 (`listening_port`) | 触发时机与行为 |
| --- | --- | --- | --- |
| `false` | `false` | `None` | 初始状态或用户点击「停止」后：停止 `127.0.0.1` 外部监听（在途连接最多排空 3 秒，已开始流直接断开并记为 `cancelled`），**保留** SQLite 中的 `configured_port` 与系统凭据存储中的访问密钥以便随时重开。 |
| `true` | `true` | `Some(port)` | 用户在「启动 / 设置」确认，或应用启动执行 `auto_start_external_api()` 成功：仅绑定 `127.0.0.1:<port>`（留空则绑定随机非特权端口，固定端口被占用时**绝不自动改绑其他端口**）。 |
| `true` | `false` | `None` | 应用启动自动恢复时遇到固定端口被占用或系统凭据存储未解锁：`last_error` 记录脱敏错误并在「系统设置 → 外部 API」卡片直接提示用户修复或改配。 |

- **与 Cursor 接管解耦**：开关底栏「Cursor 接管」、重启 Cursor 或关闭主窗口均不影响外部 API 监听。
- **并发与超时隔离**：外部 API 最多并发处理 **128** 条 HTTP/1 连接（请求头读取 15 秒、JSON 请求体读取与解析 30 秒、连续响应写阻塞 30 秒），三个推理 POST 路由与 Cursor 推理共享 `InferenceBudget` 的 **64** 个并发名额（满额立即返回 `429`，不发往上游）。

### 3.3 调用、发送尝试与取消持久化不变量

```text
登记调用 (llm_calls: running, 快照 context_window_tokens + 调用时四项单价)
  ──▶ 取用渠道轮换授权 (channel_grant_id, 停用/撤销立即阻断)
        ──▶ 创建发送尝试 (llm_call_attempts: attempt_no, requested_output_tokens)
              ├── 发送前失败 / 取消 ──▶ 清除未发出的 requested_output_tokens，记录 before_send（确认未向供应商发出）
              └── 开始 HTTP 发送 (send_started)
                    ├── 收到响应头 (response_received, 记录 HTTP 状态与首次上报的 response_model)
                    ├── 有界 SSE 流解析（单事件 ≤ 8 MiB）──▶ 用量变化时去重落库（临时写库失败内存保留增量，后续事件/结束时重试）
                    └── 终态锁定（completed / error / cancelled，排队写库前原子锁定，迟到取消不可篡改已锁定的超时或错误）
```

- **单流重连 vs 新生命周期**：同一 `request_id` 在 `RunInferenceSSE` 存活期内断线重连只会回放已缓冲帧并继续订阅原 `LocalRun`，不会再次取用授权或向供应商重复发送；进程重启后旧请求已终结（残留 `running` 行在重开数据库时统一标为 `interrupted`），客户端再次发起视为全新调用。
- **取消写库预算**：执行器中断上游请求后最多等待 **2 秒**确认取消状态落库；仅在遇到 SQLite 错误时按 25 ms、100 ms 退避重试（含首次最多 3 次），绝不重发上游模型请求。

### 3.4 Token 统计、虚拟列索引与单价快照

`llm_calls` 通过 SQLite 虚拟列（迁移 `1020`、`1022`、`1023`）在写入时自动维护可计入标记与聚合值，不回填猜测历史未知字段：

| 单次调用记录状态 | `accounted_tokens` | `has_measured_tokens` | `incomplete_total` | 概览与热力图展示 |
| --- | ---: | ---: | ---: | --- |
| 所有用量字段均未知 | `0` | `0` | `1` | `—` |
| 明确上报总量为 `0` | `0` | `1` | `0` | `0` |
| 缺记录总量，仅上报缓存读取 `5`（缺非缓存输入或输出） | `5` | `1` | `1` | `5*` |
| 记录总量已知（或非缓存输入与输出均已知） | 实际合计值 | `1` | `0` | 精确数值（无 `*`） |

- **20 秒共享读取截止时间**：桌面「数据概览」在单个只读快照与 20 秒总预算内同时读取汇总卡片、最多 1,440 桶趋势图及最近 365 个 UTC 日活跃热力图；超时或视图取消时通过 SQLite 进度回调立即中断扫描并安全回收连接。
- **缓存命中率加权计算**：仅纳入 `uncached_input` 与 `cache_read` 同时已知的调用，按 Token 总量加权计算 `cache_read / (cache_read + uncached_input)`，不对单次百分比求算术平均。
- **数据安全与两步清理**：数据库每次跨版本迁移前先创建一致性备份并校验模型、渠道、默认项和历史计数，核验失败立即回滚并停止启动；统计清理必须先执行只读预览，在 120 秒有效期内二次确认且范围内无在途调用/追踪时才执行删除。
