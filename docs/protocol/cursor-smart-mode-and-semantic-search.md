# `RunInferencePromptModelMetadata` 的执行策略位：Smart Mode classifier、语义搜索、Smart Auto 标签

本文分析 `RunInferencePromptModelMetadata` 里五个**改变客户端本地行为**而不是 prompt 文本的位：

```text
field 52  enable_semantic_search
field 54  smart_mode_classifier_mode
field 55  smart_mode_classifier_shadow_mode
field 59  smart_mode_classifier_invoked_files
field 61  cursor_router_setting
```

与 `prompt_model_metadata` 的其它位不同，这五个位**不进 provider 报文**：它们决定客户端在本地 loop 里**加哪个工具、工具执行前是否先做一次分类、分类器能看到多少上下文、以及把什么标签随 labeling RPC 上报**。模型身份位（`vendor` / `prompt_version` / `persona` / `is_*` / `estimated_cache_ttl_ms` 等）见 [`cursor-prompt-model-metadata.md`](cursor-prompt-model-metadata.md)；握手与帧顺序见 [`cursor-inference-service.md`](cursor-inference-service.md)。`agent_mode_configs`（field 46/47）不在本文范围。

**证据边界**：客户端侧的 `RunInferencePromptModelMetadata` 解析代码在 `121.js` 的单行压缩模块 `n(26814)` 里（`121.js` 全文只有 1 行），无法引用行号；本文对它的引用一律写成「`121.js` `26814`」。只在 `daemon.cjs` 里重复的那份拷贝（`resolvedModelMetadataFromWire`）可以给行号。

证据版本：Cursor `3.32.10`，commit `0d3b96e46ce65af82ed74bc6f14883b33e1a0597`，build `2026-11-26T05:46:31Z`
（`/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/build-info.json`）。
下文 `daemon.cjs` 指 `extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs`（29,012 行），`121.js` 指 `extensions/cursor-agent-host/dist/121.js`（单行压缩包），`workbench` 指 `out/vs/workbench/workbench.desktop.main.js`（20,542 行）。
行号按 3.32.10 计；升级后压缩变量名与行号会变，检索方式见 §7。

## 结论

1. 五个位里只有 `enable_semantic_search` 与 `smart_mode_classifier_mode` 会**改变 agent 的可执行工具集或执行路径**；`shadow_mode` 只观测，`invoked_files` 只扩大分类器输入，`cursor_router_setting` 只作为标签随两条 labeling unary 上报。
2. **分类器是双重门控**：`run_ready` 的 `mode=true` 只说明「服务端允许」；是否真的拦截还要求本次 `RunRequest` 的 `RequestContextDecoration.smart_mode_classifier_auto_mode_enabled=true`（用户开启了 Smart Auto）。两者同时为真才 `enabled`。例外：私有推理路径若解析出 `auto_review` 模型，客户端自带的 `localExecutor` 会直接置 `mode:true` 并跳过服务端位（§3.3、§3.5 第 6 条）。
3. 分类器启用后，`Shell` / `CallMcpTool` / `FetchMcpResource` / `WebFetch` 四个工具在执行前调用 `AiService/ClassifyAgentAutoReview`（unary，10s 超时，最多 2 次尝试）；`BLOCK` 即拒绝执行，分类 RPC 失败也按 `reject` 处理（不是放行）。另外，「把 `request_smart_mode_approval` / `smart_mode_block_reason` 加进工具 schema」只取决于 `mode=true`，与 Smart Auto 是否开启无关——所以单发 `mode=true` 会改变工具段前缀而不启用拦截。
4. `enable_semantic_search=true` 只把 `SEMANTIC_SEARCH` **追加**进工具表（不替换 `Grep`/`Glob`）；只有当 `repositoryInfos` 非空时才会真正生成该工具，且执行时走 `RepositoryService/SearchRepositoryV2`（另一条 host `repo42.cursor.sh`），没有索引就报 `No codebase index found`。它**不是**本地 grep 的替代品；「优先用语义搜索」的引导是另一个旗标 `boostSemanticSearch`（§2.2）。
5. `cursor_router_setting="unset"` 在报文里只是字符串标签，客户端不会据此改 prompt 或工具；唯一消费点是 `AgentFollowupCategorizationRequest`(field 13)，post-turn 那条没有该字段，而本地 loop 两条 labeling RPC 都不发。`"unset"` 的字面来源没有在 bundle 里找到写入点（§6 第 1 条，未确认）。
6. 本仓库把五个位全部留空（`apps/desktop/src/loop_service/inference/mod.rs` `run_ready_defaults` / `prompt_model_metadata` 不设，走 `Default`），是**安全缺省**：客户端对每个位都只在 `true` / 非空时分支。缺省 = 静态工具面、无预检拦截、无检索工具、无标签上报。

---

## 1. 字段位置

```text
protocols/cursor/run_inference.proto                    # 681-743；aiserver.v1.RunInferencePromptModelMetadata
├── 52  optional bool   enable_semantic_search
├── 53  optional RunInferenceLongReasoningReminderConfig long_reasoning_reminder
├── 54  optional bool   smart_mode_classifier_mode
├── 55  optional bool   smart_mode_classifier_shadow_mode
├── 56  optional bool   auto_ab_layer_admitted
├── 57  optional string attribution_model_handle
├── 58  optional bool   stamp_image_content_sha256
├── 59  optional bool   smart_mode_classifier_invoked_files
├── 60  optional string prompt_key
└── (61) optional string cursor_router_setting                    # 本仓库 proto 尚未收
```

携带位置：

```text
RunInferenceRunReady (run_inference.proto:779)
└── prompt_model_metadata = 4                          # 每个 run 只生成一次
```

| 证据 | 位置 |
|---|---|
| wire 字段（含 61） | `protocols/cursor/aiserver_v1.proto:41313-41375` |
| `cursor_router_setting = 61` 只出现在 aiserver 拷贝里 | `aiserver_v1.proto:41374`；`run_inference.proto:742` 到 `prompt_key = 60` 就结束 |
| upstream 实抓五个位 | `docs/up_sample.json:756-760`（`false, true, false, true, "unset"`，位于 `run_ready.prompt_model_metadata` 内） |
| 本地采样这五个位全缺 | `docs/local_sample.json:31-` 的 `prompt_model_metadata` 只有 8 项（`vendor` / `prompt_version` / `persona` / `self_identity_name` / `agent_token_limit` / `agent_mode_configs` / `ask_question_config` / `subagent_model_config`） |

本仓库 build 的行为（`apps/desktop/build.rs:27-69`、`104-127`）：只编译 `agent_v1.proto` + `run_inference.proto`，把 prost 输出以 `agent.v1.rs` / `aiserver.v1.rs` 两个名字发布到 `apps/desktop/src/protocol/.generated/`（`inference::v1` 模块 include 的是后者）。因此：

- 本仓库的 `pb::aiserver::v1` 类型全部来自 **`run_inference.proto`**（它的 `package` 也是 `aiserver.v1`），不是 58k 行的 `aiserver_v1.proto`；
- `cursor_router_setting = 61` 只在 `aiserver_v1.proto` 里，所以它在本地 binding 中不存在，**发不出去**；
- `crates/cursor-capture` 另有自己的 build（protox 动态编译 `aiserver_v1.proto`），抓包能看到 field 61，但桌面后端看不到。

`cursor_router_setting` 同时出现在另一处：

```text
AgentFollowupCategorizationRequest (aiserver_v1.proto:902-917)
└── 13 optional string cursor_router_setting
AgentPostTurnLabelingRequest     (aiserver_v1.proto:953-968)
└── 14 labeling_usage_token      # 注意：PostTurn 的 13 是 attribution_model_handle，没有 router 字段
```

即：**run_ready 的 field 61 → 客户端状态 → 只有 followup 那条 labeling unary 带 field 13**，post-turn 那条不带（§4.1）。

---

## 2. `enable_semantic_search`（field 52）

### 2.1 客户端消费链路

```text
run_ready.prompt_model_metadata.enable_semantic_search
        │
        ▼ 121.js `26814`（`managed-local-model`）（纯赋值）
   enableSemanticSearch: metadata.enableSemanticSearch
        │
        ▼ daemon.cjs:26624 resolvedModelMetadataFromWire
   resolvedModelMetadata.enableSemanticSearch
        │
        ├── daemon.cjs:26642 createManagedLocalDsv3AgentConfig
        │     semanticSearch = resolveManagedLocalSemanticSearch(agentToolsClient, metadata.enableSemanticSearch)
        │       → buildDsv30226SessionOptions({ enableSemanticSearch: semanticSearch.enabled })
        │         （daemon.cjs:25390）→ enableSemanticSearchNumResults: true（daemon.cjs:25391）
        │
        └── daemon.cjs:26665 createManagedLocalUnifiedAgentConfig
              semanticSearch = resolveManagedLocalSemanticSearch(...)
              commonOptions.enableSemanticSearch = semanticSearch.enabled
              resolvers.createSearchImplementation = semanticSearch.searchImplementation
        │
        ▼ toolsGenerator（daemon.cjs:25109 / 25352）
   if (props.enableSemanticSearch && repositoryInfos.length > 0)
        tools.push(createSemanticSearchTool(...))   # 工厂赋值在 daemon.cjs:24536
```

`resolveManagedLocalSemanticSearch`（`daemon.cjs:26633`）有两个决定性细节：

```js
if (client.codebaseSearch === undefined)
    return { enabled: false, searchImplementation: () => { throw … } };   // no-op
return {
    enabled: serverDecision ?? MANAGED_LOCAL_LAUNCHED_DEFAULTS.enableSemanticSearch,
    searchImplementation: createManagedLocalSearchImplementation(client.codebaseSearch),
};
```

- `false` 是**生效的**，不会被 `??` 覆盖：`false ?? x === false`；只有服务端缺省（`undefined`）才回退到 `MANAGED_LOCAL_LAUNCHED_DEFAULTS.enableSemanticSearch = false`（`daemon.cjs:26614`）。所以「不设」与「设 false」等价。
- 即便服务端要开，没有 `codebaseSearch` 客户端（`InAppPrivateInferenceBackend` 路径）也强制 `enabled: false`；`searchImplementation` 是个只会抛错的 no-op。

`createManagedLocalSearchImplementation`（也在 `daemon.cjs:26633` 这一行）直接转发到另一个 host：

```js
client.searchRepositoryV2(new SearchRepositoryRequest({
    query, topK: options?.topK ?? MANAGED_LOCAL_SEMANTIC_SEARCH_DEFAULT_TOP_K,
    repository: repositoryInfos[0], …globFilter
}), { signal })
```

`codebaseSearch` 是 `createManagedAgentToolsClient` 里的 `createConnectClient(RepositoryService, transport)`（`daemon.cjs:15883`）；transport 层的 `RepositoryService.typeName` 被映射到 `repoTransport`（`daemon.cjs:12482`），后者用 `baseUrl: repoBackendUrl` 建立（`12510`），与 `RunInference` 的 host 不同；本地 dev 用 `repo42.cursor.sh` + `indexingConfig.repo42AuthToken` 覆盖 auth token（`12510-12511`）。

### 2.2 工具执行与失败形态

| 项 | 值 | 证据 |
|---|---|---|
| 工具名 | `SEMANTIC_SEARCH`（tool call 名 `sem_search_tool_call`） | `daemon.cjs:2851`（工具集枚举）、`18595`（tool-call 名称表） |
| 无索引 | `ToolCallUnexpectedEnvironmentError("No codebase index found. Use other search tools.")` | `daemon.cjs:24537` |
| 索引无效（无 `pathEncryptionKey`） | `ToolCallUnexpectedEnvironmentError("Index invalid. Use other search tools.")` | 同上 |
| 服务端 `InvalidArgument`/`NotFound` + `codebase not found` 文案 | 改写为「codebase not found，别重试 SemanticSearch，改用 grep/glob/read」 | `daemon.cjs:24531` |
| 参数 | `query` / `target_directories` / `search_only_prs` / 可选 `num_results`；`num_results` 只在 `numResultsConfig.enabled` 时加进 schema（DSV3 路径恒开，`daemon.cjs:25391`） | `daemon.cjs:24530`（base schema）、`24535`（`num_results`）、`25391`（DSV3 恒开） |
| 返回 | 按 `path:line` 去重后取前 5 段代码摘要，空结果给固定提示（`resultToString9`） | `daemon.cjs:24533` |
| prompt 侧 | 工具段：`SemanticSearch` 由 `enableSemanticSearch` 追加（不替换 `Grep`）；指导段：`semantic_search_instructions` 另由 `usesGpt53CodexPromptStyle && featureFlags.boostSemanticSearch` 决定，另有 Grep 结果的提醒（≥5 个管道分支）；`vendor=anthropic` 时给工具参数补 `{enabled, required, topK}` | `daemon.cjs:20235`（段挂载）、`24193`（Grep 提醒）、`25109`（anthropic 参数）、`19101`（段实现）；见 `cursor-prompt-model-metadata.md` §10.2 |

`createSemanticSearchTool` 的实参签名在 `daemon.cjs:24536`（`createSemanticSearchTool=(resourceAccessor,searchImplementation,promptVersion,…)`），工具体在 `24537`：仓库检查在入口，`No codebase index found` 与 `Index invalid` 两条错误都从这里抛出。参数 schema 的 `query` / `target_directories` / `search_only_prs` 在 `24434`，`num_results` 由同一条线上的 `numResultsConfig.enabled` 分支在 `24530-24531` 追加。需要知道的是：**它是 Cursor 云端检索的客户端**，不是对本地工作区的搜索。

### 2.3 本地 loop 的取值决定

**保持不设（等价 `false`）。** 理由按重要性排序：

1. 执行会打到 `repoBackendUrl`（生产上是 `repo42.cursor.sh` 一类，`daemon.cjs:12510`）。本仓库的本地后端 `provides()` 只覆盖 5 组 path、其中推理只有 `RunInferenceSSE` + `BidiAppend`（`apps/desktop/src/backend/mod.rs:165-236`），没有 `RepositoryService/SearchRepositoryV2`；代理对 `*.cursor.sh` 命中白名单才改写、否则原样转发（`apps/desktop/src/harness/proxy.rs:256-264`，host 匹配见 `:470-473`，`repo42.cursor.sh` 命中 `*.cursor.sh` 但不在 path 白名单里，因此是纯隧道）。打开后 `SemanticSearch` 调用会被客户端直接拒掉（缺 `RepositoryInfo` / `pathEncryptionKey`），或在隧道里打到官方，而 prompt 里它被描述成「默认搜索工具」。
2. 打开它**不会**换掉 `Grep`/`Glob`：`Grep` 只要 `enableGrepTool !== false` 就照常进表（`daemon.cjs:25109` 附近同一段 `toolsGenerator`），`SemanticSearch` 是**追加**一项。真正让模型「优先用语义搜索」的是 `boostSemanticSearch`：它为 Grep 结果加提醒（管道分支数 ≥ `semanticSearchReminderMinPatterns`，默认 5，`daemon.cjs:24193`）并挂载 `SemanticSearchInstructions`（`daemon.cjs:20235`）。上游实抓里指导文本没有变化，是因为 `boostSemanticSearch` 也是 `false`（`docs/up_sample.json:469`）；也就是说 `enableSemanticSearch` 只决定**工具表多不多一项**，不影响**指导文本**，两者是分开的开关（`pinned_run_ready_metadata` 的 `unclassified` 基座甚至把前者设为 `true`、后者设为 `false`，`daemon.cjs:15885-15886`，正说明二者独立）。
3. 工具的可用前提是 `repositoryInfos.length>0`。本地 loop 的 `repositoryInfo` 来自客户端 request context（`daemon.cjs:5843` 起 `overlayFromRequestContext` 里的 `repositoryInfo`），我们既没有索引也没有 `pathEncryptionKey`，工具会直接报「Index invalid」。

若将来要开：先实现 `RepositoryService/SearchRepositoryV2` 的本地代理/索引，并同时决定 `boostSemanticSearch` 文案；单开 field 52 只会得到一个调不通的工具。

---

## 3. `smart_mode_classifier_mode` / `_shadow_mode` / `_invoked_files`（field 54/55/59）

三个位在客户端是**同一个对象**：

```text
121.js `26814`（`managed-local-model`）: function g(e) → undefined        # field 54 缺省即整体 undefined
                      | { mode: e.smartModeClassifierMode,
                          shadowMode: e.smartModeClassifierShadowMode ?? false,
                          invokedFiles: e.smartModeClassifierInvokedFiles === true }
daemon.cjs:26624  smartModeClassifier: smartModeClassifierFromWire(metadata)
daemon.cjs:26593  admittedCtx = metadata.smartModeClassifier?.invokedFiles === true
                      ? recordedCtx.with(smartModeClassifierInvokedFilesKey, true)
                      : recordedCtx
```

`invokedFiles` 是**上下文注入**而不是独立开关：它在 `admittedCtx` 里给整轮打一个 context key，之后 `extractSmartModeClassifierConversationContext` 读它（`daemon.cjs:23163`）：

```text
includeInvokedFiles: ctx.get(smartModeClassifierInvokedFilesKey)
  → SmartModeClassifierConversationMessage.invoked_files (field 4)
  → 最多 AUTO_REVIEW_INVOKED_FILES_MAX_CHARS = 700,000 字符（daemon.cjs:22771）
```

即：`invoked_files=true` 让分类器看到本轮被调用（skill / command）文件的内容；超预算就整体不发（不是截断）。

三个位在 `RunInferencePromptModelMetadata` 里是 `optional`，但客户端先把它们折成「三态」再交给 resolver（`daemon.cjs:26652`）。`localExecutor !== undefined`（私有推理的 gateway 分类器）会**绕过** server decision 直接给 `{mode:true, shadowMode:false}`：

```text
resolveManagedLocalSmartModeClassifier(client, serverDecision, attempt, localExecutor)
├── serverDecision === undefined || !serverDecision.mode  → OFF = {mode:false, shadowMode:false, executor:undefined}
├── localExecutor !== undefined                           → {mode:true, shadowMode:false, executor:localExecutor}
├── client.smartModeClassifier === undefined               → OFF
└── 其余                                                   → {mode:true, shadowMode: serverDecision.shadowMode,
                                                              executor:createManagedLocalSmartModeClassifierExecutor(...)}
```

所以 wire 上「不发 field 54」与「发 `mode=false`」**行为完全相同**（都 OFF，`shadow_mode` 都不生效）；`shadow_mode=true` 只有在 `mode=true` 时才有意义。这个结果随后以 `smartModeClassifierMode: smartModeClassifier.mode` / `smartModeClassifierShadowMode: smartModeClassifier.shadowMode` 同时传给两条 agent config 构造：DSV3 在 `daemon.cjs:26648`，unified 在 `26669`；两者的工具 schema `addParameters` 判据正是这个 props 值——所以 **`mode=true` 一定加参数，`mode` 缺省一定不加**（DSV3 路径也同样生效）。

### 3.1 双重门控：谁决定「真的拦」

```text
run_ready.prompt_model_metadata.smart_mode_classifier_mode       （服务端允许）
               │
               ▼  daemon.cjs:23171 / 25690 getSmartModeClassifierRuntimeState（同一逻辑的两份拷贝，后者带 `2` 后缀）
   isBackgroundAgent = agentType === BACKGROUND
   autoModeSelected  = mode === true && requestContext.env.smartModeClassifierAutoModeEnabled === true
   enabled           = !isBackgroundAgent && autoModeSelected     ← daemon.cjs:23172 / 25690
   shadowEnabled     = !isBackgroundAgent && !enabled && shadowMode === true
```

`requestContext.env.smartModeClassifierAutoModeEnabled` 来自客户端本地的「Smart Auto」开关：`workbench:918` 定义 `lZn(e,t)`/`Lpl(e,t,i)`（`Lpl` 把 `lZn(...)` 的结果写进 `smartModeClassifierAutoModeEnabled`），`workbench:18468` 的 `Lpl(B, this.composerModesService, this.composerHandle.composerId)` 在建 request context 时调用它；`daemon.cjs:5843-5846` 的 `overlayFromRequestContext` 再把它带到 `RequestContextDecoration.smart_mode_classifier_auto_mode_enabled`。这个位是**客户端自己填的**：

```text
workbench:18468  Lpl(B, composerModesService, composerId)  → B.smartModeClassifierAutoModeEnabled = lZn(...)
workbench:18468  zGc(e) → new RequestContextDecoration({ smartModeClassifierAutoModeEnabled: e.smartModeClassifierAutoModeEnabled, … })
```

于是有下面几种组合（`resolveManagedLocalSmartModeClassifier` 已经把 `mode=false` 折成 OFF，所以「不发 54」与「发 false」等价）：

| `mode` (f54) | 客户端 env（Smart Auto 开） | 结果 |
|---|---|---|
| 缺省 / `false` | 任意 | `smartModeClassifier = OFF{mode:false}` → `enabled=false`、`shadowEnabled=false`，分类器完全不跑 |
| `true` | 未设 / `false` | 不拦；`shadow_mode=true` 时走 shadow（只记录） |
| `true` | `true` | 真正拦截：Shell / MCP / WebFetch 执行前预检；此时 `shadow` 被忽略 |
| 任意 `true` | 任意，但 `agentType=background` | 不拦也不 shadow（background 永远豁免） |

注意 `up_sample` 里 `mode=true` 同时存在 `shadow_mode=false`：它们是两个独立位，不是互斥枚举；`shadowEnabled` 只在 `!enabled` 时才成立，所以「mode=true + shadow=true + Smart Auto 开」实际是**拦截**，shadow 被忽略。

### 3.2 被拦截的工具

`smartModeClassifierMode` / `shadowMode` 被传给四个 review gate（它们都在 `toolsGenerator` 里按工具挂载）：

| 工具 | gate | 证据 |
|---|---|---|
| `Shell` | `createSmartModeShellReviewGate` | `daemon.cjs:23221` |
| `CallMcpTool`（MCP 直调） | `createSmartModeMcpReviewGate` | `daemon.cjs:23193` |
| `FetchMcpResource` | `createSmartModeFetchMcpResourceReviewGate` | `daemon.cjs:23176` |
| `WebFetch` | `createSmartModeWebFetchReviewGate` | `daemon.cjs:23238` |

只有这四个：`Read` / `Grep` / `StrReplace` / `Task` / `WebSearch` / `XSearch` 等没有分类器 gate（在 bundle 里检索 `createSmartMode*ReviewGate` 只命中上述四类，且没有 `createSmartModeWebSearchReviewGate` / `createSmartModeXSearchReviewGate`）。四个 gate 的预检函数各有两份拷贝（原版 + `2` 后缀版：`getSmartModeShellPreflightDecision` / `…2` 在 `25732`，Mcp 在 `25702`，其余同理），语义一致。

### 3.3 预检流程

```text
tool.execute
└── review(ctx, input)
      ├── enabled === false && shadowEnabled === false → allow（不跑分类器）
      ├── devBlockState.consume()                     → block（仅开发开关）
      ├── enabled === false                            → runShadow*()：异步执行、结果丢弃，allow
      └── enabled === true
            ├── 抽取 conversationContext（最近 2 条 assistant / 2 条 user、≤8000 字符；
            │    invoked_files 见 §3 开头）
            ├── 载入 project permissions（allow / ask-first 规则）
            ├── SmartModeClassifierArgs{ tool_call_id, parent_conversation_id,
            │        target{ action, arguments }, conversation_context }
            ├── AiService/ClassifyAgentAutoReview（unary，10s 超时，最多 2 次尝试）
            ├── decision = ALLOW          → allow（不拦截；只做「危险动作」判定）
            ├── decision = BLOCK          → reject（shell/mcp/webfetch 各自的错误文案）
            └── RPC 失败                  → reject（不是 allow）
```

常量与实现：

| 项 | 值 / 位置 |
|---|---|
| RPC | `AiService/ClassifyAgentAutoReview`，输入 `ClassifyAgentAutoReviewRequest{args, attempt_index, mode, workspace_paths, caller_records_classifier_call}` | `daemon.cjs:8109`；`aiserver_v1.proto:6213-6219` |
| 结果 | `SmartModeClassifierResult{success{decision, block_reason, proposed_allow_rule, …} \| error}` | `agent_v1.proto:9667-9719`（decision / result / success）；`aiserver_v1.proto:45977-46028`（aiserver 拷贝） |
| 超时 / 重试 | `SMART_MODE_CLASSIFIER_TIMEOUT_MS = 1e4`（10s），`SMART_MODE_CLASSIFIER_MAX_TOTAL_ATTEMPTS = 2`（失败重试 1 次）；本地 dev 超时乘 3 | `daemon.cjs:23159` |
| 上下文上限 | assistant 2 / user 2 / question 2 / steps 50 / 8000 字符 | `daemon.cjs:23164`（`IDE_SMART_MODE_CLASSIFIER_CONTEXT_LIMITS`） |
| 拦截后的重试参数 | 四个 gate 给 schema 扩展 `request_smart_mode_approval` + `smart_mode_block_reason`；**扩展条件是 `agentType!==BACKGROUND && smartModeClassifierMode===true`，与 Smart Auto 无关**（shell 的 `addParameters` 取 `options.smartModeClassifierMode`，FetchMcpResource 的 `smartModeApprovalRequestParametersEnabled`、WebFetch 的 `addParameters`、Mcp gate 的 `offersApprovalRetryParameters` 同理） | `daemon.cjs:23221`（shell）、`23176`（FetchMcpResource）、`23238`（WebFetch）、`23193`（MCP） |
| 本地执行器（旧路径） | `createManagedLocalSmartModeClassifierExecutor` → `client.classifyAgentAutoReview(...)`；定义在 `daemon.cjs:26650` |
| 本地执行器（私有推理路径） | `createPrivateInferenceSmartModeClassifierExecutor`：catalog 里 `autoReviewWithTurnModel` / `autoReviewModels` 解析出 reviewer 就产出 executor；`daemon.cjs:27203` 定义、`27201` 赋给 `toolServices`，`26652` 的 resolver 见到 `localExecutor` 就 `mode:true`，**跳过 serverDecision** | `daemon.cjs:27201-27204` |
| 失败语义 | 无 `result` 抛 `ManagedLocalSmartModeClassifierError`（`daemon.cjs:26651`）；shell gate 把它 catch 成 `reject`，文案取 `SMART_MODE_SHELL_CLASSIFIER_ERROR_REASON`（`daemon.cjs:23233`；常量定义在同段 `23214-23219` 附近） |
| 后台 agent | `agentType === BACKGROUND` 一律豁免（`isBackgroundAgent`） | `daemon.cjs:23172` |

`BLOCK` 的用户可见形态是「native approval card」：模型可以带 `request_smart_mode_approval=true` 立即重试同一命令，由用户点同意（`REQUEST_SMART_MODE_APPROVAL_DESCRIPTION`，`daemon.cjs:23220`）。

### 3.4 Smart Auto 还在别处要求「模型支持分类器」

workbench 里 Smart Auto 模式的可用性**不只**看这个位：

```text
workbench:881   hasSmartModeClassifierModel()
                  = getAvailableDefaultModels().some(m => m.supportsSmartModeClassifier === true)
workbench:909   RQn({enableSmartAuto, smartModeClassifierModelsAvailable, isDisabledByAdmin, permissionsFileConstrainsUnrestrictedMode})
                  = enableSmartAuto && smartModeClassifierModelsAvailable && !isDisabledByAdmin && !permissionsFileConstrainsUnrestrictedMode
workbench:18496 canUseModeSmartAutoMode() → 用同一组入参调 RQn
```

`supports_smart_mode_classifier` 是 `AvailableModel` field 45（`aiserver_v1.proto:3089`）。本仓库的插件模型表（`apps/desktop/src/backend/catalog.rs:47-98` 的局部 `AvailableModel`，只在 `AvailableModels`/`GetUsableModels` 合并用）**没有声明 field 45**，所以：

- 客户端眼里**没有任何模型支持 Smart Auto** → 用户根本无法在 picker 里打开 `smartModeAutoRun`；
- 因此即使 run_ready 发 `mode=true`，双门控的第二半（`requestContext.env.smartModeClassifierAutoModeEnabled`）永远不会为 `true`，分类器也不会启用。

这也解释了为什么「补 field 54」单独做没有效果：它必须和 catalog 的 field 45 + `ClassifyAgentAutoReview` handler + 客户端 Smart Auto UI 一起上。

### 3.5 本地 loop 的取值决定

**保持不设（全部）。** 理由：

1. `mode=true` 没有 handler 时，任何进入 enabled 的回合都会因分类 RPC 失败而**拒绝** `Shell`/MCP/WebFetch —— 直接把 agent 变成只读。这是破坏性行为，不是「多一个能力」。
2. 双门控的客户端侧门（Smart Auto 开关）依赖 `AvailableModel.supports_smart_mode_classifier`，本仓库未声明；所以「打开 run_ready 位」在当前环境**不会被触发**，只会在 catalog 补齐后突然生效，风险更大。
3. `shadow=true` 会真实发出分类 RPC（结果丢弃，`runShadowSmartMode*Preflight`）。没有实现时是纯噪声 + 超时风险，收益为零。
4. **单开 `mode=true` 也不是「零影响」**：tool schema 的 `request_smart_mode_approval` / `smart_mode_block_reason` 两个参数只看 `smartModeClassifierMode===true`，不看 Smart Auto。只发 `mode=true` 会让四个工具的 schema 多出两个永远用不上的参数（工具段前缀变化，所有回合都会受影响），而拦截逻辑仍不会启用。要么五个位一起保持缺省，要么整组一起实现。
5. `invoked_files=true` 单独无意义（`smartModeClassifier` 为 `undefined` 时 `admittedCtx` 分支不成立）；一旦随 `mode=true` 启用，会把 skill/command 文件内容（最高 700K 字符）外发给分类器，需要单独的产品/隐私决定。
6. **「不设」不等于「一定关」**：私有推理路径的 `localExecutor`（`daemon.cjs:27201`）会让 resolver 直接返回 `mode:true` 而不看 field 54（见 §3.3 表）。本仓库当前两条前置条件都不满足（catalog 不广告 `autoReviewModels`、`AvailableModel` 无 field 45），所以该路径不会触发；一旦将来为此加 `auto_review` 模型，需要同时实现 `classifyAgentAutoReview`。

若将来要做：顺序是 `AvailableModel.supports_smart_mode_classifier` → `AiService/ClassifyAgentAutoReview` 本地实现（需先在 `provides()` 里加该方法）→ `mode=true` → 视情况 `invoked_files`；`shadow` 只用于灰度验证。

---

## 4. `cursor_router_setting`（field 61）

### 4.1 客户端链路

```text
run_ready.prompt_model_metadata.cursor_router_setting
        │  121.js `26814`（`managed-local-model`）：...void 0===e.cursorRouterSetting ? {} : { cursorRouterSetting: e.cursorRouterSetting }
        ▼ daemon.cjs:26624 resolvedModelMetadataFromWire
   ...metadata.cursorRouterSetting === void 0 ? {} : { cursorRouterSetting: metadata.cursorRouterSetting }
        │
        ├── daemon.cjs:26598 wrapPromptToolSession(..., { cursorRouterSetting })
        │     └── 只作为 turnLabeling 的参数，不参与 prompt / 工具
        │
        └── daemon.cjs:28321 createManagedLocalTurnLabeling
              ├── recordFollowup（:28321）→ AgentFollowupCategorizationRequest{ ..., cursorRouterSetting }
              └── recordPostTurn（:28322）→ AgentPostTurnLabelingRequest{ ... }   # 无 router 字段
```

`wrapPromptToolSession` 的定义在 `daemon.cjs:28323`（`createManagedLocalTurnLabeling` 返回的对象里），只是把 attempt 信息存起来供两条 labeling RPC 使用；`cursorRouterSetting` 不读写 prompt 前缀、不选择工具。

### 4.2 相关服务端类型：Smart Auto 路由

`cursor_router_setting` 属于 Smart Auto（Cursor 的 Auto 路由选型）这一组 aiserver 类型：

| 类型 | 字段 | 位置 |
|---|---|---|
| `SmartAutoSettings` | `enabled` / `optimize_for{allowed_values}` / `show_routed_model` / `router_model_grants{mcids}` / `router_model_pool{type,list}` | `aiserver_v1.proto:45939-45945` |
| `SmartAutoRequiredModel` | `model_id` / `display_name` / `severity` / `blocked` / `mcid` / `router_granted` / `router_nickname` / `router_provider` | `aiserver_v1.proto:45927-45936` |
| `Get{Organization,Team}GroupSmartAutoSettings*` | 团队/组织级开关与 `models_auto_only`、`new_chat_nudge_all_to_smart_auto*` | `workbench:17323`（service 方法表，`getOrganizationGroupSmartAutoSettings` / `updateOrganizationGroupSmartAutoSettings`） |
| `run_ready.routed_model_display_name`（field 3） | 路由结果展示名；本地 loop 用它显示插件模型名 | `run_inference.proto:781` |

也就是说：Cursor 官方在 turn 内先由一个 router 选模型，把它写进 `cursor_router_setting` / `routed_model_display_name` / `metric_labels.mcid`，然后 labeling RPC 把这个选择报回服务端。`"unset"` 表示这次不是 router 选的（用户显式选了模型）。

### 4.3 本地 loop 的取值决定

**保持不设，等价于客户端语义上的 `unset`。** 理由：

1. 它**不影响功能**：不改 prompt、不改工具、不改工具执行。唯一消费点是两条 labeling unary。
2. 本仓库对 `InferenceService/RecordAgentFollowupClassification` 与 `RecordAgentPostTurnLabeling`（协议见 `aiserver_v1.proto:58437-58438`）只做本地空返回（`google.protobuf.Empty`），不解析也不转发到官方；无论填什么都不会被本仓库读到。
3. 填 `"unset"` 的唯一理论收益是「让上游 labeling 数据正确标记」。但我们在 `run_ready` 里已经把 `routed_model_display_name` 填成插件模型名（`inference/mod.rs` `run_ready_defaults`），若同时声称 `unset` 会给出**互相矛盾**的标签（路由名存在但 router 说没路由过）。按「不主动制造矛盾标签」处理更稳。
4. **未确认**：`"unset"` 的字面取值没有在 `daemon.cjs` / `121.js` / `workbench` / `cursor-always-local` 四处任一处找到写入点（检索 `cursorRouterSetting\s*:\s*"` 无命中），所以它很可能是服务端（api2）写入的字符串。本文不把「`unset` 是枚举值」写成事实，只说：本仓库下发任何字符串都只会进 labeling 报文。

---

## 5. 本地 loop 现状与差距

```text
apps/desktop/src/loop_service/inference/mod.rs
├── run_ready_defaults()             # 766-781：resolved_model / supports_self_summary /
│                                    #   routed_model_display_name / accepts_client_heartbeat /
│                                    #   accepts_aborted_finish / accepts_subagent_model_resolution
└── prompt_model_metadata()          # 832-863：vendor / prompt_version / 家族位 / persona /
                                     #   self_identity_name / agent_token_limit / agent_mode_configs /
                                     #   ask_question_config / subagent_model_config
                                     #   → 其余走 Default（含 field 52/54/55/59；field 61 未编译）
```

| 位 | 本仓库 | upstream 实抓 | 影响 |
|---|---|---|---|
| `enable_semantic_search` (52) | 未设（客户端 `?? false`） | `false` | 无 `SemanticSearch` 工具；`up_sample` 同样是 false |
| `smart_mode_classifier_mode` (54) | 未设（`smartModeClassifier === undefined`） | `true` | 无预检；upstream 的 `true` 也只是「允许」，真正启用取决于客户端 Smart Auto |
| `smart_mode_classifier_shadow_mode` (55) | 未设（`?? false`） | `false` | 无 shadow RPC |
| `smart_mode_classifier_invoked_files` (59) | 未设（`=== true` 才生效） | `true` | 无 invoked_files 注入 |
| `cursor_router_setting` (61) | 未编译（build 只收 `run_inference.proto`，field 61 只存在于 aiserver 拷贝） | `"unset"` | 不影响功能；若要发需先补 `run_inference.proto` 的 field 61 |
| `AvailableModel.supports_smart_mode_classifier` (45) | 未声明（`catalog.rs:47-98`） | 由官方 catalog 下发 | 客户端 Smart Auto 开关不可用 |
| `auto_review` 模型（私有推理 `toolServices`） | 不广告 | 由官方 catalog 下发 | 该路径的 `localExecutor` 会让分类器绕过 field 54（§3.3） |

差距登记在 `docs/diff.md` §1 的表（`smart_mode_classifier_*` / `cursor_router_setting` 那一行）与 §5 的 P1 行；补齐顺序见 §3.5 与 §4.3。

正文之外两条与本文件相关的现状（不重复 `cursor-inference-service.md` 的差距表）：

1. `run_ready` 每个 run 只生成一次，这五个位都在其中；将来若填，必须仍由**稳定模型配置**推导（不按回合/请求变化），否则 `config_fingerprint`（field 17）与 prefix 观测会抖动（见 `cursor-prompt-model-metadata.md` 结尾约束、`aiserver-v1.md`「`config_fingerprint`（field 17）」的客户端等值比较）。
2. `smart_mode_classifier_*` 的三个位本身不改 prompt 前缀，但**显式 `mode=true` 会**：它给四个工具的 schema 加上 `request_smart_mode_approval` / `smart_mode_block_reason`（§3.3），属于工具段前缀变化。`enable_semantic_search` 则往工具表**追加** `SEMANTIC_SEARCH`（不替换 Grep）。两者都是前缀稳定性敏感项，必须随稳定模型配置一起决定，不能按回合翻转。

---

## 6. 未确认 / 待验证

1. **`"unset"` 的写入方**：bundle 内无字面写入点，推断为服务端 api2 下发（§4.3）。
2. **`shadow` 与 `mode` 同时为 true 的实际分支**：代码上 `shadowEnabled = !enabled && shadow`，故 Smart Auto 关闭时走 shadow、开启时走 enforce；upstream 实抓是 `mode=true, shadow=false`，没有反例抓包。
3. **`enableSemanticSearch` 与 `boostSemanticSearch` 的独立性**：`up_sample` 里前者 false、后者也 false；`pinned_run_ready_metadata` 的 `unclassified` 基座是 `enableSemanticSearch: true`（`daemon.cjs:15885`）、`boostSemanticSearch: false`（`daemon.cjs:15886`），说明两者都由服务端逐 run 决定，本文按「工具表追加」与「prompt 段 / Grep 提醒」分开处理，但未抓到「工具开、文案也开」的真实样本。
4. **`RepositoryService` 走哪条 host**：`repoBackendUrl` 由 `AiConnectTransportHandler` 从 `cursorCreds` 解构（`daemon.cjs:12508`），`repoTransport` 用 `baseUrl: repoBackendUrl` 建（`12510`），生产上是 `repo42.cursor.sh` 一类；本仓库代理对 `*.cursor.sh` 做 MITM，但 `RepositoryService` 不在 path 白名单里，所以请求是**纯隧道直连官方**。需要在真实会话里抓一次确认实际 host 与 TLS 行为（尤其 `codebaseSearch` 是否真的落在 `repo42.cursor.sh`，而不是另一次 `backendUrl` 改写）。

---

## 7. 验证方法

```bash
APP=/Applications/Cursor.app/Contents/Resources/app
A=$APP/extensions/cursor-agent-host/dist
D=$A/agent-host-daemon/dist/bin/daemon.cjs
W=$APP/out/vs/workbench/workbench.desktop.main.js

# wire 字段（含只在 aiserver 拷贝里出现的 61）
rg -n 'enable_semantic_search = 52|smart_mode_classifier_mode = 54|smart_mode_classifier_invoked_files = 59|cursor_router_setting = 61' protocols/cursor/*.proto

# 实抓取值
rg -n 'enable_semantic_search|smart_mode_classifier|cursor_router_setting' docs/up_sample.json docs/local_sample.json

# 客户端解析（纯赋值，无名字兜底）
rg -o 'function g\(e\)\{if\(void 0!==e\.smartModeClassifierMode\).{0,200}' "$A/121.js"
rg -o 'function smartModeClassifierFromWire\(metadata\).{0,260}' "$D"
rg -o 'enableSemanticSearch:e\.enableSemanticSearch' "$A/121.js"

# 双重门控
rg -o 'const autoModeSelected=.{0,120}' "$D"
rg -o 'smartModeClassifierAutoModeEnabled' "$W" | head
rg -o 'hasSmartModeClassifierModel\(\).{0,90}' "$W"

# 分类器 RPC 与超时
rg -o 'classifyAgentAutoReview:\{name:"ClassifyAgentAutoReview".{0,140}' "$D"
rg -o 'SMART_MODE_CLASSIFIER_TIMEOUT_MS=[0-9e]+' "$D"

# 私有推理的 localExecutor 绕过 serverDecision
rg -o 'function createPrivateInferenceSmartModeClassifierExecutor.{0,240}' "$D"
rg -o 'function resolveManagedLocalSmartModeClassifier.{0,300}' "$D"

# 四个 review gate
rg -o 'function createSmartMode(Shell|Mcp|FetchMcpResource|WebFetch)ReviewGate' "$D" | sort -u

# 语义搜索工具与后端（Grep 不受 enableSemanticSearch 影响；引导文案靠 boostSemanticSearch）
rg -o 'function resolveManagedLocalSemanticSearch.{0,400}' "$D"
rg -o 'client\.searchRepositoryV2\(new SearchRepositoryRequest' "$D"
rg -o 'No codebase index found' "$D"
rg -o 'boostSemanticSearch===true' "$D"
rg -o 'semanticSearchReminderMinPatterns' "$D" | head

# router 标签去向
rg -n 'cursor_router_setting' protocols/cursor/aiserver_v1.proto
rg -o 'recordAgentFollowupClassification|recordAgentPostTurnLabeling' "$D" | sort -u

# 本仓库
rg -n 'enable_semantic_search|smart_mode_classifier|cursor_router_setting' apps/desktop/src
cargo test -p nsh-app-cursor-byok-next --lib run_ready
```

本仓库的回归测试：`apps/desktop/src/loop_service/inference/tests.rs` 的 `run_ready_*` 单测（`308`、`351`、`376`）与 `prompt_model_metadata_*` 单测（`8`、`38`、`78`、`395`），以及 `apps/desktop/src/harness/proxy.rs:634` 的 `the_local_loop_pair_is_routed_locally`（白名单只含 `RunInferenceSSE` + `BidiAppend`）、`apps/desktop/src/backend/mod.rs:234` 的 `provides()`（本地后端提供的 path 全集）。要显式锁住「不开分类器 / 不开语义搜索」这一不变量，可加一条断言：默认 `RunReady.prompt_model_metadata` 的 52/54/55/59 全为 `None`（当前没有这样的测试，属可选补强）。
