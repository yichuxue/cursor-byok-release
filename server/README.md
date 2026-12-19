# `cursor-server` · 内嵌本地网关库

`cursor-server`（Rust 库名 `cursor_server`）是内嵌在 Cursor BYOK NSH 桌面应用进程内的核心网关库，不再提供独立 CLI 可执行文件、Docker 容器或 `deployment.json` 只读部署清单。桌面端通过进程内原生扩展 `apps/desktop/ext/cursor-byok-native` 直接持有 `DesktopGateway` 与 `ControlService`，负责本地 CA 与受管 HTTPS 代理、Cursor 原生客户端 Agent 循环协议适配、四种上游模型协议转发、持久化本机外部 API（`/byok/v1/*`）、系统凭据存储与本地 SQLite 调用记录。

## 目录结构

以下行数统计为实测文件总行数（含空行，不含 `target/` 生成代码；生产行数已剔除文件名含 `test` 的测试模块，括号内标注总行数）：

```text
server/
├── Cargo.toml                  # 76 行：库清单（[lib] name = "cursor_server"），无独立 [[bin]]
├── migrations/                 # 35 个按序执行的 SQLx SQLite 迁移（至 1025_call_context_window.sql）
├── src/
│   ├── lib.rs                  # 18 行：公开模块导出与编译期版本常量
│   ├── config.rs               # 125 行：托管数据目录、SQLite 路径、系统凭据后端与超时参数
│   ├── error.rs                # 98 行：统一错误分类与 Connect / HTTP 状态映射
│   ├── app.rs                  # 4 行：导出 DesktopGateway、CursorStatus 与 ExternalApiState
│   ├── app/
│   │   ├── desktop.rs          # 497 行（含单测）：桌面网关生命周期、内部回环服务绑定与优雅关停
│   │   └── desktop/external.rs # 1,546 行（总 2,012 行）：持久化 /byok/v1/* 监听器、自动恢复与连接排空
│   ├── local_app/              # 2,407 行：本地 CA 根证书生成/信任检测、127.0.0.1 MITM HTTPS 代理与 Cursor 设置改写/还原
│   ├── control/                # 3,819 行（总 5,276 行）：进程内 ControlService（概览、渠道目录发现、多授权管理、模型三类测试、设置、诊断、导出与存储清理）
│   ├── api/                    # 7,675 行（总 9,800 行）
│   │   ├── cursor/             # Cursor HTTP / Connect 路由（AvailableModels、BootstrapStatsig、BidiAppend、RunInferenceSSE、WriteGitCommitMessage 与官方直通代理）
│   │   └── byok/               # 本机外部 API（/byok/v1/models、/chat/completions、/responses、/messages）鉴权、直通与跨协议投影
│   ├── cursor/                 # 11,477 行（总 11,771 行）
│   │   ├── protocol/           # Connect 帧编解码与 Prost Protobuf 绑定（编译 agent_v1.proto 与 run_inference.proto，并校验 aiserver_v1.proto 关键定义）
│   │   ├── transport/          # 请求 ID 校验、并发推理配额（InferenceBudget）、序号重放与上游客户端
│   │   ├── inference/          # 客户端原生 Agent 循环的单轮推理会话（BidiAppend 双向消息 + RunInferenceSSE 流）与子代理选模策略
│   │   └── services/           # BootstrapStatsig 注入、本地+官方模型目录合并、Git 提交信息生成、账户/兼容接口与默认直通（TabMode::Direct）转发
│   ├── calls/                  # 2,500 行（总 2,992 行）：渠道授权轮换取用、单次调用生命周期、取消仲裁与跨协议用量合并
│   ├── model/                  # 2,726 行：渠道与模型配置、请求投影、工具与 Gemini 图文结构、额外参数校验与 Token 估算
│   ├── provider/               # 6,102 行（总 7,502 行）：OpenAiChat、OpenAiResponses、Anthropic、Gemini 四个内置适配器、有界 8 MiB SSE 解析器与 ProviderRecorder
│   ├── network.rs + network/   # 729 行：连接池化 HTTP 客户端与出站代理封装
│   └── store/                  # 16,726 行（总 27,254 行）：SQLite 单实例锁、迁移前一致性备份与核验、系统凭据引用、调用与发送尝试事务、20 秒概览/热力图快照、百万行分页、脱敏导出与按时间清理
└── tests/                      # 集成测试套件（connect_wire、commit_message、error_lifecycle、external_api、gemini）
```

## 主执行路径与控制流

### 1. 桌面网关启动与进程内控制

```text
apps/desktop (NSH App.tsx)
  ──▶ cursor-byok-native (进程内 Rust 桥接)
        ──▶ DesktopGateway::open(data_dir, version, change_watch)
              ├── 1. 检查 desktop-instance.port 确认旧实例已退出
              ├── 2. Store::for_config ──▶ 获取单实例锁 ──▶ 迁移前自动备份并核验 ──▶ SQLite 就绪
              ├── 3. 绑定 127.0.0.1 内部回环业务端口（端口冲突自动改绑空闲端口并落库）
              ├── 4. CursorHarness::restore_if_enabled()（若上次开启接管且本地 CA 已受信任，自动恢复本地 HTTPS 代理与 Cursor 设置）
              ├── 5. DesktopGateway::auto_start_external_api()（若外部 API 处于启用态，读取保存的端口与系统凭据密钥恢复 127.0.0.1:<port> 监听）
              └── 6. 暴露进程内 ControlService（无 HTTP 管理端口），所有状态变更通过 watch::Sender 推送给 NSH UI
```

关闭桌面主窗口仅暂停前端 UI 订阅，不停止内部服务、Cursor 代理或外部 API；只有用户从托盘或菜单显式退出应用时才执行 `DesktopGateway::shutdown()`（还原 Cursor 代理设置、排空外部 API 连接、取消在途推理任务、等待记录器落库并关闭 SQLite 连接池）。

### 2. Cursor 原生客户端 Agent 接管路径

```text
Cursor 客户端
  │
  │ HTTPS (api2.cursor.sh 等受管域名)
  ▼
CursorHarness 本地 HTTPS 代理 (127.0.0.1:<proxy_port>, 动态签发受本地根证书信任的站点证书)
  │
  ▼
api::cursor::CursorApi (127.0.0.1:<service_port>)
  ├── ServerConfig / BootstrapStatsig ──▶ 注入 agent_host_local_loop = true（启用 Cursor 客户端原生 Agent 工具循环）
  ├── AvailableModels                 ──▶ 拉取/缓存官方模型目录 + 合并本地已启用 BYOK 模型（Gemini 标记 supports_agent = false）
  ├── BidiService/BidiAppend
  │   + InferenceService/RunInferenceSSE
  │     ├── 请求命中本地 BYOK 模型     ──▶ InferenceService (LocalRun) ──▶ calls 授权取用 ──▶ ProviderRouter (OpenAiChat / OpenAiResponses / Anthropic)
  │     └── 请求命中官方模型           ──▶ CursorProxy 原样转发至 Cursor 官方上游
  ├── AiService/WriteGitCommitMessage
  │     ├── 已配置 Git 提交生成模型    ──▶ CommitService 调用指定本地模型（OpenAiChat / OpenAiResponses / Anthropic / Gemini）
  │     └── 未开启提交生成模型         ──▶ CursorProxy 转发至 Cursor 官方服务
  ├── AgentService/RunSSE             ──▶ 本地令牌请求返回 Connect Unimplemented 并置位 editor_unsupported_mode（不回退服务端循环）
  └── Tab 补全与其他官方 RPC           ──▶ 默认按 TabMode::Direct 经 CursorProxy 直通 Cursor 官方上游
```

> 管理与配置完全通过进程内 `ControlService` 调用完成，不暴露任何 HTTP 管理端口或路由。

### 3. 四种内置协议与记录器边界

| 协议 (`ModelType`) | 上游端点 | Cursor 原生 Agent (`RunInferenceSSE`) | Cursor Git 提交信息 | 桌面三类模型测试 | 本机外部 API (`/byok/v1/*`) |
| --- | --- | --- | --- | --- | --- |
| **OpenAI Chat** | `/v1/chat/completions` | 支持 | 支持 | 文本 / 工具 / 图片 | 支持（直通或跨协议转换） |
| **OpenAI Responses** | `/v1/responses` | 支持 | 支持 | 文本 / 工具 / 图片 | 支持（直通或跨协议转换） |
| **Anthropic Messages** | `/v1/messages` | 支持 | 支持 | 文本 / 工具 / 图片 | 支持（直通或跨协议转换） |
| **Google Gemini** | `:generateContent` / `:streamGenerateContent` | 不支持（目录声明 `supports_agent = false`） | 支持 | 文本 / 工具 / 图片 | 支持（跨协议转换；`/chat/completions` 额外支持函数工具与思考签名往返） |

- **有界流式解析**：所有内置适配器与同协议直通共用 `provider/attempt/sse.rs` 有界解析器，单个 SSE 事件上限 **8 MiB**；同协议非流式或错误响应体上限 **16 MiB**；跨协议聚合输出最多 **4,096** 个内容/工具块、累计 **16 MiB**。损坏 JSON 或超限事件立即判败，不会被后续结束标记覆盖。
- **渠道授权轮换**：每个渠道可在系统凭据存储中保存最多 **32** 份授权（`grants`）。每次新调用按顺序轮用下一份已启用授权；目录拉取、排序与同一流重连不推进轮换；上游返回 `429` 或鉴权失败时直接记录该次尝试失败，**不自动切换另一份授权重发**。
- **调用与发送尝试原子落库**：`ProviderRecorder` 在同一 SQLite 事务中登记调用（含网关 `context_window_tokens` 与调用时四项单价快照）和发送尝试（含 `channel_grant_id`、`requested_output_tokens`、毫秒级时间线与发送阶段），终态一旦锁定不可被迟到取消或迟到事件改写。

### 4. 持久化本机外部 API（`/byok/v1/*`）

外部 API 仅绑定 `127.0.0.1:<port>`，生命周期与 Cursor 接管完全独立：

- **持久化与自动恢复**：监听端口（`0` 自动分配或 `1024`–`65535` 固定端口）与 `enabled` 状态保存在 SQLite；独立访问密钥（32–128 位 `[A-Za-z0-9_-]`）保存在操作系统凭据存储中。开启后下次启动应用自动恢复监听；点击「停止」关闭监听并停用自动启动，同时保留已保存的端口与密钥。
- **开放端点**：
  - `GET /byok/v1/models`
  - `POST /byok/v1/chat/completions`
  - `POST /byok/v1/responses`（不支持后台任务，仅允许省略 `background` 或显式传 `false`）
  - `POST /byok/v1/messages`
- **鉴权与资源限额**：所有请求均须携带 `Authorization: Bearer <密钥>` 或 `x-api-key`。监听器最多并发接收 **128** 条 HTTP/1 连接（请求头读取限 15 秒，请求体解析限 30 秒，响应连续写阻塞 30 秒断开）；三个推理端点与 Cursor 进程内推理共享 **64** 个并发调用名额（满额返回 `429`，不向供应商发送）。
- **公开模型名消歧**：按唯一公开模型名路由；存在同名冲突的模型在 `GET /byok/v1/models` 中隐藏，显式请求冲突名称在发送前返回 `409`，不依赖排序或默认模型消歧。
- **Gemini 原生能力**：外部 API 支持用户消息内嵌静态 PNG、JPEG、WebP 图片（发送前核验字节与像素预算）；`/byok/v1/chat/completions` 支持并行函数工具、`tool_choice`（`auto` / `none` / `required` / 指定函数）及思考签名回传；`/byok/v1/chat/completions` 与 `/byok/v1/responses` 支持 `json_object` 输出并在正常结束时校验 JSON 对象合法性。

## 验证与基准测试

在仓库根目录执行：

```bash
# 代码格式、严格 Clippy 与全工作区单元/集成测试
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked -p cursor-server --all-targets

# SQLite 迁移、备份与回滚专项测试
cargo test --locked -p cursor-server --lib store::migrations::

# SQLite 百万行查询与清理性能基准（单测默认 ignored，按需单独运行）
make check-history          # 百万条调用分页查询 P95
make check-history-metrics  # 百万条调用按指标过滤分页 P95
make check-history-exact    # 百万条调用精确调用 ID / 会话 ID 查询 P95
make check-overview         # 百万条调用概览与热力图聚合 P95
make check-cleanup          # 百万条记录存储清理预览与执行基准
```
