# Cursor BYOK · 工程验收与基准矩阵

本文汇总当前单一 NSH 桌面端（`apps/desktop/`）与内嵌网关库（`server/`）的自动化验证入口、子系统覆盖边界及本机性能基准。架构设计见 [DESIGN.md](../DESIGN.md)，术语见 [CONTEXT.md](../CONTEXT.md)。

## 1. 标准检查与验证入口

在仓库根目录执行：

| 命令 | 覆盖范围 |
| --- | --- |
| `make check` | 聚合全量检查：发行配置校验（`check-release.mjs`）、`.github/scripts/*.test.mjs`、`support/release` Python 单测、Rust 工作区 `cargo fmt` / 严格 `clippy` / 全量单测与集成测试、`apps/docs` 静态文档站类型/Lint/构建检查，以及 `make check-nsh`。 |
| `make check-nsh` | 校验 NSH CLI 与 `cursor-byok-native` 锁定的 `=nsh-core` 版本一致；对 `apps/desktop/ext/cursor-byok-native` 运行 `cargo fmt`、严格 `clippy` 与原生桥接集成测试；在 `apps/desktop` 运行 `nsh check`、`nsh test` 与 `nsh build`。 |
| `make check-appkit` | 在 macOS 图形会话中启动 820×558 点真实 AppKit 后台窗口，使用内存态夹具检查中、英、葡三语及浅色/深色外观下的四页导航与离线教程弹窗布局。 |
| `make check-history` / `check-history-metrics` / `check-history-exact` / `check-overview` / `check-cleanup` | 运行 SQLite 百万行调用分页、概览热力图聚合与存储清理基准（默认 ignored，按需执行）。 |
| `npm --prefix apps/docs run check` | 运行在线文档站的 Next.js 类型生成、`tsc --noEmit`、ESLint 与静态导出构建。 |

## 2. 子系统验证矩阵

### 2.1 Cursor 本地 CA 与受管 HTTPS 代理接管

| 模块路径 | 已验证行为与边界 |
| --- | --- |
| [local_app/](../server/src/local_app/mod.rs) | 本地根证书生成、状态判定（`missing` / `untrusted` / `ready` / `invalid`）、终端信任命令导出、动态站点证书签发、Cursor 代理配置原子写入与关闭/退出时还原。 |
| [app/desktop.rs](../server/src/app/desktop.rs) | 内部回环端口冲突自动回退绑定并更新持久化端口；旧实例存活检测（`desktop-instance.port`）；CA 未就绪时跳过启动恢复；观测到 `RunInferenceSSE` 置位 `editor_inference_observed`，收到本地令牌 `AgentService/RunSSE` 返回 Connect `unimplemented` 并置位 `editor_unsupported_mode`，Cursor 重启后重置观测状态。 |
| [api/cursor/handlers.rs](../server/src/api/cursor/handlers.rs) · [cursor/inference/](../server/src/cursor/inference/service.rs) | `BootstrapStatsig` 注入 `agent_host_local_loop = true`；`AvailableModels` 合并官方目录缓存与本地已启用模型（Gemini 固定 `supports_agent = false`，不能进入客户端 Agent 或子代理目录）；`BidiAppend` + `RunInferenceSSE` 单轮流式推理、序号校验、断线重连帧回放与官方模型透明直通。 |
| [cursor/services/commit_message.rs](../server/src/cursor/services/commit_message.rs) · [tests/commit_message.rs](../server/tests/commit_message.rs) | 接管开启且配置了提交信息模型时拦截 `WriteGitCommitMessage`（支持四种内置协议、自定义提示词与 1,000–40,000 Unicode 字符差异上限）；未开启提交模型时转发至 Cursor 官方服务。 |

### 2.2 四种内置协议适配器、渠道授权与模型测试

| 模块路径 | 已验证行为与边界 |
| --- | --- |
| [provider/](../server/src/provider/mod.rs) | OpenAI Chat、OpenAI Responses、Anthropic Messages 与 Google Gemini 四个内置适配器共用 8 MiB 单事件有界 SSE 解析器（[sse.rs](../server/src/provider/attempt/sse.rs)）；Responses 终帧按响应 ID 与输出位置核对增量快照；损坏 JSON 或超限分块立即判败。 |
| [control/discovery.rs](../server/src/control/discovery.rs) · [ChannelSpecs.tsx](../apps/desktop/src/screens/ChannelSpecs.tsx) | 拉取服务商模型目录并提取上下文窗口、输入/输出上限与图片支持声明；同一模型 ID 字段冲突时按未知处理；拉取不触发推理，保存渠道不覆盖模型上限。 |
| [control/grants.rs](../server/src/control/grants.rs) · [calls/authorization.rs](../server/src/calls/authorization.rs) | 单渠道最多 32 份授权，API Key 仅存于系统凭据后端（迁移 `1016`、`1017`）；新调用按序轮用已启用授权，目录拉取、重排与重连不推进轮换；失败不自动跨授权重试；停用或撤销立即阻止新请求并取消绑定在途调用。 |
| [control/service/model_tests.rs](../server/src/control/service/model_tests.rs) · [ModelTest.tsx](../apps/desktop/src/screens/ModelTest.tsx) | 45 秒超时的三类逐次确认测试：文本响应（非空且 ≤ 64 KiB）、工具调用（唯一一次 `byok_probe({"value":42})` 工具事件且 `tool_use` 结束，不执行本地工具）、图片输入（本机合成相邻异色四竖条 128×128 PNG，开启详细记录亦不落库保存图片或回答正文）。 |

### 2.3 持久化本机外部 API（`/byok/v1/*`）

| 模块路径 | 已验证行为与边界 |
| --- | --- |
| [app/desktop/external.rs](../server/src/app/desktop/external.rs) · [ExternalApi.tsx](../apps/desktop/src/screens/ExternalApi.tsx) | 仅绑定 `127.0.0.1:<port>`，端口与 `enabled` 状态持久化于 SQLite，32–128 位独立访问密钥存于系统凭据存储；启动时按 `enabled` 自动恢复监听（固定端口冲突时绝不改绑其他端口并展示脱敏错误）；停止时排空连接并保留端口与密钥；与 Cursor 接管开关独立。 |
| [api/byok/](../server/src/api/byok/mod.rs) · [tests/external_api.rs](../server/tests/external_api.rs) | 开放 `/models`、`/chat/completions`、`/responses`（拒绝 `background: true`）与 `/messages`；强制 `Bearer` / `x-api-key` 鉴权；128 条 HTTP/1 连接上限与 64 个共享并发推理名额（满额返回 `429`）；公开模型名冲突在 `/models` 隐藏并在推理前返回 `409`；上游非成功响应附加 `x-should-retry: false` 且隐藏原始错误正文。 |
| [provider/gemini.rs](../server/src/provider/gemini.rs) · [tests/gemini.rs](../server/tests/gemini.rs) | 外部 API 支持 PNG / JPEG / WebP 内嵌图片格式与像素预算核验；外部 Chat 支持并行函数工具、`tool_choice` 与思考签名往返；外部 Chat 与 Responses 支持 `json_object` 输出校验。 |

### 2.4 存储、百万行查询、脱敏导出与 NSH 桌面交互

| 模块路径 | 已验证行为与边界 |
| --- | --- |
| [store/migrations.rs](../server/src/store/migrations.rs) · [UpgradeBackups.tsx](../apps/desktop/src/screens/UpgradeBackups.tsx) | 35 项按序 SQLx 迁移（至 `1025_call_context_window.sql`）；跨版本升级前创建一致性备份并校验模型、渠道、默认项与记录数，失败回滚且不替换为空库。 |
| [store/overview.rs](../server/src/store/overview.rs) · [Overview.tsx](../apps/desktop/src/screens/Overview.tsx) | 概览汇总、最多 1,440 桶趋势与 365 天 UTC 热力图共用单次只读快照与 20 秒总截止时间；SQLite 虚拟列区分未知（`—`）、零（`0`）与不完整小计（`*`）；缓存命中率按已知样本 Token 加权。 |
| [store/call_page.rs](../server/src/store/call_page.rs) · [store/call_export.rs](../server/src/store/call_export.rs) | 概览指标卡与调用明细跨页范围对齐；支持综合搜索及调用 ID / 会话 ID 精确匹配；单快照脱敏 JSON 导出（上限 100,000 条调用、每条 100 次尝试、单条 256 KiB、总计 64 MiB，写临时文件同步后原子替换）。 |
| [store/storage.rs](../server/src/store/storage.rs) · [Storage.tsx](../apps/desktop/src/screens/Storage.tsx) · [Recording.tsx](../apps/desktop/src/screens/Recording.tsx) | 详细记录仅提供状态查询与确认关闭（不影响在途调用与历史记录）；按时间清理须先生成只读预览，120 秒内二次确认且范围内无在途调用/追踪才允许删除。 |
| [apps/desktop/](../apps/desktop/README.md) · [support/appkit/](appkit/run.mjs) | 后台静默启动与偏好 1 秒有界读写；关窗驻留托盘、显式退出才关闭网关；所有敏感命令与 ID 仅提供显式全选，不自动写系统剪贴板；三语 × 浅深色 820×558 最小窗口布局检查。 |

## 3. 存储与桌面性能基准参考（macOS arm64）

以下指标来自 macOS arm64 本机基准套件（对应 `Makefile` 中的 `check-history*`、`check-overview`、`check-cleanup` 与 `support/appkit/run.mjs --benchmark`）：

| 基准项 | 负载与采样方法 | 本机实测基线 |
| --- | --- | --- |
| **百万条调用分页查询**（`make check-history*`） | 1,000,000 条历史记录，普通（12 组）、按指标（6 组）、精确 ID（8 组）各预热 2 次后采样 20 次取 P95 | 普通首屏 **6.6–8.4 ms**、第 1,000 页 **67.1–71.4 ms**、最慢组合筛选 **171.8–181.6 ms**；按指标最慢 **120.4 ms**；精确 ID **0.23 ms** |
| **AppKit 四页导航时延** | 820×558 点英文浅色窗口（内存夹具），预热 2 轮后每页采样 20 次取点击至下一帧布局回调 P95 | 调用明细 **35.1 ms**、Cursor 模型 **29.3 ms**、系统设置 **36.5 ms**、数据概览 **29.2 ms** |
