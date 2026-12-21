# 移植记录：agent local loop

上游实现：`cursor-byok/server/src/cursor/inference/` + `server/src/api/cursor/` + `server/src/cursor/services/` + `server/src/plugin/{worker,registry,wire}.rs`。
本移植：`apps/desktop/src/{loop_service,backend,protocol,model,provider,plugins/{worker,host,wire}}.rs`。

范围只有一件事：**让 Cursor 的 local loop 在本机 Magpie 模型上跑起来**。读走 `InferenceService/RunInferenceSSE`，写走 `BidiService/BidiAppend`。不做 engine、checkpoint、工具执行，也不接管 `AgentService/Run*`。

## 目录映射

```text
cursor-byok/server/src/                         apps/desktop/src/
├── cursor/inference/service.rs                 loop_service/inference/   1316  按 request_id 路由 Local/Upstream（`mod.rs`；`tests.rs` 854 行）
├── cursor/inference/…（无对应上游）             loop_service/response_info.rs 230  事件流 → canonical assistant 消息（`response_info` 帧）
├── cursor/inference/…（无对应上游）             loop_service/model_vendor.rs 261 插件模型 → 客户端白名单 vendor / prompt_version / 家族位
├── cursor/inference/…（无对应上游）             loop_service/handshake.rs     66 RunReady 模式表（agent_mode_configs）
├── cursor/inference/project.rs                 loop_service/project.rs     537  InferenceStreamRequest → ModelRequest
├── cursor/inference/output.rs                  loop_service/output.rs       88  可重放的 Connect 帧广播
├── cursor/inference/overflow.rs                loop_service/overflow.rs     26  context overflow 分类
├── cursor/inference/subagent_models.rs         loop_service/subagent_models.rs 109  Task 模型解析
├── cursor/protocol/connect.rs                  protocol/connect.rs         209  Connect 5 字节帧
├── cursor/protocol/json.rs                     protocol/json.rs            104  prost JSON
├── cursor/protocol/proto.rs                    protocol/proto.rs            56  agent.v1 + run_inference
├── plugin/wire.rs                              plugins/wire.rs             320  按需 SDK JSON 投影 / ModelEvent
├── plugin/worker.rs                            plugins/worker.rs          1319  JSONL 进程传输（能力见 host_calls.rs）
├── plugin/registry.rs 的能力调用               plugins/host_calls.rs       486  fetch / stream / readRequest / 协议适配器
├── plugin/registry.rs live 目录                plugins/catalog_cache.rs    196  TTL 缓存、失败保留旧目录、按资源失效
├── plugin/registry.rs stream_model             plugins/host.rs            1712  Magpie invoke + 登记 Arc<ModelInvocation>
├── plugin/sdk/protocol/*.ts                    plugins/adapters/          3763  Chat / Responses / Anthropic
├── api/cursor/handlers.rs                      backend/mod.rs              628  路由、`PROVIDED_PATHS` 白名单、RunInferenceSSE、BidiAppend
├── api/cursor/proxy.rs                         backend/proxy.rs            276  只转发 *.cursor.sh HTTPS
├── cursor/services/account.rs                  backend/account.rs          917  本地 token / 已确认 Free → Ultra stub
├── cursor/services/analytics.rs                backend/analytics.rs        157  Statsig agent_host_local_loop
├── cursor/services/auto_review                 backend/auto_review/{mod.rs,system_one.rs,tests.rs} 本地 BYOK Auto-Review（`AiService/ClassifyAgentAutoReview`，含 System One / Decisions 路径）
├── cursor/services/server_config.rs            backend/server_config.rs     40  http2_config=FORCE_ALL_DISABLED
├── cursor/services/compatibility.rs            backend/compatibility.rs     71  空 unary stub（三个元数据 RPC 合一）
├── cursor/services/model_catalog.rs            backend/catalog.rs          616  Magpie 并入 picker
├── cursor/services/knowledge/store.rs           loop_service/knowledge.rs   509  md + meta.json、journal、两锁分工与 RunReady 投影
└── cursor/services/knowledge/{mod,sync}.rs      backend/knowledge.rs        738  上游优先 RPC、journal 回放与完整列表镜像
```

行数为 `wc -l` 实测，含测试和空行、不含生成代码。proto 由 `apps/desktop/build.rs` 从 `protocols/cursor/{agent_v1,run_inference}.proto` 编译；`aiserver_v1.proto` 不全量编译（重复消息名），Bidi / IsConnected 手写，schema 用字符串断言守住。

生成产物发布在 `apps/desktop/src/protocol/.generated/{agent,aiserver}.v1.rs`，`proto.rs` 直接 `include!` 这两个稳定路径。不用 `OUT_DIR`：`target/…/build/<crate>-<hash>/out` 的 hash 每次重建都会变，且共享构建缓存会回收旧目录，编辑器里打开的标签页就指向已消失的文件。`.generated/` 是构建输出、被 git 忽略，内容不变时不重写，所以正常构建不会脏工作区；要重新生成就 `touch apps/desktop/build.rs && cargo check -p nsh-app-cursor-byok-next`。

## 主路径

```text
Cursor agent-host（managed-local）
├── BidiAppend(RunInferenceClientMessage)
│   └── InferenceService.begin(request_id)
│       ├── plugin: / 已配置 Magpie → Local Run + serve()
│       └── 官方模型 → Upstream，原样转发
└── RunInferenceSSE(BidiRequestId)
    ├── Local → OutputHub 重放 Connect 帧
    └── Upstream → 官方 HTTPS

Local serve()
├── RunRequest → RunReady（vendor / summarization / subagent / 本地 rules；`accepts_client_heartbeat=true`）
│   └── `resolved_model` = 本 Run 的插件 id（Task 显示名已在 begin 解析）；`routed_model_display_name` = 插件 displayName
├── 10s 定时 → `emit_live` 推送空 `RunInferenceHeartbeat`（不进重放历史），保活 Cursor `StallDetector`
├── InvokeModel → PluginHost.stream_model → 登记 Arc<ModelInvocation>
│                  → QuickJS 插件 VM 里的 Magpie provider.invoke（仅 providerId / model / resource）
│                  → protocol.stream → Rust 适配器从登记项读核心请求 → HTTP/SSE
│                  → ModelEvent → InferenceStreamResponse
├── CancelInvocation / FinishRun → CancellationToken
├── 从未订阅的本地 Run → 30s 握手超时后按断开清理（取消 invocation、关输出、删 route）
├── 最后读流断开 → 300s 重连宽限期；超时取消 Run / 插件 HTTP 并释放输出
├── ResolveSubagentModels → 已配置 Magpie hash
├── Auto-Review（配置了系统设置里的 BYOK 分类器模型时生效）
│   ├── catalog.available_models → `AvailableModel.supports_smart_mode_classifier = Some(true)`
│   ├── RunReady.prompt_model_metadata → `smart_mode_classifier_mode = true`、`shadow_mode = false`、`invoked_files = true`
│   └── AiService/ClassifyAgentAutoReview
│       ├── 未设置（关闭） → 透明转发官方 *.cursor.sh
│       └── 已设置模型 id → 按模型 `context_window` 裁剪 `invoked_files` 并仅对 shell 动作附带 `DELETE_CHECK_INSTRUCTIONS`；生成模型走 `ProviderStore::stream_model`，System One 决策模型走 `ProviderStore::decide_model`（抽离 `trusted_auto_run_policy` 并按规则存在性动态开放 `trusted_block_instruction`；均记 `CallRecorder`；超时/缺失按 fail-closed 返回 `SmartModeClassifierError`）
└── Commit Message（配置了系统设置里的 BYOK 生成模型时生效）
    └── AiService/WriteGitCommitMessage
        ├── 未设置（关闭） → 透明转发官方 *.cursor.sh
        └── 已设置模型 id → 拼接 `ExplicitContext` + 最多 8 条 `previous_commit_messages` + 按 `context_window` 裁剪的 `diffs`，走 `ProviderStore::stream_model`（`Reasoning::Off`，`30s` 超时，记 `CallRecorder`），剥离代码围栏后返回 `WriteGitCommitMessageResponse`
```

`Plugins::new` / `Harness::new` 共用一个 `PluginHost`。同步构造运行在引擎线程，没有 Tokio 上下文，不启动异步任务；首次 `snapshot()` / `status()` / `set_enabled()` 启动 backend。backend 绑 `127.0.0.1:0` 后 `set_backend_addr`。App.test.tsx 走 mock host，不启真实 backend。

## 差异清单

| # | 主题 | 上游 | nsh 版 | 原因 |
|---|---|---|---|---|
| 1 | Provider | 内置 OpenAI/Anthropic HTTP + Magpie | Magpie `provider.invoke` + 宿主协议适配器 | AGENTS.md：不做 engine；标准协议在 `plugins/adapters/`，见 `PLUGIN_PROTOCOL_ADAPTERS.md` |
| 2 | AgentService/Run* | 有 RunSSE handler + RunEngine | 不进白名单，无 handler | backend loop 需要 engine；local loop 拒绝的 turn 必须仍可达官方 |
| 3 | 知识库 | 上游优先 + 本地 md 镜像 + journal 回放 | 同步策略相同；`RunReady.non_file_rules` 从同一规则存储投影，带规则 id 与 `USER` 来源 | Cursor 云端全局 / 团队规则不属于 KnowledgeBase memories，不能当作本地目录缺失的回归；读失败返回空列表，不阻断 RunInference |
| 4 | WriteGitCommitMessage | 可配本地模型生成 | `catalog.json` 保存 `commitMessageModel`；关闭时转发官方，开启时本地流式生成（见 §45） | 复用 `CatalogSettings` 与 `ProviderStore` / `CallRecorder`，不再另建独立配置存储 |
| 5 | 模型目录 | SQLite 内置模型 + 插件模型 merge | 只 merge Magpie | 没有内置模型表 |
| 6 | 调用记录 | CallRecorder + SQLite | `calls/` + Magpie 首个 HTTP 观测 | 见 `MODEL_CALLS.md`；只记录本地 Magpie，不记录官方模型 |
| 7 | Free entitlement 缓存 | Stripe 失败时回落已确认的 free | `FreeAccountCache` 按 Bearer token SHA-256 摘要在内存缓存已确认的个人 Free 账号（上限 64 条，不落盘、不存明文）；Stripe 5xx 或不可达时回落 Ultra stub（401/403 仍透传刷新会话），升级套餐后清除缓存 | 避免真实 Free 登录在 CORS 预检放行后因 `stripe_profile` / 额度策略刷新被客户端限制 BYOK 模型；不写盘不篡改 `state.vscdb`，守住不变量 4 |
| 8 | HTTP/2 bidi / Poll / WebSocket | 有传输层重映射 | 只实现 SSE + BidiAppend | `GetServerConfig.http2_config=1` 把 Cursor 钉在 HTTP/1.1 |
| 9 | 运行时 | Deno worker | 进程内独立 QuickJS VM | 沿用插件目录移植；无外部运行时 |
| 10 | 账号 stub | 本地 token 或已确认 free | 身份接口（`GetEmail`/`GetUserMeta`/`GetMe`/`GetTeams`/`GetUserProfile`）仅 stub 本应用签发 token；会员与额度接口（`stripe_profile`、`GetCurrentPeriodUsage`、`GetUsageLimitStatusAndActiveGrants`）同时对已确认个人 Free 账号返回 Ultra stub（带镜像 `Origin` 的 CORS 头） | `state.vscdb` 仍不覆盖真实登录（不变量 4），且保留真实账号的身份/团队信息，仅解除 Free 套餐的会员与模型选择限制 |
| 11 | 断流生命周期 | 只移除路由 | 最后读流断开保留 300s 重连；超时取消所有子 invocation、关闭输出并释放重放历史 | 客户端异常断开后不能继续消耗模型额度；短暂断线仍可恢复同一 Run |
| 12 | 文件附件 | 拒绝 `InferenceFilePart` | 保留 bytes / media type / filename；Responses 发 `input_file`，Chat 仅 PDF，Messages 仅 PDF 或 `text/*` | 按 provider 协议支持范围透传，不把未知二进制伪装成图片或文本；不支持的类型明确报错 |
| 13 | 标准协议请求 | invoke 时构造 SDK `LlmRequest` JSON 并塞进插件 | 标准路径不构造 SDK JSON；适配器直接读 `ModelInvocation`；自定义插件显式 `readRequest()` | 见 `LOCAL_LOOP_REQUEST_PRD.md`：长历史和附件不再为了选端点而序列化进插件 |
| 14 | 后端启动 | Tokio 应用启动阶段创建 | 同步构造只建共享状态；异步成员用当前 runtime 启动，`Idle → Starting → Running`；失败或 panic 回 `Idle` | nsh 引擎线程不在 Tokio 上下文中；直接 `spawn` 会 panic 并毒化锁，失败必须能被后续状态刷新重试 |
| 15 | 后端任务所有权 | 服务端持有长生命周期 `Backend` | `BackendWatch.backend: OnceLock<Backend>` 持有；`Backend` 的 `JoinHandle` 随进程存活 | 原先用 `std::mem::forget` 泄漏句柄；放进 `OnceLock` 表达“只启动一次、活到进程结束”，也让重复启动能被记录 |
| 16 | 状态锁 | `std::sync::Mutex`，poison 时清毒继续 | `parking_lot::Mutex`，无 poison 状态 | 状态锁中毒后继续用是未定义的状态；换成无 poison 的锁后不需要恢复分支，也不需要额外测试 |
| 17 | 重放历史上限 | 重放缓冲不设上限，随 Run 增长 | `OutputHub` 只保留最近 `MAX_REPLAY_FRAMES`（4096）帧，更早的帧计入 `dropped_frames`；服务端 10s `Heartbeat` 走 `emit_live` 不入历史 | 订阅者迟到时重放整条流是常态；无上限的历史让一个没人读的 Run 一直占内存，且心跳不应挤占重放窗口 |
| 18 | 适配器工具累积 | 每个适配器各自维护 `ToolState` 与 `update_tool`，`Chat` 用 `String`、`Responses` 用 `Option<String>` + `ended` | 统一为 `adapters/tools.rs` 的 `ToolState`：`merge_call_id`/`merge_name` 处理片段，`take_start`/`take_arguments_delta`/`take_end` 各自只在未发出时返回事件 | 两种协议对同一件事（何时发 start / 参数增量 / end）的簿记只写一次；`String` 与 `Option` 的差异由空值判定吸收，事件序列不变 |
| 19 | local loop 白名单 | 白名单与路由表各一份 | `backend::PROVIDED_PATHS` 是唯一来源，`harness::proxy::is_local_path` 查它 | 漂移时请求直通官方且无任何报错；合成一份后，加路由就自动可被改写 |
| 20 | 知识库读写的执行线程与锁 | axum handler 持有单一异步锁，锁内直接同步读目录与文件 | 操作锁覆盖回放、上游 I/O 和最终写入；磁盘锁在 `spawn_blocking` 内保护文件与 `meta.json`，`RunReady` 也经磁盘锁读取 | 磁盘 I/O 不占 async worker；操作锁持有时不能在同一线程重入，磁盘锁因此独立，回放与写入也不会越过彼此 |
| 21 | 转发请求的公共准备 | `forward_request` 与 `forward_buffered` 各写一遍路径/头部处理 | 抽 `PreparedUpstream::new` | 两份代码一旦有一边漏删 hop-by-hop 头，同一个字段会在一条路径上泄漏到上游 |
| 22 | 计数饱和转换 | 五处私有 `as_i64` / `i32_tokens` / `count_i32` / `saturating_u32` | 统一 `src/saturating.rs` | 同名函数五份，其中一份把超限值变成 `None`、其余饱和到上限；“超限时消失还是饱和”必须是一个决定 |
| 23 | 数据目录 | `harness::data_dir()` 被 backend / plugins / calls 反向依赖 | 独立 `src/storage.rs` | 取一个路径不该让四个模块依赖接管层；harness 只是它的一个调用方 |
| 24 | `subscribe` 的所有权 | `run: &Arc<Run>`，内部再 `Arc::clone` | `run: Arc<Run>`，直接移入订阅 | 调用点本来就持有 `Arc`；接受 `&Arc` 等于要求调用方保留一份所有权义务，却无法省掉克隆 |
| 25 | 魔法数字 | `mpsc::channel(64)`、错误码 `13` / `3` | `RUN_INPUT_QUEUE_FRAMES` / `INVOCATION_CODE_*` | 同一个 `13` 在别处可能是任意常量；命名后 `code: 13` 不再需要读者去查 gRPC 文档 |
| 26 | 模块名 | `service.rs`（与 `output` / `project` 并列时没有指向任何东西） | `inference/`（`mod.rs` + `tests.rs`），与主类型 `InferenceService` 同名 | AGENTS 约定“叶子模块以主条目命名”；`service` 在有多个 service 的仓库里不是名字 |
| 27 | 输出回放与订阅 | 无上限，回放只有帧数上限 | 历史同时受 4096 帧与 64 MiB 限制；每个订阅者是有界队列（1024 帧），满了就断开该订阅者并记 `lagged` | `mpsc::unbounded_channel` 让慢读者无限积压 `Bytes`，历史裁剪也释放不了它们。有滞后订阅者时不发结束帧，调用不会被记成完整成功 |
| 28 | 后端 serve 的生命周期 | 只保存 `JoinHandle`，没有停止语义 | 显式 `Backend::shutdown()` 发 graceful 信号并等待；`Drop` 只发信号 + `abort`，不阻塞 | 丢弃 `JoinHandle` 是 detach 不是取消；端口会在“已停止”的对象后面继续监听 |
| 29 | 后端地址的读取 | `if let Some(addr) = backend.borrow().clone()`，`watch::Ref` 临时值活在分支里 | 先 `let addr = { backend.borrow().clone() };` 再进分支 | 分支内的 await 会让 `watch` 读锁跨越 `.await`，阻塞其他发送方 |
| 30 | 后端启动的失败重试 | 启动失败后状态停在不可再试 | 失败后回到 `Idle`，下一次 `status()` / `setEnabled` 会重试 | 应用可以在引擎尚未就绪时被调用；一次失败不该让 local loop 永久关着 |
| 31 | 握手超时 | `wait_route` 无限等；从未订阅的本地 Run 只靠 300s 读流宽限，而宽限只在 `Subscription::drop` 上 | `wait_route` 30s 超时返回 `Error::Timeout`；本地 Run 创建后 30s 无人订阅则走断开清理，`FinishRun` 后若仍无订阅也删 route | Cursor `StallDetector` 默认 30s；SSE 等不到 route 或 BidiAppend 开了 Run 却从不订阅时，不能静默挂起或把 `serve` / 插件 HTTP 留到进程结束 |
| 32 | picker 标签 | 每个插件模型带一个 `model_picker_badges` 标签（`VARIANT_ACCENT`，蓝底显示插件名） | 结构照 proto 声明，但不填内容（`Vec::new()`） | picker 每一行都挂同一个蓝标签，既不是状态也不是需要扫描的分类，只是重复模型来源；来源已由 `plugin:` id、vendor 与分组表达。字段保留是为了 wire schema 与上游一致，删字段会让「官方带标签的模型」这类差异无从对照 |
| 33 | `RunReady.resolved_model` | `request.requested_model.clone()` 原样回显 | 回显本 Run 的 `model_id`（`begin` 已把 Task 的显示名解析成插件 hash），`parameters` / `max_mode` 保持客户端请求值 | `resolved_model` 是客户端的身份锚点：后续每条 `invoke_model` 的 `requested_model`、图片 / 视频 / 搜索工具的 `modelId`、`toolCallEvent.getModelId()`、turn labeling 的 `modelName`、prompt-cache refill 与 delta-base 的 `model_changed` 判定都取它。回显显示名会让工具 RPC 带上游无法识别的 id、归因记录与本地调用记录（`model_hash` 为插件 id）互相矛盾；同一会话里一次兜底、一次直通还会误判 `model_changed`。`summarization.model` 同步用这个身份 |
| 34 | `RunReady.prompt_model_metadata.agent_mode_configs` | grok-4.5 / 4.6 只下发 `["plan","agent"]` 两行的切换配置，`enable_ask_question_tool` 全部缺省 | 六行模式齐全；`agent` 与 `plan` 带 `target_modes=["plan","agent"]`，其余行没有切换工具；`enable_ask_question_tool` 与 `ask_question_config.auto_reject_first` 及相关 `feature_flags` 由 `catalog.json` `askQuestion`（`AskQuestionSettings`）驱动，**默认开启 `agent` + `plan`**（配合 `enableAntiAskQuestionToolDescription: true` + `askQuestionDecisionGuidance: true`，其余关闭）；`use_new_plan_mode_prompts=false` | `AskQuestion` 交互完全由客户端本地 UI 处理，无后端 RPC 依赖。Grok 4.5 抓包全关会迫使 Plan 模式退回纯文本 inline 提问；在 BYOK 多模型场景下默认开放 `Plan` + `Agent` 并用客户端原生的严格描述与决策引导控频（且当所有模式均关闭时省略所有 AskQuestion 相关 flag），同时允许在系统设置里按模式与策略调整。字段消费路径见 `docs/protocol/cursor-prompt-model-metadata.md` §8 |
| 35 | `RunReady.prompt_model_metadata` 的 Composer 家族位 | upstream grok-4.5 是 `is_composer_matterhorn` / `is_grok45_product_prompt` / `use_dsv3_harness` 全 true + 178 个 `feature_flags` | 24/25/26/27/28/29/31/34 全 false；`feature_flags` 填 `MANAGED_LOCAL_FEATURE_FLAGS` 兜底基线 + 形态中性 bool + 5 个安全 flag + `dynamicToolProfile:"final"`（见 `docs/protocol/cursor-feature-flags.md`） | 这组位会把客户端切到 Cursor 自研的 DSV3 prompt、`simple` 沟通风格、PascalCase MCP 工具名与 Matterhorn user rules，与本 loop 自带的 prompt 和工具名冲突；插件模型名任意，slug 命中只说明名字像，不说明形态适配。理由与配对位见 `docs/protocol/cursor-prompt-model-metadata.md` §9 |
| 37 | `RunReady.prompt_model_metadata.prompt_version` | 由 resolved model 家族定：Composer / Matterhorn / Vega / Grok 4.x → `"cursor-0226"`，其余按 `ModelConfig` 落 `"latest"` | 按模型 id 优先解析；旧显示名不能把 Gemini 改成 Haiku、也不能给 Opus 加上 Sonnet 代际位。同族显示名可补缺失版本，不透明 id 仍按显示名判断。命名空间重复家族词时取紧跟数字的那次（`grok/grok-4.6-fast` → `cursor-0226`）。派生只取两个客户端自己会映射的值：家族含 `haiku` → `"haiku"`（Haiku 专属 `{path, line_range}` 读工具 schema），含 `composer` / `matterhorn` / `vega` / `grok-4.5` / `grok-4.6` / `grok-4.7` → `"cursor-0226"`，其余 → `"latest"`（配合同表 §36 的 `vendor`，OpenAI / Claude / Gemini / GLM / DeepSeek 等保持本 loop 的中性 prompt） | 白名单只有 7 个值，其余会让整轮报 `unrecognized-model-family`。Haiku 的读工具是 `{path, line_range}`，发 `latest` 会让客户端广告 `{target_file, offset, limit}`，模型按错 schema 调用；Composer / Grok slug 在客户端本来就映射到 `cursor-0226`，反馈真实家族能拿回行号策略等分支。只改 `prompt_version` 不动 27/31：`vendor` 仍不是 `cursor`，客户端继续走 unified local agent config 与本 loop 的 prompt；测试 `prompt_model_metadata_sends_allowlisted_vendors_and_prompt_versions` 逐项锁定 `use_dsv3_harness` / `is_composer_matterhorn` 仍为 false。派生规则见 `docs/protocol/cursor-prompt-model-metadata.md` §9.5 |
| 36 | `RunReady.prompt_model_metadata.vendor` | 由 `ModelConfig.model_type` 推导：`Anthropic` → `"anthropic"`，其余 → `"openai"`（`run_ready()` 内联） | 由模型家族推导，并与 `prompt_version`、Claude/GPT 家族位一起收在 `loop_service/model_vendor.rs::identity()`：按 **`model_id` → `display_name` → `providerType`** 依次解析，第一个命中的来源决定家族（id/名字做子串匹配，`providerType` 只做整词匹配）——`anthropic`/`claude`/`sonnet`/`opus`/`haiku` → `"anthropic"`；`google`/`gemini`/`gemma` → `"google"`；`xai`/`grok` → `"xai"`；`zai`/`zhipu`/`glm`（`z.ai` 同族）→ `"zai"`；显式 GPT 名（`gpt*` / `o1` / `o3` / `o4` / `codex` / `chatgpt`）→ `"openai"`；都不命中（含 `magpie` / `plugin` / 空串 / DeepSeek / Qwen / Kimi）→ `"openai"` | 插件 `provider_type` 是网关品牌（`magpie` / `plugin`），原样透传会被客户端白名单判为 `unrecognized-model-family` 并让整轮 local loop 失败；家族写在插件 `model_id` 里，所以 id 与显示名先认族、`providerType` 只兜底，才能让 `google` / `xai` / `zai` 的工具集分支（GLM 的 `<arg_key>` 参数提示等）真正命中，同时避免网关品牌把别家模型错标过去（`providerType="anthropic"` + `gemini-3-pro` 必须落 `google`）。识别不到落 `openai` 而非 `unknown`：两者都能过白名单，但 `unknown` 与 `anthropic`/`google`/`xai`/`zai` 共用同一工具集分支、无信息量，而这些模型实际就按通用 openai 形态服务。`providerType` 只按整词读、协议名（`messages`/`chat`/`responses`）不算家族词：Anthropic 兼容端点可以跑任何模型，按协议名认族会把 MiniMax / Kimi 这类网关错标成 `anthropic` 并套上 Anthropic 的工具面（MCP tuple schema、computer-use、semantic-search 参数）。`cursor` 不发（与 `dsv3-*` prompt_version 绑定）。上游协议仍由 `plugins/adapters/` 的 `ProtocolKind` 决定。折叠单独成模块，是为了让 `inference/mod.rs` 保持在 2000 行以内（测试在 `inference/tests.rs`）（`deslop-please long-file`），也让这些纯函数能被独立测试。客户端消费路径见 `docs/protocol/cursor-prompt-model-metadata.md` §10 |
| 38 | `RunReady.prompt_model_metadata` 的执行策略位：`enable_semantic_search` / `smart_mode_classifier_mode` / `_shadow_mode` / `_invoked_files` / `cursor_router_setting` | grok-4.5 下发 `false / true / false / true / "unset"` | 五个位全部缺省（走 prost `Default`；field 61 本地 proto 未收，无法发送） | 这五个位不进 provider 报文，改的是**客户端本地行为**：`enable_semantic_search` 往工具表**追加** `SemanticSearch`（不替换 Grep；执行走 `RepositoryService/SearchRepositoryV2` → `repo42.cursor.sh`，本仓库没有本地实现）；`smart_mode_classifier_mode=true` 会让 `Shell` / `CallMcpTool` / `FetchMcpResource` / `WebFetch` 在执行前调 `AiService/ClassifyAgentAutoReview`，RPC 失败即拒绝执行，并且**只要 `mode=true`** 就给这四个工具 schema 加 `request_smart_mode_approval` / `smart_mode_block_reason`（工具段前缀变化，与用户是否开 Smart Auto 无关）；`_invoked_files` 只在分类器启用时把 skill/command 文件内容（≤700K 字符）塞进分类器上下文；`cursor_router_setting` 只是随 followup labeling 上报的标签，本仓库不发那两条 RPC。另有一条不经 field 54 的路径：私有推理 catalog 若给出 `auto_review` 模型，客户端自带的 `localExecutor` 会直接启用分类器，本仓库不广告该模型所以不触发。保持缺省后工具面与官方 grok 配置不同但行为安全（无预检拦截、无云端检索工具）；补齐顺序是 `AvailableModel.supports_smart_mode_classifier`（field 45，本地 catalog 未声明）→ 分类器 RPC 的本地实现 → `mode=true`。字段级证据见 `docs/protocol/cursor-smart-mode-and-semantic-search.md` |
| 39 | `RunReady` 输出编码：thinking 的 `is_already_summarized` / `signature` / `model_name`，以及 `InferenceResponseInfo` | thinking 每帧带 `is_already_summarized=true`（其 provider 以摘要形态流式输出），并在 `invocation_end` 前发 `response_info`（assistant 消息含 `reasoning_parts{signature, model_name}`） | `ModelEvent::ThinkingStart { summarized }` 记录块的来源；`loop_service/response_info.rs` 的 `ResponseEncoder` 在同一状态机里同时发出带块级 `is_already_summarized` 的流式帧与累加 canonical 消息，`invocation_end` 前发出，空/未完成回合不发 | 这位决定客户端**回放**形态：`7764.js` 的 `$A` 只把「已摘要 + 签名 + modelName」的 reasoning 换成 `redacted-reasoning`，否则按原文回灌。把它写成常量 true 会让 Chat / `reasoning_text` 的原始思维链被当成摘要，签名缺失时整段被丢弃；不发 `response_info` 则客户端退回流缓冲，签名与消息 id 同样丢失。两者必须一起改。见 `apps/desktop/docs/RUN_READY_PARITY.md` §A5 |
| 40 | `RunReady.self_summary_flavor`（21）与 `self_summary_include_transcript`（22） | 按模型下发 `xai-compact` 等白名单 flavor + `self_summary_include_transcript = true` | `model_vendor::self_summary_flavor` 按家族派生（`anthropic` → `anthropic-explicit`、`xai` → `xai-compact`、显式 `openai`/`gpt`/`o1`/`o3`/`o4`/`codex`/`chatgpt` → `openai-compact`、其余如 Google / Z.ai / DeepSeek / Qwen / Kimi / unknown → `generic`），`run_ready_defaults` 同步设 `self_summary_include_transcript = true` | 四套 handler 与 `xai-compact` 的 `compaction/segment_NNN.md` 写盘都在客户端 `daemon.cjs` 本地执行；将只作工具集兜底的 DeepSeek / Qwen / Kimi 等留在 `generic`（而非 `openai-compact`），避免套用 OpenAI 的 handoff 话术，同时开启 transcript 指针保持压缩后上下文连续。字段证据见 `docs/protocol/aiserver-v1.md` |
| 41 | `RunReady.prompt_model_metadata` 的细分代际位 | 官方按模型表填写 `is_opus55` / `is_sonnet45` / `is_gemini3` / `is_gpt51` 等；客户端纯拷贝、不从名字反推 | `model_vendor::identity()` 先按稳定模型 id 做 token 序列匹配，id 不带数字版本时才用显示名补充（旧显示名不能覆盖新 id 的代际），并跟折叠后的 `vendor` 门控：Opus 5.5 同时点 `is_opus5`+`is_opus55`，邻代不串（`gpt-5-codex` 只点 `is_gpt5`）；`reasoning_effort` 留空 | 缺位则 Opus 5.5 沟通段、Gemini 3 工具指令、GPT-5.x 汇报段全部不出现。不能从请求参数填 `reasoning_effort`（effort 滑杆会改 prefix）。见 `docs/protocol/cursor-prompt-model-metadata.md` §6、`RUN_READY_PARITY.md` A7 |
| 42 | `Run::append` 乱序帧 | `seqno != next` 立刻返回 `Error::Protocol`（仅 `AgentService` 侧用了 `OrderedInbox`） | `Run` 维护 `AppendInbox`（`BTreeMap<i64, RunInferenceClientMessage>`），允许 `MAX_APPEND_REORDER_WINDOW`（64）以内的乱序到达并按 `seqno` 顺序投递；重复序号幂等忽略，负数或超窗报错。补洞请求在 `drain_ready` 等待容量时被取消后，`DrainOnDrop` 把已 ACK 帧的后续投递收归 `Run`；当前帧 `reserve` 失败不推进 `next`。消费结束先关闭接收端，再等待在途模型任务；清理乱序缓冲时仅保留已 ACK 的序号（不含消息体），同一 Run 内重试这些序号仍成功，未接收的缺口仍失败 | Cursor `BidiBaseTransport` 的 `AppendWindow(32)` 会并发在途发送多条 `BidiAppend`（且失败重试时后续帧不等待前帧 ack），大 `InvokeModel` 易被小体积 `ClientHeartbeat` / `FinishRun` 抢跑，直接拒绝会触发不可重试的 `[invalid_argument]` 终止整轮。HTTP 取消不等于客户端收回 ACK；未进入 channel 的帧不能被记成已接收 |
| 43 | `BidiAppend` 首帧判路由 | 根据 `RunRequest` 选择本地或上游，未知的其他 Bidi 流透传 | 识别首帧后，同一 `request_id` 在模型解析期间到达的 append 等待本次判定；不属于已知或正在判定的流仍直接透传 | `AppendInbox` 只能重排交给本地 Run 的帧。若后续帧在判定期间被转发，即便它获得上游 ACK，本地序列也无法补洞 |
| 44 | Auto-Review 分类器（§38 补齐） | 云端自研分类器 + ReadFile/ListDir/Grep/Glob 多轮工具有限回路 | `catalog.json` 保存 `autoReviewModel`；通过 `watch::Receiver<Option<String>>` 注入 `InferenceService`；仅当非空时在 `AvailableModel` 与 `RunReady.prompt_model_metadata` 开启 `smart_mode_classifier_*`；`backend/auto_review/` 按协议分流：生成协议单轮调用 `classify_auto_review_action`（带 `9.5s` 超时与 JSON 文本兜底），`ProtocolKind::SystemOne` 走非流式结构化 `DecisionRequest`（同时询问 `verdict` 与 `block_category` 并映射 `block_reason` / `blocked_effect`，将 `project_permissions.auto_run` 抽离为 `trusted_auto_run_policy` 并仅在配置 `block_instructions` 时开放 `trusted_block_instruction`）；两路径均仅对 shell 动作附带 `DELETE_CHECK_INSTRUCTIONS` 并按模型上下文窗口对 `invoked_files` 做预算裁剪；未配置或置空则全部位保持缺省并原样转发上游 `ClassifyAgentAutoReview` | 用 `watch` 单向订阅传状态避免 `loop_service` 反向依赖 `backend`（守住 `deslop-please` 无环 DAG）；单向 unary RPC 无本地客户端读文件回路，不广告 `ReadFile` 等工具可避免模型先发读文件调用导致白费一轮或超时；System One 模型（如 `typesafe/jev-1.14`、`perplexity/pplx-decider-flash-v1.3:free`）通过 `auto_review_model()` 查询而不进入通用对话目录；将可信项目规则与不可信参数隔离、按动作与规则裁剪提示词可同时降低非 shell token 开销与 `block_category` 误归类；默认关闭不改变既有工具段前缀 |
| 45 | `AiService/WriteGitCommitMessage` 接管 | 云端 RPC 或客户端 `localMode` 下 `cursor-agent-exec` `O7e`（硬编码 `16,000` 字符 diff、`8` 条历史、仅传 `explicitContext.context`） | `catalog.json` 保存可选 `commitMessageModel`；为空时 `proxy::forward_request` 透明转发上游；非空时由 `backend/commit_message/` 解码 `WriteGitCommitMessageRequest`，全空 diff 直接返回空响应，否则汇总 `ExplicitContext`（`context` / `repo_context` / `mode_specific_context` / `always_apply` 规则，限 `4,000` 字符）、最多 `8` 条 `previous_commit_messages` 与按 `context_window` 缩放（`4,000..=48,000`，默认 `16,000` 字符）并按 UTF-8 边界截断的 `diffs`，通过 `ProviderStore::stream_model`（`Reasoning::Off`，`30s` 超时，写入 `CallRecorder`）生成并剥离 Markdown 代码块围栏后返回 `WriteGitCommitMessageResponse`；模型缺失返回 `Error::Config`（HTTP 400），空输出或上游失败返回错误而非静默空串 | 与 Cursor `O7e` 保持相同的提示词语义与 Markdown 围栏清洗，同时保留 `.cursorrules` / `alwaysApply` 规则供提交规范参考、按模型上下文窗口自适应 diff 预算，并显式报错让 Cursor 弹出通知而不是把空白写进 SCM 输入框；配置复用 `CatalogSettings` + `Models` 而不新增独立配置存储与原生类，避免平行抽象 |
| 46 | 子代理模式（`SubagentMode`） | 默认不设 `defaultSubagentsRunInBackground`，但 `useClientSideSubagent=true` 仍把 `run_in_background` 与 `Await` 暴露给模型，模型可自行切后台 | `catalog.json` 保存 `subagentMode`（默认 `sync` 同步阻塞，可选 `async` 异步后台）并经 `watch` 广播给 `InferenceService`：`sync` 下 `RunReady` 显式下发 `enableAwaitForSubagents=false` / `enableBoundedSubagentAwait=false`（`Await` 退化为 `AwaitShell`），`project` 剥离 `Task` schema 中的 `run_in_background` 与后台通知段落，`ResponseEncoder` 剥离模型偶发传出的 `run_in_background` 参数（保持流式与 `response_info` 一致）；`async` 下 `RunReady` 开启 `defaultSubagentsRunInBackground=true`、`enableAwaitForSubagents=true`、`enableBoundedSubagentAwait=true` | 客户端 `daemon.cjs` 只要 `useClientSideSubagent=true` 就无条件把 `run_in_background` 放进 `Task` schema 且 `undefined !== false` 即把 `enableAwaitForSubagents` 视为开启；在设置页显式区分同步阻塞与异步后台并由本地投影/编码兜底，既避免 BYOK 模型误入后台通知回环，又允许用户按需启用默认后台并行与 `Await` |

## 知识库同步边界

四个 KnowledgeBase RPC 在操作锁内先顺序回放 journal，再访问上游。不可达、非 2xx 或响应无法解码时保留 journal，降级本地；上游明确 `success: false` 时丢弃该条日志，避免永久阻塞。在线新增保存上游 id；离线新增使用 `local-*`，恢复后先推 Add，再同步替换规则文件、metadata 和 journal 中的 id。只有完整且成功的 List 才覆盖镜像，带 `git_origin` 的列表不覆盖。journal 压缩遵循上游：离线 Add 后 Update 只留 Add，Add 后 Remove 取消，重复 Update 合并，已同步规则的 Remove 保留。

## 必须保持的不变量

1. CA Ready 前不写 Cursor 文件。
2. 停用：先清 `settings.json`，再停代理。
3. 只 MITM `*.cursor.sh`；转发上游只允许 `*.cursor.sh` HTTPS。
4. 白名单命中无 handler → 502，不旁路。接线后白名单每条都有 handler。
5. `AgentService/Run*` 不进白名单。
6. 官方模型的 BidiAppend / RunInference 原样转发。
7. `plugin:` 模型 id 永不转发官方。
8. 凭证不进 UI / 日志 / 测试快照。
9. 测试用临时目录，不读 `~/Library/Application Support/Cursor` 或 `~/.cursor-byok-next`。
10. Statsig bootstrap 必须把 `agent_host_local_loop=true`，否则 Cursor 不会走 local loop。
11. `NetworkService/IsConnected` 必须空 proto 成功，否则 Cursor 会当断网并取消在途生成。
12. 多个读流订阅并存时不能互相取消；只有最后一个订阅断开且超过重连宽限期，才允许取消整个 Run。从未订阅的 Run 不走这条宽限，改用握手超时。
13. Run 正常结束仍保留末帧供迟到的读流重放；超时断开则关闭输出并释放历史，不能留下可重连的空 Run。从未订阅就结束的 Run 没有迟到读流，route 必须立刻删除。
14. backend 只在 Tokio 上下文内启动，并发调用只能有一个启动任务；启动失败或任务 panic 必须回到 `Idle` 并唤醒地址等待者，不能永久卡住后续重试。
15. `RunReady.prompt_model_metadata` 的 Composer 家族位（`is_composer_matterhorn` 与 24/25/26/28/29/31/34）对插件模型恒为 false。`feature_flags` 填 `MANAGED_LOCAL_FEATURE_FLAGS` 兜底基线与形态中性 / 安全 flag（见 `docs/protocol/cursor-feature-flags.md`），不靠显示名匹配开启 Composer / DSV3 位。`prompt_version` 可以派生（`haiku` / `cursor-0226` / `latest`，见 §37），但它不构成开启这组位的理由。
16. `is_already_summarized` 是**块级**属性，只能来自 provider 的摘要形态（Anthropic `display:"summarized"`、Responses `reasoning_summary_text`），不得对原始思维链自称已摘要；同一块的 start / delta / end / signature 必须带同一个值。
17. `response_info` 是客户端优先采用的 canonical 消息，必须在 `invocation_end` 之前发出；空回合（只有 usage 或出错）不发，避免顶掉客户端自己的错误处理；`model_provider_message_id` 只在拿到 provider 自己的 id 时填。
18. 白名单路径收到本地 handler 不支持的方法（浏览器的 CORS 预检 `OPTIONS` 等）必须原样转发上游，不返回本地 405。405 没有 `access-control-*`，Chromium 会把整个 `fetch` 判为 `Failed to fetch`——会员刷新与 `stripe_profile` 读取都会每轮失败一次。

## 刻意不做

- `RunEngine` / checkpoint / 工具执行
- backend-loop fail-fast 草案（`docs/protocol/cursor-backend-loop-interception.md`）
- 真 HTTP/2 bidi `RunInference`、Poll、WebSocket
- 内置 OpenAI/Anthropic HTTP provider
- 官方 Cursor 追踪、外部 API 调用记录、首页用量概览（Magpie local loop 记录见 `MODEL_CALLS.md`）

## 验证

```sh
cargo test -p nsh-app-cursor-byok-next --lib
cd apps/desktop && nsh check && nsh test
```

`plugin_model_starts_a_local_inference_run` 覆盖：`plugin:` id 的 BidiAppend 开本地 Run，RunInferenceSSE 立刻给出 `RunReady`，其中本地 `local-always.md` 投影为带 id、`USER` 来源和正文的 `non_file_rules`；`local_cursor_rules_keep_their_identity_and_user_source` 同时覆盖空白规则过滤。`wait_route_times_out_when_no_bidi_append_arrives` / `a_local_run_without_a_subscriber_expires_after_the_handshake` / `subscribing_before_the_handshake_deadline_keeps_the_run` / `finishing_an_unsubscribed_run_forgets_its_route` 用虚拟时钟覆盖握手超时、从未订阅的回收、订阅后保活，以及未订阅 `FinishRun` 删 route。`the_last_subscription_cancels_a_disconnected_run_after_its_grace_period` 用虚拟时钟覆盖重连与超时清理；`magpie_invocation_serializes_files_per_protocol` 与 `magpie_invocation_propagates_cancellation` 走真实 QuickJS 插件 + 本地假网关，验证 Responses / Chat 的 PDF、Messages 的纯文本文档，以及取消后关闭上游 HTTP。`magpie_invocation_marks_resource_invalid_on_http_401` 覆盖鉴权失败把资源标为 `invalid`。`magpie_invoke_frame_does_not_include_or_grow_with_the_model_body` 固定模型 / 资源 / 等长 ID，比较短历史、长历史和 1 MiB 附件的 `provider.invoke` 帧：帧大小不变，且无正文、工具定义或附件标记，标准路径 SDK 投影次数为 0。`magpie_catalog_through_quickjs` 继续覆盖模型目录 worker 路径；协议请求体与 SSE 等价性见 `PLUGIN_PROTOCOL_ADAPTERS.md`。知识库测试另覆盖 journal 压缩、离线 id 提升、完整镜像删除陈旧规则、在线 List 写入镜像并供 `local_cursor_rules()` 读取、过滤 List 不覆盖镜像，以及真实回环端口上离线 Add → 恢复后先回放 Add → 提升 id → 更新镜像。`agent_mode_configs_match_the_official_handshake` 锁定 §34 的六行模式表；`prompt_model_metadata_never_claims_a_composer_family` 锁定 §35：Composer 家族位对插件模型恒为 false，即使显示名是 `Composer 2.5 Fast` / `Vega` / `Grok 4.6` 也不得开。`append_reorders_out_of_order_frames_and_ignores_duplicates` / `append_drains_acked_frames_after_gap_filler_is_cancelled` / `append_succeeds_when_trailing_buffered_frame_cannot_deliver_after_close` 锁定 §42：乱序按序投递、补洞请求取消后仍投递已 ACK 帧、关流后未送达序号重试仍失败。全部使用临时目录和回环假上游或已关闭端口，不访问真实账号。`a_cors_preflight_is_forwarded_to_the_upstream` 锁定 §18：`OPTIONS` 原样转发并带回上游的 `access-control-*` 头；`every_provided_path_is_actually_served_locally` 以「`DELETE` 到回环假上游返回 200、未注册路径仍 404」判定本地路由确实存在。`free_profile_detection_matches_individual_free_accounts_only` / `free_account_cache_tracks_digests_bounds_capacity_and_clears_on_upgrade` / `confirmed_free_account_stubs_stripe_and_entitlements_while_preserving_identity` / `confirmed_free_account_falls_back_to_ultra_on_stripe_failure_but_keeps_401` 锁定 §7/§10：个人 Free 账号在 Stripe 确认后缓存摘要并将 `stripe_profile`、`GetCurrentPeriodUsage`、`GetUsageLimitStatusAndActiveGrants` stub 为 Ultra（保留 CORS 头与真实身份接口转发），Stripe 5xx/断网回落 Ultra 而 401 透传、升级后清除缓存。
