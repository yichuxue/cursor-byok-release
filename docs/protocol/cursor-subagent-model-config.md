# Cursor `RunInferenceSubagentModelConfig` 与 `parent_requested_model_name`

**证据版本**：Cursor `3.32.10`（`/Applications/Cursor.app/Contents/Resources/app/package.json`）。
`daemon.cjs` 指 `extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs`（29012 行，可给行号）；`121.js` / `7764.js` 是单行压缩 bundle，证据按模块 id + 符号名给出。

## 结论

`RunInferenceSubagentModelConfig.parent_requested_model_name`（field 7）是 **server → client 的「父 run 的 requested model 名」**，不发给任何 provider。客户端把它变成 Task / 子代理执行上下文里的 `parentModelId`，只有三个用途：

1. Task 调用省略 `model` 参数时的**默认模型**（继承父模型，或在父模型是 `default` 等 Auto 别名时走 `parent_auto_model`）；
2. 判定「子代理是否就是父模型」，进而决定**是否复用父模型的 parameters**（max_mode / effort / context；本 loop 的 Task props 不带 `parentModelParameters`，实际落空，见 §2.1）；
3. resume（self-fork）已有子代理时，校验**已有模型与父模型是否一致**，不一致直接抛错。

它不是「resolved model」：上游真实抓包里 `resolved_model.model_id = cursor-grok-4.5-high`，而本字段是 `"default"`（`docs/up_sample.json:24-25`、`:754`）。客户端把它当**名字**用（Auto 别名单独判定），不当具体 slug 查表。

一条硬约束：**本字段必须能在同一条消息的 `models` 目录里查到**。客户端拿它当 `modelsBySlug` 的键；写 display name 会让「不带 model 参数的 Task 调用」解析不到父模型。本仓库用插件模型 hash，满足这条。

## 1. 字段族与方向

```text
protocols/cursor/run_inference.proto

RunInferenceRunReady
└── prompt_model_metadata = 4                        # 778–805 行
    └── subagent_model_config = 49                   # 731 行；server → client，每个 run 一次
                                                     # 见 RunInferenceSubagentModelConfig（848–857 行）

RunInferenceRunRequest                               # 807–830 行；client → server
├── selected_subagent_models = 7                     # 用户显式选过的子代理模型
└── subagent_model_overrides = 8                     # 按 subagent_type 的 override

RunInferenceClientMessage.resolve_subagent_models = 9        # 752–756 行
└── RunInferenceServerMessage.subagent_models_resolved = 5   # 881–885 行
     （客户端自管子代理定义里的 model pin，由服务端逐个解析；见 §5）
```

`RunInferenceSubagentModelConfig` 全字段（848–857 行）：

| # | 类型 | 含义 | 方向 | 取值 / 本仓库 |
|---|---|---|---|---|
| 1 | `string force_policy` | 强制策略 | server→client | `none` / `parent_pin` / `request_based_composer`；本仓库 `none` |
| 2 | `optional string force_model_id` | 强制模型 slug | server→client | 与 `parent_pin` 搭配；本仓库不设 |
| 3 | `bool parent_max_mode` | 父模型是否 Max Mode | server→client | 本仓库 `false` |
| 4 | `repeated RunInferenceSubagentModelPolicy models` | Task 可选模型目录（slug / advertised / valid / blocked / cost） | server→client | 本仓库 = 已配置插件模型 + 请求里选择的模型 |
| 5 | `repeated RunInferenceResolvedSubagentModelOverride overrides` | 已解析的 per-type override | server→client | `kind ∈ {model, inherit, disabled}` |
| 6 | `bool task_tool_omitted` | 干脆不提供 Task 工具 | server→client | 本仓库 `false` |
| 7 | `string parent_requested_model_name` | **父 run 的 requested model 名** | server→client | 本仓库 = 插件模型 hash |

配套的 `RunInferenceSubagentModelPolicy`（869–879 行）：1 `slug`、2 `advertised`、3 `valid`、4 `blocked`、5 `requires_max_mode`、6 `representative_cost_dollars`、7 `legacy_aliases`、8 `turned_off_by_user`。本仓库只填 slug/advertised/valid，其余留默认。

## 2. 客户端消费链路（3.32.10）

```text
run_ready.prompt_model_metadata.subagent_model_config
        │
        ▼ 121.js 模块 26814（promptModelInfoFromWire）
   subagentModelConfig: (0, a._)(e, t, n)                  # a = 模块 33275
        │
        ▼ 模块 33275 subagentModelConfigFromWire(metadata, resolvedModelId)
   （与 daemon.cjs:26620 同逻辑，两份 bundle 由同一份源码生成）
   ├── wire 缺失                        → undefined
   ├── taskToolOmitted                  → { kind: "omit-task-tool" }
   ├── forcePolicy ∉ {none,parent_pin,request_based_composer}
   │                                    → warn + undefined（回退父模型 pin）
   ├── forcePolicy ≠ none 且 forceModelId 空串
   │                                    → warn + undefined（同样回退）
   └── 否则                             → { kind: "config", config: {
                                            forcePolicy, forceModelId,
                                            parentMaxMode,
                                            parentRequestedModelName: "" === wire… ? undefined : wire…,
                                            models: modelsFromWire(wire)   # Map<slug, {slug,advertised,valid,blocked,
                                                                          #   requiresMaxMode,representativeCostDollars,
                                                                          #   turnedOffByUser}>
                                            aliasToSlug, overrides } }
        │
        ▼ 121.js 模块 80732
   ① createManagedLocalTaskToolProps（R()，113870）
      parentModelId ← e.resolvedModel?.modelId ?? modelInfo.modelName      # 130186
   ② createManagedLocalUnifiedAgentConfig（le()，125857）
      传 taskToolProps: R({ parentModelId, modelInfo, featureFlags, subagentModelConfig, customSubagentModels })   # 135111
   if (featureFlags.useClientSideSubagent !== true) return undefined   ← Task 工具整体不广告
   ├── config === undefined → { …common, ...parentPinnedTaskProps(parentModelId) }
   │      parent_pin：isModelValid = (id === parentModelId)，
   │                  modelsBySlug = { parentModelId }，forceModelId = parentModelId
   ├── kind === "omit-task-tool" → undefined
   └── kind === "config"        → { …common, ...taskPropsFromSubagentModelConfig(config) }（C()，114884）
          parentRequestedModelName: config.parentRequestedModelName
          isModelBlocked / isModelValid / requiresMaxMode / turnedOffByUser / compareModelCosts
          subagentModels: { modelsBySlug: 仅 advertised 的 slug }
          subagentModelOverrides
        │
        ▼ daemon.cjs 25113–25117：`if (taskToolProps) { … tools.push(createTaskTool(…)) }`
           props 为 undefined ⇒ 整轮**不提供 Task 工具**（不只是模型列表为空）
           ⚠ 本地 loop 特例：`getTaskToolConfig` 是 `async () => { throw new Error("managed local loop does not build in-process child AgentConfig") }`（`createManagedLocalTaskToolProps`，26631）
             ⇒ 子代理**真正启动**时 `getTaskToolRuntimeConfig`（22659）会捕获并重抛这条错误（`Failed to get Task tool config`）
             ⇒ 结论：Task 工具 advertises、模型解析与校验都跑，但本地 loop 无法真正执行子代理
        │
        ▼ daemon.cjs 22561 resolveSubagentModel({ …, parentModelId: options.parentRequestedModelName ?? parentModelInfo.modelName, … })
```

`useClientSideSubagent` 是 Task 工具的门，而 `subagent_model_config` 只在门打开后才被读取。

- upstream 抓包显式下发 `useClientSideSubagent = true`（`docs/up_sample.json:499`），同一份 `feature_flags` 里还有 `enableExploreSubagent = true`（`:115`）、`enableBrowserSubagent = true`、`enableShellSubagent = false`（`:316`）、`enableGrindSwarmSubagent = false`。
- 本地此前 `feature_flags` 为空，两端都会先把「空 map」折成 `undefined`，再落各自兜底表。A2 下发非空 map 后兜底表不再合并，A6 已把 `J` 里的子代理位显式写进 `prompt_feature_flags()`：
  - `daemon.cjs:26623` 的 `hasEvaluatedFlags` 判定为空后警告 `run_ready carried no evaluated feature flags; the config paths keep their pinned fallback flags…` 并令 `featureFlags = undefined`；
  - `121.js` 的 `runReadyToLocalMetadata`（模块 26814 的 `f()`，`141714`）同样 `Object.keys(e.featureFlags).length>0` 判空，非空才 `flagsFromWire`，否则 `featureFlags: undefined`。
- 兜底表两份内容一致：`121.js` 模块 80732 的 `J`（`120666`）与 `daemon.cjs:26650` 的 `MANAGED_LOCAL_FEATURE_FLAGS`，都含 `useClientSideSubagent: true`、`enableExploreSubagent: true`、`enableDebugSubagent: true`、`subagentSupportInterrupt: true`，**都不含** `enableShellSubagent` / `enableBrowserSubagent`。本地现已显式下发这些 `J` 键，不再依赖「空 map → 兜底」。
- 传递链也确认无遮蔽：`le()`（`121.js` 模块 80732，`125857`）里 `const O = {..._.featureFlags ?? J, …}`（`126395`）是最终 flag，随后以 `(e,_,A,t,n,i,O,P,q,U,F,L)`（`133305`）调用统一配置构造器，其形参 `a` 正是 `O`；Task props `R({ parentModelId, modelInfo, featureFlags: a, … })`（`135057`/`135111`）读到的就是合并结果。因此本地 loop 的真实取值是：
  - Task 工具**照常广告**，`parent_requested_model_name` 生效；
  - `enableExploreSubagent` / `enableDebugSubagent` **为 true**（与官方一致；debug 位 grok 抓包是 `false`，本地跟 `J`）；
  - `enableShellSubagent` / `enableBrowserSubagent` **为 false**（`?? false`），而官方抓包里 `enableBrowserSubagent=true`——这是本地相对官方的**真实差异**。
- 若要让 Task 子代理面完全对齐官方，应再声明 `enableBrowserSubagent` 等不在 `J` 里的位。兜底表是「服务端没给 flag」的降级路径，Cursor 改版本就可能变，所以 A6 改成显式下发。

### 2.1 `parentModelId` 在解析里的六个落点

`daemon.cjs` 22561 起的 `resolveSubagentModel` 用 `parentModelId` 依次判定（顺序即代码顺序）：

| 顺序 | 条件 | `modelResolutionReason` | 结果 |
|---|---|---|---|
| 1 | `parentModelId.toLowerCase()` ∈ {`default`,`auto-smart`,`premium`,`auto-low`,`auto-medium`,`auto-high`}，Task 未传 `model`，且该子代理没有 `defaultModelIds` | `parent_auto_model`（22572） | 直接用父名，不查目录 |
| 2 | 子代理定义 `inheritParentModel === true` | `subagent_config_inherit_parent_model`（22575） | 用父名 |
| 3 | `userRequestedModelId`（override / Task `model`）通过 blocked / valid / max-mode 检查 | `user_requested_model_from_subagent_config`（22576） | 用请求值 |
| 4 | explore 子代理 + 父名在 `modelsBySlug`（或 `requestableModelsBySlug`）里且可用 | `explore_parent_model`（22576） | 用父名 |
| 5 | 子代理有 `defaultModelIds`（内置 picker 列表），逐个挑可用模型 | `subagent_default_model`（daemon 22482） | 用默认列表 |
| 6 | 兜底 | `fallback_parent_model`（22578） | 用父名 |
| — | 父名 blocked 且没有可用默认 | 抛 `No usable model is available … The parent model "<父名>" is blocked or unavailable …`（22566） | 整次 Task 调用失败 |

各分支之间还有 `force` 策略的前置短路：`tryResolveForcedSubagentModel()`（daemon 22463）在 `force_policy` 上先走一遍——

- `none` → 直接返回 `undefined`，落到上面的分支表；
- `parent_pin` → `resolvePinnedForceModelId()` 检查 `forceModelId` 未 blocked 且 max-mode 兼容，命中就用 `force_model`；**未命中返回 `undefined`**（`daemon.cjs:22462`），不是抛错。真正抛错的是后面 `resolveSubagentModel` 里的 resume 校验（`forceModelId` 与已有模型不一致），以及父名不可用且无默认时的 `No usable model is available`；
- `request_based_composer` → Composer 用户选择可用就用用户值，否则退回 `forceModelId`，同样可能返回 `undefined`。

`force_policy` 来自 field 1，是**和父名并列的另一个开关**；本仓库固定 `none`，所以上面的分支表就是本地路径。

说明：

- 第 1 步就是 `up_sample` 里 `"default"` 的用途：Auto picker 的父 run 不落到具体 slug，子代理默认跟着 Auto 走。**若父名写成某个具体 slug，这一步不命中**，会继续走 4/6，仍然继承父名，但少了一次「不查表」的短路。
- 第 1/5/6 步都以 `parentModelId` 为键；父名不在 `models` 目录里时，第 4 步失效，只能靠 1/6 的 `undefined` 兜底路径，而 `isModelBlocked(parentModelId)` 之类检查会落到「不是目录键」的分支（默认 `blocked=false`，但 `isModelValid` 不是 `true`）。本仓库把父 slug 放进目录，正是为了保证第 4/6 步都能拿到 `valid`。
- **空串父名会让第 1/6 步失效**：`parentRequestedModelName` 在客户端侧被规整成 `undefined`（§2 的 `"" === wire… ? undefined : wire…`），所以传空串等价于「没填」，走 `parentModelInfo.modelName`（本地 = `resolved_model.model_id`）兜底；而 `resolved_model.model_id` 就是 `self.model_id`（`run_ready_defaults`），与显式填写父名等价。也就是说本仓库即使漏填这个字段，本地行为不变——但上游/官方路径依赖它，所以仍要显式写。
- `resolvedModelId === (parentRequestedModelName ?? parentModelInfo.modelName)` 时，子代理复用**父模型的 parameters**（`parentModelParameters`，`daemon.cjs:22506`；字段由 Task props 透传，`daemon.cjs:25117`）。注意：两份 bundle 的 Task props 构造器（`121.js` 模块 80732 的 `R()`/`C()`、`daemon.cjs:26632` 的 `taskPropsFromSubagentModelConfig`）都**没有**写 `parentModelParameters`，所以本地 loop 上这个分支实际取到 `undefined`，退化为「子代理不带覆盖参数」。只有真正构造了该字段的路径（如自定义子代理配置）才会命中继承。
- resume / self-fork：`priorModelId = isSelfForkRequested ? parentRequestedModelName ?? parentModelInfo.modelName : restoredSubagentState.modelId`（22503）。`forcePolicy = parent_pin` 且 `forceModelId` 与它不一致 → `Cannot resume subagent with model "<x>" because the active policy requires model "<y>"`；随后 `isPriorSubagentModelUsable`（22498）再按 blocked / valid / max-mode 复检（22504–22505）。

### 2.2 `models` 目录的两种来源

客户端拿目录做三件事：Task 描述里的 slug 允许列表（`buildAvailableModelsDescription`，22445，`advertised` 才渲染）、`model` 参数的合法性校验、以及上面第 4 步的父名查表（`advertisedSubagentModels` 在 `parent_pin` 时会被压成「只剩父 slug」，22461）。

目录为空时（本仓库未配置任何模型）描述是 `No alternative models are available. Subagents will inherit the parent model.`；父名仍然生效，但显式 `model` 参数没有可选项。

## 3. 为什么字段叫 “requested”，不是 “resolved”

```text
RunRequest.requested_model.model_id        ← 用户在 picker 选的名字（"default" / 模型名 / 插件 hash）
        │
        ▼ 服务端解析
RunReady.resolved_model.model_id           ← 实际跑的模型（"cursor-grok-4.5-high" / 插件 hash）
RunReady.prompt_model_metadata.subagent_model_config.parent_requested_model_name
        │                                  ← 父 run 的 **requested** 名，保持原样
        ▼ 客户端
Task 默认继承 / 参数继承 / resume 校验 都以它为准
```

上游的选择在 `docs/up_sample.json` 里可对读：`resolved_model.model_id = cursor-grok-4.5-high`（`:25`），`parent_requested_model_name = "default"`（`:754`），目录里也确实有一行 `{"slug": "default", "valid": true}`（`:701-704`）。

语义上这更正确：所谓「继承父模型」继承的是**用户的选择**（Auto 就继续 Auto，pin 在某个 slug 就继续那个 slug），而不是服务端这次解析出来的快照。若把 resolved 名写进本字段，Auto 父 run 的子代理会被固定到某一次 Auto 路由到的模型上。

## 4. 本仓库（BYOK local loop）的取值

```text
apps/desktop/src/loop_service/inference/mod.rs

begin()                                    # 210 行起：解析 requested model → configured 模型
├── plugins.model(model_id)                # 命中插件模型 hash
└── resolve_by_display_name(model_id)      # 329–342 行：display name / 别名 → hash（Task 以名字点名时）
        │
        ▼
ServeContext { model_id, model, … }        # 141–152 行
        │
        ▼
RunSetup { model_id, models }              # 754–762 行
        │
        ├── run_ready_defaults()           # 766 行起；resolved_model.model_id = self.model_id（已传给 resolved_requested_model）
        └── prompt_model_metadata()        # 832 行起
             └── subagent_model_config: subagent_model_config(self.model_id, self.models, request)   # 856 行

subagent_model_config(parent_model, models, request)      # 905–962 行
├── slugs = models 的 id ++ request.selected_subagent_models
│       .filter(非空 && != "default")                     # 917–921 行：客户端侧 "default" 不是插件 slug
│       .dedup
├── overrides = request.subagent_model_overrides
│       Model("default") → kind "inherit"
│       Model(非空)      → kind "model", model_id
│       Inherit(true)    → kind "inherit"
│       Disabled(true)   → kind "disabled"
└── parent_requested_model_name = parent_model            # 960 行
```

三条约定：

1. **`parent_model` 是插件 hash**（`plugin:<plugin>/<provider>/<upstream>`，`model/id.rs:8-10`），不是 `display_name`。客户端拿它当 `modelsBySlug` 的键（§2.1），display name 会让「省略 model 的 Task」解析失败。对应 `docs/local_sample.json:196`。
2. **父 slug 必须出现在 `models` 里**。插件模型列表与父模型来自同一份 `plugins.configured_models()`（`inference/mod.rs:513-535`），所以天然成立；`selected_subagent_models` 里客户端显式选过的模型也会补进目录。
3. **`force_policy` 固定 `none`，`force_model_id` 不设，`task_tool_omitted = false`**（`SUBAGENT_FORCE_POLICY_NONE`，`run_ready.rs:113`、`:118-178`）。`none` 表示「客户端自己解析」，目录与 override 才起作用；`parent_pin` 会把目录压成只剩父 slug（§2.2），`request_based_composer` 只对 Composer 有语义。

与上游 `jsProject/cursor-byok/server/src/cursor/inference/service.rs:527-584` 是逐行同构（含 `parent_requested_model_name: parent_model`），差异只有类型（`ModelConfig` → `PluginModelDescriptor`）和 hash 来源（`model_hash` → `plugin:` id）。

**但「下发了配置」不等于「Task 能跑」。** 本地 loop 的 Task props 由客户端 `createManagedLocalTaskToolProps` 构造（`daemon.cjs:26631`），其 `getTaskToolConfig` 固定抛 `managed local loop does not build in-process child AgentConfig`。也就是说：

| 环节 | 本地 loop 行为 |
|---|---|
| Task 工具是否广告 | 是（`useClientSideSubagent` 由 `prompt_feature_flags()` 显式下发 `true`） |
| Task 描述里的模型列表 | 是（`advertised` 的目录 slug） |
| Task `model` 参数解析与校验 | 是（`resolveSubagentModel` 完整执行） |
| 子代理真正启动 | **否**：`getTaskToolRuntimeConfig`（`daemon.cjs:22659`）捕获并重抛，日志 `Failed to get Task tool config` |

所以 `parent_requested_model_name` 在本地 loop 上决定的是「Task 调用如何解析模型、报什么错」，而不是「子代理用什么模型跑」。要让子代理真正执行，需要客户端走 `useClientSideSubagent=false` 的 server-side 路径（那是 backend loop 的事），或由本仓库提供 `getTaskToolConfig` 的等价能力——两者都超出 `RunInference` 握手字段的范围。

`resolve_subagent_models`（`inference/mod.rs:910-938`）是 §5 的解析入口：目录外名字返回 `resolved_slug = None`，让客户端保留自己的策略；目录内名字返回 hash，`policy` 留空（客户端按 `RUNNABLE_PIN` 处理，见 `121.js` 模块 80732 里 `(0,M.O)(e)` → `p()`：只把 `advertised` 的 slug 放进 `modelsBySlug`，并给出 `normalizeSlugAlias`）。

## 5. 相邻字段：客户端自管子代理的 model pin

如果客户端在 `run_ready` 里看到 `accepts_subagent_model_resolution = true`（本仓库 `inference/mod.rs:784`），它会给自定义子代理定义里的 `model` pin 发一次 `RunInferenceClientMessage.resolve_subagent_models`（`daemon.cjs:26836`、帧构造 `:26832`），服务端以 `subagent_model_resolved`（§1 的 server 分支 5）回答。

- 服务端只解析**已配置模型**；其余 `resolved_slug = None`，客户端 `policy ?? RUNNABLE_PIN` 原样保留，并在日志里说明「服务端不解析自定义子代理 pin，这些子代理跑父模型」（`daemon.cjs:26613`）。同一逻辑在 `121.js` 模块 80732 的 `F`（`127125`）里，用 `resolveCustomSubagentModels` 的 `prepare/normalize/pinPolicy` 三件套实现。
- 本字段（field 7）与这条链路无关：一个决定 Task 默认模型，一个决定客户端自定义子代理定义的解析结果。两者都不影响 provider 请求，只影响客户端把哪个 slug 写进后续的 `RunRequest.requested_model`。

## 6. 不变量与测试

| 不变量 | 证据 | 本仓库 |
|---|---|---|
| 父名必须是目录键 | upstream `service.rs:1035-1040`（`the parent slug must be part of the catalog so unnamed Task calls resolve`） | 成立（父模型来自同一份 configured_models），但**无测试** |
| 目录只放 slug，不放 display name | `subagent_catalog_excludes_display_names_from_parent_lookup`（upstream `service.rs:1159-1174`） | 成立，但**无测试** |
| 空目录也要下发 config，父名照写 | upstream `run_ready_still_advertises_an_empty_catalog_without_models`（`service.rs:1060-1082`） | 成立（`models` 为空仍设置 `parent_requested_model_name`），但**无测试** |
| `"default"` 不进插件目录 | 本仓库 `run_ready.rs:134` | 成立，但**无测试** |

本仓库现在能跑的相关测试只有 `loop_service::subagent_models` 的 3 个（hash 优先、display name 去后缀、未知值透传），覆盖的是**解析函数**，不是握手字段。补齐顺序建议：先加 `subagent_model_config` 的字段级单测（父名、目录成员、`"default"` 过滤、override 映射），再考虑 Task 端到端。

## 7. 已知差异（与上游 / 官方后端）

| 项 | 上游 `cursor-byok` | 本仓库 | 影响 |
|---|---|---|---|
| 父名 | 插件模型 hash（`model_hash`） | 插件模型 hash（`plugin:` id） | 无；两者都必须与各自目录同键 |
| Task 子代理执行 | 同样只做 `RunInference`，未提供 in-process child `AgentConfig` | 同 | 两侧 Task 都会在启动阶段抛 `managed local loop does not build in-process child AgentConfig`；`parent_requested_model_name` 只影响解析与报错，见 §4 |
| `feature_flags` | 空（`docs/diff.md` §1） | 显式下发 `J` 兜底基线（`useClientSideSubagent` 等） | 两端 Task 工具都广告；`J` 含 `enableExploreSubagent` / `enableDebugSubagent`，不含 `enableShellSubagent` / `enableBrowserSubagent`。相对官方抓包（`enableBrowserSubagent=true`）少 browser 子代理，见 §2 |
| Task 模型列表的呈现 | —— | `project.rs:271-305` 在 Task 工具 description 末尾**自己**追加一段 “Additional available subagent models (BYOK)” | 客户端会在自己的 Task description 里渲染 `run_ready` 目录的 slug 列表（`buildAvailableModelsDescription`，`daemon.cjs:22445`，只渲染 `advertised`）。小目录时两段并存 ⇒ Task 描述里模型清单出现两次、措辞不同（客户端那段是权威「只能用这些」，本地那段是提示）。这是**已知冗余**；收敛方向是删 `project.rs` 那段、只依赖握手目录，但本地任务实际是否话语境需要先抓一份带 Task 的 `run_ready` + `invoke_model` 来确认，属未确认项 |
| `turned_off_by_user` / `blocked` / `requires_max_mode` | 由真实策略计算 | 恒 `false` | 本地没有「按用户关闭」「团队 block」概念，等价于全部可用；一旦引入需要同步这三项，否则目录与策略不一致 |
| `representative_cost_dollars` | 真实单次成本 | `0.0` | 客户端只在 `compareModelCosts`（explore 继承、default 排序）里用；全 0 意味着按目录顺序取默认，不会因为「更贵」跳过 |

## 8. 验证

```bash
APP=/Applications/Cursor.app/Contents/Resources/app
A=$APP/extensions/cursor-agent-host/dist
D=$A/agent-host-daemon/dist/bin/daemon.cjs

# 1) wire 字段（server 方向 + client 方向）
rg -n 'parent_requested_model_name|subagent_model_config|selected_subagent_models|resolve_subagent_models' \
   protocols/cursor/run_inference.proto

# 2) 客户端从 wire 到 Task props（121.js 是单行 bundle，按符号检索；
#    `},<模块id>(e,t,n){` 切模块，模块 33275 = wire→config，80732 = Task props / 配置构造）
rg -o 'parentRequestedModelName:""===a\.parentRequestedModelName.{0,80}' $A/121.js
rg -o 'function R\(e\)\{const\{parentModelId.{0,240}' $A/121.js
rg -o 'if\(!0!==o\.useClientSideSubagent\)return' $A/121.js
rg -o 'taskToolProps:R\(\{parentModelId:h\?\?.{0,160}' $A/121.js

# 3) Task 工具的门控与父模型 pin（daemon 可给行号）
rg -o 'if\(taskToolProps\)\{.{0,200}' $D
rg -o 'function createManagedLocalTaskToolProps.{0,420}' $D
rg -o 'function parentPinnedTaskProps.{0,420}' $D
rg -o 'function taskPropsFromSubagentModelConfig.{0,560}' $D
rg -o 'parentModelId:options\.parentRequestedModelName\?\?parentModelInfo\.modelName' $D
rg -o 'const parentModelIdForParameters=options2\.parentRequestedModelName.{0,140}' $D

# 4) 解析分支与错误文案
rg -o 'async function tryResolveForcedSubagentModel.{0,400}' $D
rg -o 'modelResolutionReason:"parent_auto_model"' $D
rg -o 'The parent model ".{0,200}' $D
rg -o 'Cannot resume subagent with model ".{0,200}' $D

# 5) 抓包对照（父名是 requested 名，不是 resolved 名）
rg -n '"resolved_model"|"parent_requested_model_name"|"slug": "default"' docs/up_sample.json
rg -n '"parent_requested_model_name"' docs/local_sample.json

# 6) 本仓库
rg -n 'subagent_model_config|parent_requested_model_name|selected_subagent_models' \
   apps/desktop/src/loop_service/inference/mod.rs
cargo test -p nsh-app-cursor-byok-next --lib subagent
```

## 关联

- 握手其余模型身份位：`cursor-prompt-model-metadata.md`（本字段的 `feature_flags` 门控与 `useClientSideSubagent` 同源）
- local loop 落点：`cursor-inference-service.md`（`RunInferenceSSE` + `BidiAppend` 的帧顺序）
- 抓包差异清单：`docs/diff.md` §1
- 上游同语义实现：`jsProject/cursor-byok/server/src/cursor/inference/service.rs`（`subagent_model_config` / `resolve_subagent_models`）