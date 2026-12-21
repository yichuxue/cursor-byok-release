# `RunInferencePromptModelMetadata.feature_flags`

证据版本：Cursor `3.32.10`。证据文件：`extensions/cursor-agent-host/dist/{121.js,7764.js}` 与
`.../agent-host-daemon/dist/bin/daemon.cjs`。压缩变量名与行号随版本失效，检索方式见文末。

本文只回答：`feature_flags`（`field 36`，`map<string, RunInferenceFlagValue>`）**是什么、谁读、哪些键值得本仓库对齐**。
字段本身是「server → client 的产品形态开关」，决定客户端在本地拼装 prompt / 工具时的分支，**不是 provider 请求参数**，
也不会发往 Anthropic / OpenAI / xAI。

## 1. 字段位置与 wire 形态

```text
protocols/cursor/run_inference.proto
├── RunInferencePromptModelMetadata                        # 模型身份位集合
│   └── map<string, RunInferenceFlagValue> feature_flags = 36
└── RunInferenceFlagValue                                  # :608
    └── oneof value { bool bool_value = 1; double number_value = 2; string string_value = 3; }
```

携带位置与其它身份位相同：`RunInferenceRunReady.prompt_model_metadata = 4`，每个 run 由 `RunRequest` 生成一次。
客户端只认 `bool / number / string` 三种 `oneof` 分支；`refuseMcpAuthForMissingServer` 被显式跳过
（`daemon.cjs` `featureFlagsFromWire`，`121.js` `f()` 同逻辑）。

规模对照（同一轮 `docs/up_sample.json`）：

| 项 | upstream | 本地 |
|---|---|---|
| `feature_flags` 键数 | **178**（`docs/up_sample.json:48-583`） | **25**（`prompt_feature_flags()`：`MANAGED_LOCAL_FEATURE_FLAGS` 兜底基线 + 形态中性 bool + 5 个安全 flag + `dynamicToolProfile:"final"`） |
| 客户端 `FEATURE_FLAG_TABLE` 认识 | **231** 个键（`daemon.cjs`，含 `gate` 型、`unserialized` 型） | — |
| 上游下发但该 build 不认识 | 少数拼写差异的键会被 `onUnrecognizedValue` 丢弃并 warn | — |

## 2. 客户端消费链路（决定「空 `feature_flags` = 全量 verbose」）

```text
RunInferenceRunReady.prompt_model_metadata.feature_flags
   │
   ▼  daemon.cjs  resolvedModelMetadataFromWire(metadata, resolvedModelId, ctx)
   │     hasEvaluatedFlags = Object.keys(metadata.featureFlags).length > 0
   │     featureFlags = hasEvaluatedFlags ? featureFlagsFromWire(...) : undefined
   │     promptConfig = featureFlags === undefined ? undefined : promptConfigFromWire(...)
   │
   ├── 若为空：warn "run_ready carried no evaluated feature flags; the config paths
   │            keep their pinned fallback flags and the all-static tool layout"
   ▼  121.js  f(metadata, modelId)  —— 与 daemon 同一套判定
       promptConfig = Object.keys(featureFlags).length > 0 ? v(...) : undefined
```

两条独立后果：

1. **`promptConfig` 缺失** ⇒ `enableLineNumbers` / `useSparseReadLineNumbers` / `loopNudge` /
   `progressReminderThreshold` / `reasoningEffort` 等**逐位字段写了也不生效**（`v()` 不执行），客户端退默认
   `enableLineNumbers=true / sparse=false`。这就是 `RUN_READY_PARITY.md` A2/A3 的前置开关。
2. **`featureFlags` 缺失** ⇒ system prompt 与工具集走「pinned fallback + all-static tool layout」：
   - 工具集**恒为静态**（`dynamicToolProfile` 缺省 = `all-static`，`featureFlagsFromWire` 会 warn
     `run_ready feature flags carry no dynamicToolProfile; the tool layout stays all-static`）；
   - 代码路径里仍会把一个**pinned fallback 常量集**（`121.js` `J`，见 §6）展开进最终 config，
     所以部分行为位（`enableReadToolNegativeOffset` / `loop_nudge` 家族等）在空 flags 下也拿到固定值；
   - 但 **`compactShellDescription` 不在**该 pinned 集内，所以 system prompt 会渲染全量 verbose 版。

一句话：**`feature_flags` 非空是「promptConfig 存在 + 精简 prompt 有可能」的总闸**。

## 3. 分级：哪些值得对齐

判定沿用 `RUN_READY_PARITY.md` 的三问：客户端真读吗 / upstream 有值吗 / 本地有前提吗。

### 3.1 必对齐（唯一"闭眼抄"）

#### `compactShellDescription = true`

```text
121.js  S(e) = featureFlags?.compactShellDescription === true
              && (agentType === IDE || agentType === CLI)
              && backgroundAgentSource === undefined
效果：命中才出精简 system prompt；否则把 <system-communication> <tone_and_style>
      <tool_calling> <making_code_changes> <task_management> <mode_selection> … 全渲染
实测：system prompt 9,834 chars（本地）vs 1,817 chars（upstream），见 docs/diff.md §2
```

- 同时做两件事：**砍掉约 80% system prompt** + **让 `promptConfig` 从 `undefined` 变成对象**，解除 A2/A3 的门控。
- 只在 IDE/CLI 本地 agent 且非 background 时生效；不碰工具面、不碰 provider 协议；取值常量稳定，prefix cache 不受影响。
- 因此 `RUN_READY_PARITY.md` §A2 里「挑一个客户端认识的 flag」应落到 `compactShellDescription`，因为它一箭双雕。

### 3.2 值得对齐（低风险、客户端本地执行、不依赖后端能力）

| flag | upstream | 客户端读取点（3.32.10） | 性质 |
|---|---|---|---|
| `enableReadToolNegativeOffset` | `true` | `enableNegativeOffset: featureFlags?.enableReadToolNegativeOffset` → Read 工具支持负 offset | 纯工具参数扩能，Read 由客户端执行；也在 `J` 兜底表里 |
| `localAgentMarkdownImages` | `true` | 往 prompt 追加一条"聊天 UI 会内联渲染图片"的 li | 小段 prompt，安全 |
| `promptContextUsageTree` | `true` | 构造 prompt context 用量树（展示/埋点），不进 provider 请求 | 只影响用量展示 |
| `summarizationGrowthGuard` | `true` | `featureFlags?.summarizationGrowthGuard` → 背景压缩的防膨胀护栏 | **与 `summarization.background`（A1）同一件事**，建议同批开 |
| `nalLoopDetection` | `true` | `responseAction:"retry_once"` 的重复检测 middleware（loop_nudge 邻居，`daemon.cjs:17863`） | 纯纠错中间件；`J` 兜底为 `true`，非空 map 后必须显式下发 |
| `dynamicToolProfile` | `"final"` | `shouldOffloadTool`：MCP / 生成类工具下沉成 `<dynamic_tools>` + `GetDynamicTools` / `CallDynamicTool` | **已落地**；取值与下沉规则见 §3.3。客户端本地切工具面并执行，本 loop 只广告该 string |
| `longRunningJobs` | `true` | `daemon.cjs:25107` `longRunningJobsEnabled === true` 才挂载 **`Await` 工具** | `J` 兜底为 `true`；缺则 Await 直接消失 |
| `useClientSideSubagent` | `true` | `daemon.cjs:26630` 非 `true` 即返回 `undefined`，**`Task` 工具整体不广告** | `J` 兜底为 `true`；与 `subagent_model_config` 配套，缺则 Task 不出现 |
| `enableExploreSubagent` / `subagentSupportInterrupt` / `enableDebugSubagent` | 多为 `true`（grok 抓包里 debug 为 `false`） | Task 子代理面的配套位 | **取值跟 `J`**：兜底表这三位都是 `true`。`enableBrowserSubagent` / `enableShellSubagent` 不在 `J` 里，仍不开 |
| `defaultSubagentsRunInBackground` / `enableAwaitForSubagents` / `enableBoundedSubagentAwait` | 默认 `false / false / false`（`async` 模式切为 `true / true / true`） | `defaultSubagentsRunInBackground` 让 `Task.run_in_background` 默认 `true`；`enableAwaitForSubagents` 决定 `Await` 是否接收子代理（`false` 时退化为仅等待 shell 的 `AwaitShell`） | 由设置页 `SubagentMode` 控制（默认 `sync` 同步阻塞，可选 `async` 异步后台）；见 `LOCAL_LOOP.md` §46 |
| `enableEmptyResponseRetry` | `true` | 模型返回空响应时的客户端重试 | `J` 兜底为 `true` |
| `closeStdin` / `enableBackgroundTaskProgress` / `enableSandboxSharedBuildCache` | `true` | 后台 Shell 关 stdin、进度通知、沙箱共享构建缓存 | `J` 兜底为 `true` |
| `outputNotificationLimit` | `1000` | 后台任务完成通知条数上限 | `J` 兜底为 `1000`（number，不是 bool） |
| `disableBackgroundTaskFollowUp` | `false` | `shouldEnableJobCompletionNotifications` 要求 `=== false` 才开完成通知 + notify-first Await 描述 | **必须显式 `false`**。省略 ≠ 兜底：非空 map 下省略变成 `undefined`，通知关掉。见 §6 |
| `enableReadonlyShell` | `true` | Ask 模式下保留只读沙箱 `Shell`（`daemon.cjs:25102`） | 纯客户端本地，upstream `true` |
| `stripCredentialedUrls` | `true` | `WebFetch` 剥离 URL 凭据（`daemon.cjs:25110`） | 纯客户端本地，upstream `true` |
| `enableHookAdditionalContext` | `true` | 允许 hooks 注入 `additionalContext`（`daemon.cjs:21545`） | 纯客户端本地，upstream `true` |
| `rerenderUserInfoOnSummarization` / `rerenderUserInfoOnRequestContextRecovery` | `true` | 压缩或恢复上下文后刷新 `<user_info>` | 纯客户端本地，upstream `true` |

`enableReadToolNegativeOffset` 与 `prompt_version` 有交叉：`cursor-0226` 已默认带 `includeNegativeOffset:true`，
但本仓库 `prompt_version` 多数是 `latest`，因此该 flag 对 `latest` 仍有独立意义。

### 3.3 产品形态决定（改了会换工具面 / prompt 前缀 / 后台行为，需逐项实验，不能整包抄）

| flag | upstream | 为什么不能无脑开 |
|---|---|---|
| `userMessageTimestamps: true` | `true` | 往每条 user 消息插 `<timestamp>`，改变 prompt 前缀（`docs/diff.md` §2） |
| `useMinimalHarness` | `false` | 换最小工具集；upstream 本身 false，本就不用跟 |

#### `dynamicToolProfile` 的取值（3 个）

客户端常量表 `DYNAMIC_TOOL_PROFILES = ["all-static", "minimal", "final"]`。取值决定 MCP / 生成类工具是留在静态工具集，还是下沉成 `<dynamic_tools>` 动态命名空间，分支在 `shouldOffloadTool(profile, toolIdentifier)`：

| 取值 | 工具布局 | `shouldOffloadTool` 下沉规则 |
|---|---|---|
| `all-static`（缺省） | 全静态，MCP 走 `GetMcpTools` / `CallMcpTool` 静态命名空间 | 恒 `false`，任何工具都不下沉 |
| `minimal` | 动态命名空间，仅少数远端 / 生成类工具下沉 | 仅 `CREATE_GOAL` / `GENERATE_IMAGE` / `GENERATE_VIDEO` / `UPDATE_GOAL` / `X_SEARCH` 下沉 |
| `final` | 动态命名空间，除保留的原生静态工具外全部下沉 | 除 `ASK_QUESTION` 与 `BASE_STATIC_NATIVE_TOOL_IDENTIFIERS`（`READ` / `GREP` / `GLOB` / `SHELL` / `STR_REPLACE` / `WRITE` / `APPLY_PATCH` / `CREATE_PLAN`(`_V2`) / computer-use 族 / `COMMUNICATE_UPDATE` / `SEND_MESSAGE` / `PR_MANAGEMENT` / `RECORD_SCREEN` / `SETUP_VM_ENVIRONMENT`）外全部下沉 |

派生规则（`daemon.cjs`）：

```text
getEffectiveDynamicToolProfile(profile, canOffloadTools = true)
    = canOffloadTools ? profile ?? "all-static" : "all-static"
isDynamicToolProfileEnabled(profile)
    = getEffectiveDynamicToolProfile(profile) !== "all-static"
```

要点：

- **缺省即 `all-static`**：wire 不带 `dynamicToolProfile` 时 `getEffectiveDynamicToolProfile` 回退 `all-static`，`featureFlagsFromWire` 会 warn `... the tool layout stays all-static`（§2）。
- **`minimal` 与 `final` 都启用动态命名空间**：`isDynamicToolProfileEnabled` 只区分「是否等于 `all-static`」，两者都会把 MCP 从静态工具换成 `<dynamic_tools>`，差别只在哪些工具下沉。
- 本仓库广告 `dynamicToolProfile: "final"`：客户端把 MCP / 生成类工具从静态集下沉成 `<dynamic_tools>` + `CallDynamicTool` / `GetDynamicTools`，执行仍在客户端。本 loop 只下发该 string 位，不实现动态工具 RPC。配套 MCP 族（`enableMCPFileSystem` / `mcpSymbolicToolCalls` / `dynamicToolsDirectToolRecovery` 等）仍按 §3.4 暂不开。

### 3.4 需先有能力 / 产品未定，暂不开

- **子代理全家桶里不在 `J` 的部分**：`enableShellSubagent` / `enableBrowserSubagent` /
  `enableBugbotSubagent` / `enableSecurityReviewSubagent` / `enableCiInvestigatorSubagent` /
  `enableGrindSwarmSubagent` / `enableMultitaskMode` / `enableNestedSubagents` /
  `enableProactiveBugbotReviewSubagent`。
  `J` 已覆盖并已下发的是 `useClientSideSubagent` / `enableExploreSubagent` /
  `enableDebugSubagent` / `subagentSupportInterrupt`（见 §3.2）；`defaultSubagentsRunInBackground` /
  `enableAwaitForSubagents` / `enableBoundedSubagentAwait` 已接入设置页 `SubagentMode`。其余仍要本地真能承接对应 turn 才有意义。
- **MCP 形态族**：`enableMCPFileSystem` / `mcpSymbolicToolCalls` / `mcpToolSearchDescriptions` /
  `dynamicToolsDirectToolRecovery` / `mcpConnectorTextFormatting` / `allowInteractiveMcpAuth` ——
  装饰动态命名空间或 DSV3 MCP 文件系统，**不**是 `dynamicToolProfile: "final"` 的前置。`final` 已开，这族仍暂不开。
- **git / workspace / 提醒族**：`enableTrackedGitRepoState` / `workspaceFolderAdditions` / `enhancedBranchChangeReminder` /
  `frameSteeredUserTurns` / `overlapPreTurnStateSnapshot` / `planModePromptCitation` ——
  依赖客户端 workspace/git 状态或产品交互，按本仓库形态再定。
  `rerenderUserInfoOnSummarization` / `rerenderUserInfoOnRequestContextRecovery` 已按 §3.2 打开；`askQuestionDecisionGuidance` / `askQuestionSystemPromptGuidance` / `enableAntiAskQuestionToolDescription` / `enableAntiAskQuestionUserRule` / `enableAntiAskQuestionSysReminder` 已接入 `AskQuestionSettings`（默认仅开 `askQuestionDecisionGuidance` + `enableAntiAskQuestionToolDescription`，所有模式全关时一并省略）。

### 3.5 不对齐（local loop 走不到 / 纯遥测实验 / 无本地读取点）

- **cloud agent 专属（约 60 个）**：`cloudAgent*`、`cloudCoordinator*`、`task*Placement*`、
  `cloningFromRepoGrantsEnabled`、`cloudWorkerParentMessagingEnabled` 等 —— 本地 loop 永不进入云端 harness。
- **slack / gemini / video**：`slack*`、`gemini*`、`enableGenerateVideo` / `enableCloudAgentVideoAttachments` /
  `enableSharedVideoSubagent` / `videoReviewUnavailable` —— 与本地 coding loop 无关。
- **遥测 / 实验 / 纯客户端 UI**：`collectModelUxStats` / `promptPrefixObservation` / `sendMessageQuestions` /
  `subagentExperimentGroup:"control"` / `agentPreviewCard*` / `appsPublish*` /
  `hasRestrictedEgress` / `agentTreeEgressNotice` —— 只进埋点或 UI，不改 prompt、不改行为。
  `outputNotificationLimit` 已按 `J` 兜底下发 `1000`（§3.2），不再列在这里。

## 4. 与本仓库落点的关系

```text
apps/desktop/src/loop_service/run_ready.rs
└── prompt_feature_flags()    构造 25 键：J 兜底基线 + 形态中性 bool + 5 个安全 flag + `dynamicToolProfile:"final"`

apps/desktop/src/loop_service/inference/mod.rs
├── run_ready_defaults()      run_ready 里不写 feature_flags（它随 prompt_model_metadata 下发）
└── prompt_model_metadata()   feature_flags: prompt_feature_flags()
```

`prompt_model_metadata()` 的返回值里挂上 `feature_flags: prompt_feature_flags()`，内容：

```text
feature_flags: {
  // 形态中性（打开 promptConfig / 精简 prompt / 配对 A1）
  "compactShellDescription":                  true,
  "enableReadToolNegativeOffset":             true,
  "localAgentMarkdownImages":                 true,
  "promptContextUsageTree":                   true,
  "summarizationGrowthGuard":                 true,
  "dynamicToolProfile":                       "final",
  // MANAGED_LOCAL_FEATURE_FLAGS / J（非空 map 后必须显式下发，否则兜底失效）
  "closeStdin":                               true,
  "disableBackgroundTaskFollowUp":            false,   // 必须显式 false；省略 = undefined
  "enableAwaitForSubagents":                  false,   // 默认 sync 模式为 false（AwaitShell）；async 模式为 true
  "enableBackgroundTaskProgress":             true,
  "enableBoundedSubagentAwait":               false,   // 默认 sync 模式为 false；async 模式为 true
  "enableDebugSubagent":                      true,    // grok 抓包是 false；跟 J 不跟 grok
  "enableEmptyResponseRetry":                 true,
  "enableExploreSubagent":                    true,
  "enableSandboxSharedBuildCache":            true,
  "longRunningJobs":                          true,    // 缺则 Await 不挂载
  "nalLoopDetection":                         true,
  "outputNotificationLimit":                  1000,
  "subagentSupportInterrupt":                 true,
  "useClientSideSubagent":                    true,    // 缺则 Task 不广告
  // 额外客户端本地安全位（upstream true）
  "enableHookAdditionalContext":              true,
  "enableReadonlyShell":                      true,
  "rerenderUserInfoOnRequestContextRecovery": true,
  "rerenderUserInfoOnSummarization":          true,
  "stripCredentialedUrls":                    true,
}
```

不变量：

- 这些键只依赖**产品常量**，不随请求/回合变化 —— 它们在 system prefix 里，翻转会破 prefix cache。
  当前 `run_ready` 每 run 一次、天然稳定，保持这个性质。
- 测试 `prompt_model_metadata_never_claims_a_composer_family`（`loop_service/inference/tests.rs`）锁死
  Composer 家族位仍关，且 `userMessageTimestamps` / `useMinimalHarness` / `enableComposer2CustomUserRules`
  绝不出现；`disableBackgroundTaskFollowUp` 必须是显式 `false`。
  `prompt_feature_flags_are_the_advertised_set` 锁死 25 键集合。

## 5. 落地建议（并入 `RUN_READY_PARITY.md` 顺序）

已落地（`prompt_model_metadata()` + `prompt_feature_flags()`）：

```text
① compactShellDescription = true        # 必须；已开
② enableReadToolNegativeOffset = true   # 已开（也在 J 里）
③ localAgentMarkdownImages = true       # 已开
④ promptContextUsageTree = true         # 已开
⑤ summarizationGrowthGuard = true       # 已开（与 A1 背景压缩阈值同批）
⑥ dynamicToolProfile = "final"          # 已开；MCP / 生成类工具走动态命名空间
⑦ MANAGED_LOCAL_FEATURE_FLAGS 其余 14 键 # 已开（A6）；非空 map 不再合并 J
⑧ 5 个客户端本地安全 flag              # 已开（readonly Shell / strip URLs / hooks / rerender user_info）
   + enable_line_numbers = true / use_sparse_read_line_numbers = true   # A2，随 promptConfig 生效
   + loop_nudge = {2, 10, true}         # A3
```

未开、留待后续：`userMessageTimestamps` 明确留在「逐项实验」；`enableBrowserSubagent` / `enableShellSubagent` 不在 `J` 里，仍不开。MCP 形态族（§3.4）不随 `final` 整包抄。

## 6. `121.js` 的 pinned fallback 常量集 `J`（空 flags 时的兜底行为）

空 `feature_flags` 时，`121.js` 执行路径有 `O = { ..._.featureFlags ?? J, ... }`，`J` 是：

```text
J = {
  closeStdin: true, disableBackgroundTaskFollowUp: false, enableAwaitForSubagents: true,
  enableBackgroundTaskProgress: true, enableBoundedSubagentAwait: true, enableDebugSubagent: true,
  enableEmptyResponseRetry: true, enableExploreSubagent: true, enableReadToolNegativeOffset: true,
  enableSandboxSharedBuildCache: true, longRunningJobs: true, nalLoopDetection: true,
  outputNotificationLimit: 1000, subagentSupportInterrupt: true, useClientSideSubagent: true
}
```

要点：

- **`compactShellDescription` 不在 `J` 里** —— 空 flags 下永远走 verbose system prompt，这是本地 prompt 膨胀的直接原因。
- **非空 map 不合并 `J`**：`metadata.featureFlags ?? J` 是整体替换。A2 下发 6 个形态中性键之后，`J` 里除 `enableReadToolNegativeOffset` 外的 14 个键全部变成 `undefined`，Await / Task / 空响应重试等一起消失。A6 把 `J` 整表显式写进 `prompt_feature_flags()`，行为回到「空 flags 时客户端本来就有的样子」，再叠加形态中性键与 5 个安全 flag。
- `disableBackgroundTaskFollowUp` 被 pinned 成 `false`（而非缺省）。空 flags 时这条路径会开 job completion 通知；非空 map 后必须继续显式发 `false`，否则通知关掉。`estimated_cache_ttl_ms` 的 `Await` 文案门控（`cursor-prompt-model-metadata.md` §11.2）也要求这位是 `false`；TTL 本身仍留空，走通用 `60–270s` 切片。

## 未确认

- `J` 是否覆盖了全部 pinned 兜底位，只逐字核对了本节列出的 15 个键；其余执行分支是否还有第二份 fallback 常量未展开。
- §3.2 的可选项对 **prefix cache** 的净影响、以及 `enableReadToolNegativeOffset` 与本仓库插件网关是否真的接受负 offset，
  需在补齐后跑一次真实 Read 抓包确认（`docs/diff.md` 的 Read 路径）。

## 验证

```bash
D=/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs
A=/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist/121.js

# 0/1 门控与 promptConfig 缺失告警
rg -o '.{0,120}carried no evaluated feature flags.{0,120}' "$D"
rg -o 'promptConfig:featureFlags===void 0\?void 0:promptConfigFromWire.{0,80}' "$D"

# 认识的键集（231 个）
rg -o 'FEATURE_FLAG_TABLE=\{' "$D"   # 再数 compactShellDescription / enableReadToolNegativeOffset 等

# 各读取点
rg -o 'featureFlags\?\.compactShellDescription.{0,120}' "$A"
rg -o 'featureFlags\?\.enableReadToolNegativeOffset.{0,80}' "$A"
rg -o 'featureFlags\?\.localAgentMarkdownImages.{0,80}' "$A"
rg -o 'featureFlags\?\.summarizationGrowthGuard.{0,80}' "$D"

# pinned fallback 常量集
rg -o 'closeStdin:!0,disableBackgroundTaskFollowUp:!1.{0,600}' "$A"

# dynamicToolProfile 的 3 个取值与下沉规则
rg -o 'DYNAMIC_TOOL_PROFILES=\[[^]]*\]' "$D"
rg -o 'function getEffectiveDynamicToolProfile.{0,120}' "$D"
rg -o 'function shouldOffloadTool.{0,600}' "$D"
rg -o 'BASE_STATIC_NATIVE_TOOL_IDENTIFIERS=new Set\(\[[^]]*\]\)' "$D"

# wire 对照
rg -n '"feature_flags"' docs/up_sample.json docs/local_sample.json

# 本仓库
rg -n 'feature_flags' apps/desktop/src/loop_service/inference/mod.rs
```
