# Cursor `RunInferencePromptModelMetadata` 与 `is_opus55`

## 结论

`RunInferencePromptModelMetadata` 是一整排「server → client 的模型身份位」。每个位的作用都是**在客户端本地拼装 prompt / 工具广告时切换一个分支**，都不是 provider 请求参数，不会发往 Anthropic/OpenAI。本文按位分节：§1–§7 是 `is_opus55`(field 50)，§8 是 `agent_mode_configs`(field 46/47)，§9 是 `is_composer_matterhorn`(field 27) 与整组 Composer 家族位、以及 `prompt_version`(field 2) 的取值（§9.6），§10 是 `vendor`(field 1)，§11 是 `estimated_cache_ttl_ms`(field 33，唯一一个改的是工具 description 措辞而不是 prompt 分支的位)，§12 是 `persona`(field 35) 与 `self_identity_name`(field 44) —— 模型「自称」的两个位，`persona` 只在 DSV3 分支生效，我们的 loop 走 unified 分支，实际生效的只有 `self_identity_name`。

`is_opus55` 唯一作用是在客户端 system prompt 中**条件插入 3 段 Opus 5.5 专用指令**：

> 执行策略位（field 52 `enable_semantic_search`、54/55/59 `smart_mode_classifier_*`、61 `cursor_router_setting`）不属于模型身份，单独成文：[`cursor-smart-mode-and-semantic-search.md`](cursor-smart-mode-and-semantic-search.md)。

```text
server 声明模型身份 ──► client 决定 prompt 形态 ──► provider 收到的 system prefix
      (field 50)              (本地拼接)                (被这三段改变)
```

BYOK 当前把该字段留在 `..Default::default()`(`false`)，因此这 3 段不会出现；同时它们位于 system prompt 前缀中部，开关必须由**稳定的模型配置**推导，不能按请求/回合变化，否则 prefix cache 失效。

---

## 1. 字段位置

```text
protocols/cursor/run_inference.proto                    # 938 行；run_inference wire schema 全集
└── message RunInferencePromptModelMetadata              # 681–743 行；模型身份标志集合
    ├── string vendor = 1                                # 模型家族标签；见 §10
    ├── string prompt_version = 2                        # "latest" / "gpt5-codex" / "dsv3-*"
    ├── bool is_opus45/46/48 = 17/18/19                  # 各代 Opus 专属 prompt 分支
    ├── bool is_opus5 = 20                               # Opus 5 家族（子串匹配，含 5.5）
    ├── bool is_opus55 = 50                              # ← 本节主题；Opus 5.5 独立位
    ├── bool is_fable5/51 = 21/43
    ├── bool is_gpt5*/is_codex_family = ...              # GPT 家族位
    ├── bool is_claude_4x = 16, is_sonnet4 = 10, ...
    └── optional int32 estimated_cache_ttl_ms = 33      # provider 缓存窗口；见 §11
```

field 号乱序（50 排在 21 之后）是因为**增量插入**：旧客户端按 protobuf 默认值 `false` 忽略未知 field，新客户端读新位。

携带位置：

```text
RunInferenceRunReady                                   # 778–805 行
└── prompt_model_metadata = 4                          # 783 行；每个 run 只生成一次
```

服务端生成点（BYOK 本地 loop）：

```text
server/src/cursor/inference/service.rs                   # 1175 行；单次 RunInference 流的所有者
├── run_ready()                     # 425–468 行；构造 RunInferenceRunReady
│   └── prompt_model_metadata       # 445–462 行；只设置 5 个位 + 结构字段
└── serve()                         # 294 行；run_request → run_ready 只发一次
```

---

## 2. 客户端消费链路

以 Cursor **3.30.14** 安装包为证据（`/Applications/Cursor.app/Contents/Resources/app`）：

```text
RunInferenceRunReady.prompt_model_metadata
        │
        ▼  agent-host: module 26814
   f(metadata, modelId) ──► { promptModelInfo: b(metadata, modelId), ... }
        │                        │
        │                        └── b() 逐字段拷贝；无名字兜底、无 OR 合并
        ▼
   ae(): const A = E.promptModelInfo
         if (A === undefined) throw F("unrecognized-model-family", modelId)
        │
        ▼
   prompt 渲染器
   ├── computer_use 段:     !0===e.modelInfo.isOpus55 && <p>…</p>
   └── 沟通段:              !0===e.modelInfo.isOpus55 && <p>…</p>
```

关键事实：

| 事实 | 位置 | 含义 |
| --- | --- | --- |
| `b()` 是纯赋值 | `extensions/cursor-agent-host/dist/3891.js` | `isOpus55: e.isOpus55`，**不会**从 model 名反推 |
| 准入白名单 | 同上，`b()` 开头 | `vendor ∈ {anthropic,openai,google,xai,zai,cursor,unknown}` 且 `prompt_version ∈ {dsv3-1018,dsv3-1205,cursor-0226,latest,gpt5-codex,codex-cloud,haiku}`，否则返回 `undefined` |
| 失败是抛错 | 同上，`ae()` | `metadata-unavailable` / `unrecognized-model-family`，不是“静默无补丁” |
| 名字启发式另有用途 | `cursor-agent-exec` / `cursor-local-agent-runtime` 的 `bLe()` | 仅服务 Task 子代理配置、埋点标签等，**不参与**主 prompt 的这三段 |
| 经典 workbench 不消费 | `out/vs/workbench/workbench.desktop.main.js` | 只有 protobuf field 描述符，无 `.isOpus55` 读取点 |

结论：**在本地 loop 路径上，`is_opus55` 是这三段 prompt 的唯一开关，没有第三态。**

---

## 3. 三段 prompt 的原文与用途

### 3.1 `computer_use` 段（挂载条件：computer-use 能力开启）

```text
section: computer_use > Tool Usage
base:    "The `computer` tool accepts a list of actions to execute sequentially.
          Each action will be performed in order, and a screenshot will be captured
          after all actions complete."
+ isOpus55:
         "Here `computer` is a plain custom tool with the schema in its definition,
          not the provider computer toolset: there are no per-action member tools,
          no `toolset_name`, and each call returns its own screenshot. Follow the
          schema exactly, and read the returned screenshot before deciding the next
          action instead of assuming a batch landed."
```

**纠正的偏差**：Opus 5.5 倾向把 `computer` 当成 Anthropic 原生 computer-use toolset（原生是 “toolset + 每个 action 一个成员工具”）。这里强制说明：只有 1 个普通自定义工具、action 是列表参数、截图逐次返回、**必须读截图再决定下一步**。

### 3.2 进度汇报段（挂载条件：`!isFable5 && isOpus5` 且 `isOpus55`）

```text
section: communicating_with_the_user
+ isOpus55:
         "A progress note only helps if the user can see it. Keep each one to a
          sentence or two of plain text: a longer aside tends to become reasoning
          the user never sees, and from their side the turn looks silent. Say what
          you did, what you found, or what you need next, not a restatement of the
          plan. When a check fails or a step is blocked, put that in the note
          instead of routing around it quietly."
```

**纠正的偏差**：Opus 5.5 倾向把过长旁白写进 thinking/reasoning，而客户端默认不展示 thinking → 用户侧看到长时间静默。要求：1–2 句可见纯文本，说明“做了什么 / 发现了什么 / 下一步要什么”，失败与阻塞必须显式写出。

### 3.3 原文转发段（挂载条件：`!isFable5 && isOpus5 && isOpus55` 且 `SEND_TO_USER` 存在、`SEND_MESSAGE` 不存在）

```text
+ isOpus55 && SEND_TO_USER:
         "When the user must see something exactly as written before the turn ends,
          such as a partial result, a command for them to run, or a question you are
          not blocking on, call `SEND_TO_USER` with that content instead of folding
          it into surrounding text; it reaches the user verbatim."
```

**纠正的偏差**：防止把“必须逐字看到”的内容（部分结果、要用户执行的命令、不阻塞的提问）混进正文——正文可能被折叠/摘要/被 reasoning 吸收。强制走发送工具。

### 3.4 触发条件矩阵（易错点）

```text
                      is_opus55
                     false   true
                   ┌───────┬──────────────────────────────────────┐
isOpus5 && !isFable5│  无   │ 沟通段 #2、#3                        │
                   ├───────┼──────────────────────────────────────┤
否则                │  无   │ computer_use 段 #1（若有 computer）  │
                   └───────┴──────────────────────────────────────┘
```

即：**#2/#3 实际要求 `is_opus5 = true` 与 `is_opus55 = true` 同时成立**（mount gate 是 `!isFable5 && isOpus5`），`is_opus55` 只是段内条件。只开 `is_opus55` 不开 `is_opus5` 不会得到沟通段。

---

## 4. 为什么单独开 `is_opus55` 而不复用 `is_opus5`

```text
client 名字启发式（bLe）,仅用于非 prompt 场景
  isOpus5  = id.includes("opus-5")   || includes("opus 5")     ← "opus-5-5" 也命中
  isOpus55 = includes("opus-5-5") || includes("opus-5.5") || includes("opus 5.5")
```

- `is_opus5` 是子串匹配，`opus-5-5` 天然落在里面，无法区分 5 与 5.5。
- Cursor 的 prompt 按版本调优：已对 base 5 调好的文本不动，5.5 的新偏差用新增位单独打补丁。
- 分工上：`is_opus5`/`is_opus48`/`is_fable5`/`is_fruitcake` 还参与 `reasoningEffort` 后缀解析（`-xhigh`/`-max`/`-high`…）；`is_opus55` 在本地 loop 中**只影响 prompt 拼装**。

---

## 5. BYOK 现状

```text
apps/desktop/src/loop_service/inference/mod.rs
└── prompt_model_metadata()
      identity = model_vendor::identity(self.model)
      is_claude_4x / is_sonnet4 / is_gpt5* / is_opus* / is_sonnet45 / is_gemini3
        ← identity 按稳定模型名派生（A7）
      ..Default::default()   ← Composer 家族位 / reasoning_effort / estimated_cache_ttl_ms 仍关
```

推论：

| 配置的模型 | 客户端行为 | 与官方差异 |
| --- | --- | --- |
| Claude Opus 5.5 | `is_opus5 = true`, `is_opus55 = true` | 三段 prompt 与官方一致（沟通段要求两位同开，见 §3.4） |
| Claude Sonnet 4.5 | `is_claude_4x` / `is_sonnet4` / `is_sonnet45` 全 true | Sonnet 4.5 专属段出现 |
| Claude Sonnet 5.5 | `is_claude_4x` / `is_sonnet4` true，`is_sonnet45` false | 只走粗粒度 Sonnet 分支，不套 4.5 段 |
| Gemini 3 | `vendor=google`，`is_gemini3 = true` | 禁用 `EditNotebook`、Gemini 3 工具并行指令 |
| GPT-5.1 / 5.2 / 5.6 | `is_gpt5` + 对应代际位 | GPT-5.x markdown/汇报段；`is_gpt56` 给 Shell 加命令替换警告 |
| GPT-5 Codex | `is_gpt5 = true`，细分位全 false | 不套 5.1/5.2/5.6 段 |

即：粗粒度家族位仍在，代际细分位由 `model_vendor::identity()` 按稳定模型名派生。`vendor` 的完整消费路径见 §10。

---

## 6. 本仓库如何命中这些分支

改动集中在 `loop_service/model_vendor.rs::identity()`（每个 run 一次，输入是稳定模型配置）：

```text
name / id 先按非字母数字切开（`opus-5.5` / `opus-5-5` / `Opus 5.5` → ["opus","5","5"]）
generation(family) = id 中紧随 family 的数字 token；id 没有数字时取显示名
claude  = vendor=="anthropic" 且 token 含 claude/sonnet/opus/haiku
sonnet45 = claude && generation("sonnet") 以 ["4","5"] 开头
opus45 / opus46 / opus48 = claude && generation("opus") 以 ["4","5"|"6"|"8"] 开头
opus5   = claude && generation("opus") 以 ["5"] 开头
opus55  = claude && generation("opus") 以 ["5","5"] 开头（自然蕴含 opus5）
gemini3 = vendor=="google" && generation("gemini") 以 ["3"] 开头
gpt5    = vendor!="anthropic" && generation("gpt") 以 ["5"] 开头
gpt51 / gpt52 / gpt56 = gpt5 && generation("gpt") 以 ["5","1"|"2"|"6"] 开头
```

两个容易错的点：

- **代际只从一个来源取**：id 优先，只有 id 完全不带数字版本时才用显示名。若两份字符串各自独立匹配，`id=claude-opus-4-6` + `name=Opus 4.5` 会同时点亮 `is_opus45` 与 `is_opus46`，而这是一对互斥位；`opus5` + `opus55` 是唯一允许同开的组合（大版本 + 小版本）。
- **按 token/版本序列匹配，不按子串**：`grok-4.50` 是 `["4","50"]`，不等于 `["4","5"]`；`decomposer-7b` 的 token 是 `decomposer`，不是 `composer`。

前置条件与约束：

| 项 | 要求 |
| --- | --- |
| `vendor` | 必须留在白名单（`anthropic`/`openai`/`google`/`xai`/`zai`），否则客户端抛 `unrecognized-model-family` |
| `prompt_version` | 必须留在白名单（当前 `latest` / `haiku` / `cursor-0226` 合法） |
| 稳定性 | 只依赖 `display_name` / `model_id` / `providerType`，不依赖请求内容、回合数、工具开关 |
| 一致位 | Opus 5.5 必须 `is_opus5` 与 `is_opus55` 同开，否则沟通段不出现（见 3.4） |
| 测试 | `generation_bits_follow_the_stable_model_name`（派生）、`generations_come_from_the_id_before_the_display_name`（旧显示名不能覆盖新 id 代际）、`explicit_model_names_outrank_the_gateway_brand_for_bits`（provider 不回退覆盖名字），以及 wire 拷贝 `prompt_model_metadata_advertises_generation_bits` |

不建议做的：用 `feature_flags` 或按回合动态开关来控制这三段；也不建议让 provider 侧补写等价 prompt（那是另一条会破坏 provider 中立性的路径）。`reasoning_effort` 不从请求参数透传（effort 滑杆会改 prefix；见 `RUN_READY_PARITY.md` §D）。

---

## 7. 验证方法

```bash
# 1) 字段与生成点
rg -n "is_opus55" protocols/cursor/run_inference.proto
rg -n "prompt_model_metadata" server/src/cursor/inference/service.rs

# 2) 客户端是否有名字兜底（在本地 loop 路径上应只看到纯赋值）
rg -o '.{0,120}isOpus55:.{0,120}' /Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist/3891.js

# 3) 三段 prompt 的实际挂载点
rg -o '.{0,200}isOpus55&&.{0,200}' /Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-exec/dist/main.js

# 本仓库
cargo test -p nsh-app-cursor-byok-next --lib generation_bits
cargo test -p nsh-app-cursor-byok-next --lib prompt_model_metadata
```

证据版本：Cursor `3.30.14`（`/Applications/Cursor.app/Contents/Resources/app/package.json`）。升级 Cursor 后上述 bundle 中的函数名与段名可能变化，结论的验证方式不变。

---

## 8. `agent_mode_configs` / `use_new_plan_mode_prompts`

### 8.1 字段

```text
protocols/cursor/run_inference.proto
├── RunInferencePromptModelMetadata
│   ├── repeated RunInferenceAgentModeConfig agent_mode_configs = 46
│   └── optional bool use_new_plan_mode_prompts = 47
├── RunInferenceAgentModeConfig                        # 495–499 行
│   ├── string mode_id = 1                             # agent / chat / plan / debug / triage / multitask
│   ├── bool enable_ask_question_tool = 2              # 该 turn 是否广告 AskQuestion
│   └── optional RunInferenceSwitchModeToolConfig switch_mode_tool_config = 3
└── RunInferenceSwitchModeToolConfig { repeated string target_modes = 1 }
```

### 8.2 客户端消费链路（Cursor 3.32.10，`agent-host-daemon/dist/bin/daemon.cjs`）

```text
modeConfigFromWire(metadata)
├── agent_mode_configs 为空          → modeConfig = undefined（仅 Agent turn 用 PRE_MODE_CONFIG_AGENT_ONLY）
├── 逐行 unifiedModeIdToAgentMode    → agent/chat/plan/debug/triage/multitask；spec 与其他值被丢弃
└── use_new_plan_mode_prompts ?? false

modeConfigForTurn(modeConfig, turnMode, …)
└── 行缺失 → UnsupportedResolvedModelError("mode-config-unavailable") → 整个 turn 失败（仅 Agent 可退化）
```

每轮工具与 prompt 的取值：

| 消费者 | 取值 |
|---|---|
| `shouldEnableManagedLocalAskQuestionTool` | 当轮 mode 行的 `enableAskQuestionTool`；`rowFor` 找不到行会抛错 |
| `isManagedLocalAskQuestionDisabled` | `!plan 行的 enableAskQuestionTool` → plan 的 `PlanModeSystemReminder.askQuestionsInline` |
| `resolveManagedLocalSwitchModeToolConfig` | 当轮行的 `targetModes` 先按 `LOCAL_LOOP_SWITCH_MODE_TARGET_IDS`（= agent/plan/chat/debug/multitask）过滤，再决定是否广告 `SwitchMode` 工具与 `mode_selection` 段 |
| `SwitchModeUsageInstructionsSection` | `targetModes` 含 `plan` / `debug` 才出现对应 bullet |
| `useNewPlanModePrompts` | plan turn 的 `featureFlags.useNewPlanModePrompts`，切换 plan prompt 版本 |

`ask_question_config`（field 48）与 `agent_mode_configs` 是两条独立来源：前者只给 `toolName` / `autoRejectFirst`；当轮是否**广告**工具只看行的 `enableAskQuestionTool`。

### 8.3 upstream 实抓（`docs/up_sample.json`，Cursor 3.32.10 / grok-4.5）

| mode_id | enable_ask_question_tool | switch target_modes |
|---|---|---|
| agent | 缺省 false | `["plan","agent"]` |
| chat | 缺省 false | — |
| plan | 缺省 false | `["plan","agent"]` |
| debug | 缺省 false | — |
| triage | 缺省 false | — |
| multitask | 缺省 false | — |

`use_new_plan_mode_prompts = false`。

### 8.4 本地 loop 的取值决定

`apps/desktop/src/loop_service/handshake.rs` 的 `agent_mode_configs(&AskQuestionSettings)` 沿用 6 行与 `["plan","agent"]` 切换规则，而各模式的 `enable_ask_question_tool` 改为由 `catalog.json` 的 `askQuestion`（`AskQuestionSettings`）驱动并在系统设置中可配：

- 6 行齐全（缺行即 turn 失败）；
- 只有 `agent` 与 `plan` 带切换配置，目标固定 `["plan","agent"]`；`multitask` 由客户端在 root 会话里再过滤一次；
- `enable_ask_question_tool` 默认开启 `agent` 与 `plan`（其余 4 个模式为 `false`），同时在 `feature_flags` 中配套默认开启 `enableAntiAskQuestionToolDescription` 与 `askQuestionDecisionGuidance` 抑制 `Agent` 滥问；当全部模式均关闭时省略所有 `AskQuestion` 相关 flag 并让 `plan` 退回 inline 提问；
- `ask_question_config.auto_reject_first` 同样由 `AskQuestionSettings.auto_reject_first` 控制（默认 `false`）；
- `use_new_plan_mode_prompts = Some(false)`，与官方一致。

这不是“少广告一个工具”的取舍：`AskQuestion` 是否出现决定 plan turn 会不会走 inline 提问（`askQuestionsInline`），`SwitchMode` 目标决定模型能跳到哪些模式。字段位于 prompt 前缀的 mode 段，在一次 run 内固定不变，prefix cache 不受影响。

### 8.5 验证

```bash
# wire 对照
rg -n '"agent_mode_configs"' docs/up_sample.json docs/local_sample.json

# 客户端消费点
D=/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs
rg -o 'function modeConfigFromWire.{0,900}' $D
rg -o 'function resolveManagedLocalSwitchModeToolConfig.{0,400}' $D

# 本仓库
cargo test -p nsh-app-cursor-byok-next --lib agent_mode
```

---

## 9. `is_composer_matterhorn` 与 Composer 家族位

### 9.1 字段

```text
protocols/cursor/run_inference.proto
└── RunInferencePromptModelMetadata
    ├── bool is_composer1             = 24
    ├── bool is_composer15            = 25
    ├── bool is_composer2             = 26
    ├── bool is_composer_matterhorn   = 27   # ← 本节主题；Composer 家族最新一代
    ├── bool is_grok45_product_prompt = 28
    ├── bool is_raw_training_slug     = 29
    ├── bool is_grok46_product_prompt = 34
    ├── bool use_dsv3_harness         = 31
    ├── string persona                = 35
    └── map<string, RunInferenceFlagValue> feature_flags = 36
```

Matterhorn 是 Cursor 内部代号，客户端把它当“Composer 家族”的标签。家族成员由**模型 slug** 判定，不是由字段本身判定（`h2e` / `isComposerMatterhornProductSlug`）：

```text
composer-2.5 / composer-2-5 / composer-2.6 / composer-2-6 / *matterhorn* / vega / vega-fast
grok-4.5 / grok-4.6 / grok-4.6-fast
→ 家族 = "matterhorn"，prompt_version = "cursor-0226"
```

### 9.2 客户端消费链路（Cursor 3.32.10，`cursor-agent-host/dist/121.js` + `daemon.cjs`）

```text
RunInferenceRunReady.prompt_model_metadata
        │
        ▼  b(metadata, resolvedModelId)
   白名单：vendor ∈ {anthropic,openai,google,xai,zai,cursor,unknown}
           prompt_version ∈ {dsv3-1018,dsv3-1205,cursor-0226,latest,gpt5-codex,codex-cloud,haiku}
   逐字段纯赋值：isComposerMatterhorn: e.isComposerMatterhorn
        │  （不从 model 名反推；名字启发式只服务 Task 子代理与 dsv3 session options）
        ▼
   le(): promptModelInfo 为 undefined → UnsupportedResolvedModelError("unrecognized-model-family")
        │  “Local loop can't run this model”，不是静默降级
        ▼
   metadata.useDsv3Harness ? createManagedLocalDsv3AgentConfig(...) : createManagedLocalUnifiedAgentConfig(...)
```

`is_composer_matterhorn` 只在 **DSV3 配置分支**里有意义；`use_dsv3_harness=false` 时它基本是死字段。

| # | 客户端行为 | 命中条件 | 位置 |
|---|---|---|---|
| 1 | user_info prompt 换成 DSV3 变体（把 agent notes 行换成 `Note: Prefer using absolute paths…`） | `isDsv3() \|\| isComposerMatterhorn` | `fhe()` |
| 2 | 自定义 user rules 换成 `MATTERHORN_TRAINING_*` + skill/MCP 提醒 + Shell/Await 专用规则 | `isComposerMatterhorn && enableComposer2CustomUserRules`，`enableMatterhornPromptTweaks` 再细分 | `Uhe()` / `getComposer2CustomUserRulesForModel()` |
| 3 | 沟通风格默认 `simple`（只留 base 文本 + persona 行，不塞长通信块） | `communicationStyle ?? (isComposerMatterhorn ? "simple")` | `Dsv3Agent0226SharedPrefix` |
| 4 | MCP 文件系统工具名改 PascalCase（`CallMcpTool` / `ListMcpResources` / `FetchMcpResource`） | `isComposerMatterhorn && !isRawTrainingSlug` | `Rue()` / `_I()` |
| 5 | 启用“激进异步委派”multitask 指令 | `isComposer2 \|\| (isComposerMatterhorn && !isRawTrainingSlug)` | `usesAggressiveMultitaskInstructions()` |
| 6 | shell/wake 通知文案换 Composer 版 | `isComposer1/15/2/Matterhorn` | `isComposerModel()` |
| 7 | 行号策略：`enableLineNumbers=true, sparse=10` | `Lat() && promptVersion=="cursor-0226"` | `Mat()` |
| 8 | Ask 模式过滤编辑工具 | `Lat() && promptVersion=="dsv3-1018"` | `Bat()` |

### 9.3 配对位（只看 27 会误判）

```text
                       use_dsv3_harness = false        use_dsv3_harness = true
                    ┌──────────────────────────┬─────────────────────────────────────┐
is_composer_        │ 27 基本无效               │ prompt_version="cursor-0226"         │
matterhorn = false  │                          │  ├─ Composer-2 / 15 规则              │
                    ├──────────────────────────┼─────────────────────────────────────┤
is_composer_        │ 同上：没有 DSV3 配置，     │ Matterhorn 规则全套（DSV3 prompt、   │
matterhorn = true   │ 27 只影响少量 UI 判定      │ simple 沟通、PascalCase MCP、行号）    │
                    └──────────────────────────┴─────────────────────────────────────┘
```

| 配对位 | 作用 |
|---|---|
| `prompt_version` | 选 prompt 家族；`cursor-0226` 才进 `Dsv3Agent0226SharedPrefix`，27 的规则只在这里生效 |
| `use_dsv3_harness` | 选 `createManagedLocalDsv3AgentConfig` 还是 `Unified`；决定 persona 是否必需 |
| `is_raw_training_slug` | 与 27 组合 = 训练/eval 原始 checkpoint：关 MCP instructions、关 recent_agents、关 git user rules、关 AskQuestion 过滤，只留 UI 验证规则 |
| `persona` | dsv3 分支必需，必须在 `{anonymous,composer,auto,grok,grok-4.5,grok-4.6,grok-4.7}`；缺失 → `dsv3-persona-unavailable`（unified 分支不读，见 §12） |
| `is_grok45/46_product_prompt` | 叠加 thinking 默认值、Grok 46 通信 V2、AskQuestion 多选等 |

`27 + 29` 永远不是“顺手都填 true”：那是训练态，会主动裁掉 MCP 说明与 recent agents。

### 9.4 upstream 实抓（`docs/up_sample.json`，Cursor 3.32.10 / `cursor-grok-4.5-high`）

| 字段 | 抓包值 | 内置 pinned `grok-4.5` preset | 说明 |
|---|---|---|---|
| `vendor` / `prompt_version` | `cursor` / `cursor-0226` | 同 | Composer 家族固定 |
| `is_composer_matterhorn` | `true` | `true` | 典型 Matterhorn run |
| `is_grok45_product_prompt` | `true` | `true` | 与 27 联动 |
| `use_dsv3_harness` | `true` | `true` | 客户端才走 DSV3 配置 |
| `persona` / `self_identity_name` | `auto` / `Auto` | `grok-4.5` / `Grok 4.5` | 抓包落在 Auto picker：`persona` 同时是合法枚举值，`self_identity_name` 才是面向用户的名字；显式选 `grok-4.5` 时两者同族。见 §12 |

对照 `docs/local_sample.json`（本地 Magpie，对齐前抓包）：`vendor=openai`、`prompt_version=latest`、27/28/31 全缺、`feature_flags` 为空。当前代码已下发 25 键 `feature_flags`（见 `docs/protocol/cursor-feature-flags.md` §4），Composer 家族位仍关。

### 9.5 本地 loop 的取值决定

`apps/desktop/src/loop_service/inference/mod.rs` 的 `prompt_model_metadata()` 只做 wire 映射；`vendor`、`prompt_version` 与 Claude / GPT 家族位统一由 `loop_service/model_vendor.rs::identity()` 从稳定模型配置派生，模式表在 `loop_service/handshake.rs`：

- **27 及整组 Composer 家族位恒为 false**（`..Default::default()` + 注释指向本节）；
- `vendor` 按模型家族落 `anthropic` / `google` / `xai` / `zai` / `openai`（全在白名单内，识别不到落 `openai`；见 §10）；
- `prompt_version` 同样由稳定模型配置派生，见 §9.6：`haiku`（Haiku 读工具 schema）与 `cursor-0226`（Composer / Matterhorn / Vega / Grok slug），其余保持 `latest`；全部在白名单内，不会触发 `unrecognized-model-family`；
- 因为 `vendor` 不是 `cursor`，客户端走 unified local agent config，本 loop 的 prompt 与工具名不变；`is_composer_matterhorn` 即使为 true 也只在 DSV3 配置分支里生效；
- `persona="auto"`、`self_identity_name="Cursor"` 保持，不因模型名变化；
- 测试 `prompt_model_metadata_never_claims_a_composer_family` 用 `Composer 2.5 Fast / composer-2-6 / Vega / Grok 4.6 / Matterhorn` 五个显示名锁死：27/28/34/29/31 全 false、`userMessageTimestamps` / `useMinimalHarness` 不出现、`disableBackgroundTaskFollowUp` 显式 `false`、`resolved_model` 仍在。

为什么不开：插件模型名可以是任意字符串，slug 命中只说明**名字像**，不说明客户端的 Composer prompt、工具名、MCP 形态适配这个模型。开 27 会同时切掉 4 件事：本 loop 的 prompt、沟通风格、MCP 工具名大小写、user rules 套。它们都在 system prefix 里，一旦按名字或回合抖动就会破 prefix cache。

真要接 Composer 形态，必须整组一起开且由**稳定模型配置**派生：`vendor=cursor`、`prompt_version=cursor-0226`、`use_dsv3_harness=true`、`persona` 在白名单、`is_raw_training_slug=false`，同时把 prompt 与工具名改成 DSV3 版本。

### 9.6 `prompt_version` 的取值

白名单共 7 个值：`dsv3-1018`、`dsv3-1205`、`cursor-0226`、`latest`、`gpt5-codex`、`codex-cloud`、`haiku`。

```text
官方怎么选（daemon.cjs）
├── getComposerPromptModelInfoFields(family)
│   ├── matterhorn / composer-2          → vendor=cursor, promptVersion=cursor-0226
│   ├── composer-1.5                     → dsv3-1205
│   └── composer-1                       → dsv3-1018
├── gpt5-codex / codex-cloud             → codex 工具与 prompt（codex-cloud 仅 cloud testing）
└── 其余（含 pinned unclassified）        → latest；Claude Haiku 另发 haiku

本地 loop（loop_service/model_vendor.rs::prompt_version）
├── model_id / display_name 含 token haiku                   → "haiku"
├── 含 token composer / matterhorn / vega                     → "cursor-0226"
├── grok 代际（id 优先，显示名兜底）为 4.5 / 4.6 / 4.7        → "cursor-0226"
└── 其余                                                      → "latest"
```

三处匹配都是 **token + 版本序列**，不是子串：`decomposer-7b` 不等于 `composer`，`grok-4.50` 的版本是 `["4","50"]`，不等于 `["4","5"]`（因此保持 `latest`）；`grok-4.5-fast` 的数字段停在 `fast`，仍是 `["4","5"]`。`prompt_version` 属 system prefix 的一部分，名字按 token 精确匹配，避免给无关模型切到 Composer 的读工具 schema 与 git user rules。

客户端里 `prompt_version` 切换的东西（`cursor-agent-host/dist/agent-host-daemon`）：

| 分支 | 命中 | 影响 |
|---|---|---|
| `buildParametersSchema2` | `haiku` → `createParametersSchemaHaiku` | 读工具 schema 是 `{path, line_range}`，不是 `{target_file, offset, limit}` |
| 同上 | `cursor-0226` → latest schema + `includeNegativeOffset: true` | 读工具允许负 offset；`latest` 跟随客户端的 offset 支持 |
| `appliesExplicitOffsetLimitDescription` | `cursor-0226` / `haiku` → false | 读工具描述不展开 offset / limit 说明 |
| `shouldInjectComposerGitUserRules` | `cursor-0226` → true | 注入 Composer 版 git / PR user rules |
| `enableShellBlockUntilMs` | `cursor-0226` → 默认开 | shell 工具带 `block_until_ms` |
| `usesGpt54PromptStyle` 等 | `codex-*` | GPT Codex 专属 prompt 段 |

为什么不发 `cursor`：`vendor=cursor` 且 `plain prompt_version ∈ {dsv3-1018, dsv3-1205, cursor-0226}` 会让 `defaultAgentToolsGenerator` 直接抛错（"Tools for dsv3-1018 are handled in dsv31018ToolsGenerator"）；而本地 loop 发的是插件模型自己的工具名，不能交给 DSV3 工具生成器。`vendor` 保持在模型家族（`anthropic`/`openai`/`google`/`xai`/`zai`），`prompt_version` 单独派生，两端就都留在 unified 配置里。

代价与不变量：
- `cursor-0226` 带来的是**读工具 schema / git user rules / shell block_until** 等客户端侧变化，不改本 loop 自己发给 provider 的 system prompt（那是 `loop_service/project.rs` 的事）。但 `shouldInjectComposerGitUserRules` 确实会往 user rules 里插 git 段——这些段落在 system prefix 里，所以 `prompt_version` 必须由**稳定模型配置**派生，不能按回合变化。
- `haiku` 的 `line_range` schema 意味着客户端会按 `[start, end]` 发读请求；这条消息原样进 provider history，由插件网关/客户端工具执行接受，不需要本地额外适配。

### 9.7 验证

```bash
# wire 字段
rg -n "is_composer_matterhorn|use_dsv3_harness|is_raw_training_slug" protocols/cursor/run_inference.proto

# 客户端读取点（纯赋值 + 白名单）
A=/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist/121.js
rg -o '.{0,120}isComposerMatterhorn:.{0,120}' "$A"
rg -o 'KNOWN_VENDORS=\[[^]]*\]' \
   /Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs

# 家族 slug 判定与 prompt 分支
rg -o 'function h2e\(e\).{0,260}' /Applications/Cursor.app/Contents/Resources/app/extensions/cursor-local-agent-runtime/dist/main.js
rg -o 'function getComposer2CustomUserRulesForModel.{0,900}' \
   /Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs

# 本仓库
cargo test -p nsh-app-cursor-byok-next --lib prompt_model_metadata_never_claims_a_composer_family
cargo test -p nsh-app-cursor-byok-next --lib prompt_versions_follow_the_family_the_client_maps
```

---

## 10. `vendor`

### 10.1 字段

```text
protocols/cursor/run_inference.proto
└── RunInferencePromptModelMetadata
    └── string vendor = 1     # 服务端→客户端：模型家族标签
```

`vendor` 是 **server → client 的模型家族标签**，唯一作用是让客户端在本地拼 prompt / 选工具集时走哪个分支。它**不是 provider 提示**：既不会随请求发往 Anthropic/OpenAI/xAI，也不决定上游 API 形态（那是 `plugins/adapters/` 按插件 `protocol` 决定的）。

携带位置与其他身份位相同：`RunInferenceRunReady.prompt_model_metadata = 4`，每个 run 由 `RunRequest` 生成一次。

### 10.2 客户端消费链路（Cursor 3.32.10）

白名单准入（两份 bundle 同一逻辑）：

```text
cursor-agent-host/dist/121.js  module 26814   b(metadata, resolvedModelId)
cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs:26628  promptModelInfoFromWire
cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs:26630  KNOWN_VENDORS / KNOWN_PROMPT_VERSIONS

KNOWN_VENDORS = ["anthropic","openai","google","xai","zai","cursor","unknown"]
vendor = metadata.vendor === "gemini" ? "google" : KNOWN_VENDORS.find(== metadata.vendor)
vendor === undefined 或 prompt_version 不在白名单 → promptModelInfo = undefined
```

随后 `daemon.cjs:26659`：

```text
const modelInfo = metadata.promptModelInfo;
if (modelInfo === void 0) throw UnsupportedResolvedModelError("unrecognized-model-family", resolvedModelId)
```

错误文案（`daemon.cjs:26605`）：“This build does not recognize the model family of <model>. Update Cursor or disable agent_host_local_loop.” —— **整轮失败，不是静默降级**。`prompt_model_metadata` 整个缺失则更早失败（`metadata-unavailable`）。

| 发给客户端的值 | 结果 |
|---|---|
| `anthropic` / `openai` / `google` / `xai` / `zai` / `cursor` / `unknown` | 通过 |
| `gemini` | 通过，被当 `google` 的别名 |
| 空串、`magpie`、插件 id、其它任意字符串 | 整轮失败 |
| 字段整体缺失 | 更早失败（`metadata-unavailable`） |

通过白名单后，`vendor` 的消费点（行号随版本失效，检索方式见 10.5）：

| 消费者 | 条件 | 效果 | 证据 |
|---|---|---|---|
| `defaultAgentToolsGenerator` 工具集分支 | `anthropic` / `google` / `xai` / `zai` / `unknown` | `StrReplace` + `Write` | daemon.cjs:25091 |
| 同上 | `openai` 且 `isGpt5Family` | `ApplyPatch`（补丁改文件） | 同上 |
| 同上 | `openai` 且非 gpt5 | `StrReplace` + `Write` | 同上 |
| 同上 | `cursor` | 与 openai 同构；`cursor` + dsv3 `prompt_version`（`dsv3-1018`/`dsv3-1205`/`cursor-0226`）要求走 `dsv31018ToolsGenerator`，否则抛错 | daemon.cjs:25091、25092 |
| Computer Use | `anthropic` | 才启用 `computer` 工具与 V2 桌面通道 | daemon.cjs:19133、25099 |
| Semantic Search 工具参数 | `anthropic` | 注入 `{enabled, required, topK}`；其它 vendor 不注入 | daemon.cjs:25109 |
| MCP 工具 tuple schema 转换 | `anthropic`，或模型 id 以 `claude-` / `anthropic/claude-` 开头 | 才转换 | daemon.cjs:19397 |
| 工具参数解析失败提示 | `zai`（`GLM_TOOL_CALL_TEMPLATE_VENDOR`） | 追加「`<arg_key>` / `<arg_value>` 标签要写成 JSON」提示 | daemon.cjs:17994、18003 |
| 埋点 `modelLabels` / `promptPrefixObservation` | 任意 | 只做标签：`gemini`→`google`，空值→`unknown` | daemon.cjs:21780、26626 |

`vendor` 影响的是**工具定义集合与工具行为**（进而改变 tool 段 prompt），不改变通用 system prompt 正文的组织方式——后者由 `prompt_version` + `feature_flags` + 各 `is_*` 身份位控制（见 §1–§9）。

### 10.3 upstream 实抓

| 抓包 | `vendor` | 模型 | 客户端工具集 |
|---|---|---|---|
| `docs/up_sample.json:40` | `cursor` | `cursor-grok-4.5-high` | `cursor` 分支；`isGpt5Family=false` → `StrReplace`+`Write` |
| `docs/local_sample.json:32` | `openai` | `plugin:…/dumate/deepseek-v41-flash` | `openai` 分支；非 gpt5 → `StrReplace`+`Write` |

官方对 Cursor 自有模型（Composer、Grok）发 `cursor`，`prompt_version` 为 `cursor-0226`；本地 Magpie 发 `openai`/`anthropic`，`prompt_version` 为 `latest`。两者都在白名单内，所以握手通过。

### 10.4 本地 loop 的取值决定

```text
apps/desktop/src/loop_service/
├── model_vendor.rs
│    LocalModel { display_name, model_id, provider_type }   # 插件模型的三段稳定身份
│    prompt_vendor(model) → "anthropic" | "google" | "xai" | "zai" | "openai"
│    prompt_version(model) → "latest" | "haiku" | "cursor-0226"（见 §9.6）
│    identity(model) → Identity { vendor, prompt_version, claude, sonnet, gpt5 }
│         claude  = vendor == "anthropic" && 名字或 id 含 claude / sonnet / opus / haiku
│         gpt5    = vendor != "anthropic" && generation("gpt") 以 ["5"] 开头
│                     （代际取自 id，id 无数字版本时才用显示名；见 §6）
└── inference/
     begin()          model = configured.map(LocalModel { .. })      # 一次性快照
     prompt_model_metadata()
       identity = model_vendor::identity(self.model)   # 与 provider 报文形态无关
```

`prompt_vendor` 先按**来源可信度**取第一个命中的来源，再在来源内裁决家族：

```text
1. 插件 model_id      子串认族（`claude-sonnet-4.5`、`gemini-3-pro`）；
                      显式 GPT 名（`gpt-5-codex` / `o3`）在这里落 `openai`
2. display_name       同上，用于 id 是数字/代号时补家族
3. providerType       只做整词匹配（按 `- _ . /` 切分后的单词，或去掉分隔符整体）
4. 都不命中           → `openai`

同一来源内同时出现两个家族词时，按 anthropic → google → xai → zai 取先者
```

- **`providerType` 只做整词匹配**：它的值是产品身份（`magpie` / `plugin` / `z.ai`），只有当它本身就是一个厂商词（按 `- _ . /` 切分后的单词，或去掉分隔符整体）才算数。`notanthropic` 这种品牌不会被读成 `anthropic`。
- **插件 `model_id` / `display_name` 做子串匹配**：家族名天然嵌在更长名字里（`claude-sonnet-4.5`、`Gemini 3 Pro`）。
- **来源顺序即信息强度**：provider 是网关，`providerType` 只说明它提供什么端点，不说明模型是谁训练的。因此 `providerType="anthropic"` + `model_id="gemini-3-pro"` 落 `google`（并点亮 `is_gemini3`、摘要走 `generic`），`providerType="anthropic"` + `model_id="gpt-5-codex"` 落 `openai`（摘要走 `openai-compact`）；反方向 `providerType="openai"` + `model_id="claude-haiku-4.5"` 落 `anthropic`。按家族表顺序 `declared || named` 裁决会让网关品牌抢先，只有 Anthropic 因表里排第一才碰巧通过反方向用例。

| 同一来源内的家族裁决 | 落 `vendor` | `providerType` 整词 | id / 显示名子串 |
|---|---|---|---|
| 1 | `anthropic` | `anthropic` / `claude` | `anthropic` / `claude` / `sonnet` / `opus` / `haiku` |
| 2 | `google` | `google` / `gemini` | `google` / `gemini` / `gemma` |
| 3 | `xai` | `xai` / `grok` | `grok` |
| 4 | `zai` | `zai` / `zhipu` / `glm`（`z.ai` 也算） | `zhipu` / `glm` |
| 5（默认） | `openai` | 以上都不命中（含 DeepSeek / Qwen / Kimi / Mistral / 纯品牌名 / 空） |

- **协议名不是厂商名**：`messages` / `chat` / `responses` 说明的是**怎么调**这个模型，不是**谁训练的**。MiniMax、Kimi、DeepSeek 等网关都提供 Anthropic 兼容的 `POST /v1/messages`；把 `messages` 当家族词会把它们错标成 `anthropic`，于是客户端走 Anthropic 分支（MCP tuple schema 转换、computer-use 门、semantic-search 参数），工具面与真实模型不符。本仓库也没有任何代码会产出 `providerType="messages"`：Magpie 的 `protocol: "messages"` 在 `protocolName()` 里已映射为 `"anthropic"`（`crates/builtin-magpie/magpie/provider.ts:47`），上游 `ProviderType` 枚举只有 `openai-chat` / `openai-responses` / `anthropic` / `plugin`。

- **必须折叠成白名单值**：Magpie 内置 provider 的 `providerType` 是 `magpie`（`crates/builtin-magpie/magpie/provider.ts:110`），其它插件是 `plugin` 或任意串，直接透传会让整轮 local loop 以 `unrecognized-model-family` 失败。折叠只声明“工具集形态”，不改变上游协议——真正的报文形态由 `plugins/adapters/mod.rs` 的 `ProtocolKind::parse`（`openai-chat` / `openai-responses` / `anthropic`）决定。
- **为什么读模型 id 而不只读 `providerType`**：插件的 provider 是网关（Magpie / DuMate / TT Switch），`providerType` 只说明网关品牌，模型家族写在 `model_id`（`gemini-3-pro`、`grok-4.6`、`glm-5.3`、`claude-sonnet-5.5`）里。id 与显示名先认族、`providerType` 只做兜底，既避免“网关名不是厂商名 ⇒ 永远落 openai”，也避免“网关名恰好是某厂商 ⇒ 把别家模型错标过去”。
- **无法识别时用 `openai`，不用 `unknown`**：两者都能过白名单，但 `unknown` 与 `anthropic` / `google` / `xai` / `zai` 共用同一个工具集分支（`StrReplace` + `Write`），语义是“有个家族但这个工具不区分”；DeepSeek / Qwen / Kimi 这类没有专属分支的模型实际就是按通用 `openai` 形态服务的，标 `openai` 与实际情况一致，也不给客户端一个没有信息量的标签。
- **只依赖稳定模型配置**：`vendor` 经工具集分支改变工具定义，位于 prompt 前缀中；取值只能来自 `display_name` + `model_id` + `providerType`，不能按回合或请求内容翻转，否则 prefix cache 失效。
- **客户端比对是精确匹配**：`KNOWN_VENDORS.find(known === metadata.vendor)`，不做大小写折叠；本仓库只发小写字面量（`"anthropic"` / `"openai"` / `"google"` / `"xai"` / `"zai"`），从不回显插件的原始大小写。
- **只发已有分支的四个厂商**：`cursor` 与 `dsv3-*` 绑定（`vendor=cursor` + `isDsv3PromptVersion(promptVersion)` 要求走 `dsv31018ToolsGenerator`，否则抛错），`unknown` 无信息量，二者都不发。Gemini 3 的专属 prompt 段要求 `is_gemini3=true`，已由 `identity()` 在 `vendor=google` 且名称含 gemini 3 时点亮。
- **不要发的值**：`magpie`、`plugin`、空串、插件 id。它们唯一的结果是整轮失败。

### 10.5 验证

```bash
D=/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs
A=/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist/121.js

# 白名单与别名
rg -o 'KNOWN_VENDORS=\[[^]]*\]' "$D"
rg -o '.{0,150}function promptModelInfoFromWire.{0,400}' "$D"

# 硬失败点
rg -o 'unrecognized-model-family' "$D"

# 各消费点
rg -o 'switch\(props\.modelInfo\.vendor\).{0,700}' "$D"
rg -o 'modelInfo\?\.vendor!=="anthropic".{0,200}' "$D"
rg -o 'modelVendor===GLM_TOOL_CALL_TEMPLATE_VENDOR' "$D"
rg -o 'modelInfo\.vendor==="cursor"&&isDsv3PromptVersion' "$D"

# wire 对照
rg -n '"vendor"' docs/up_sample.json docs/local_sample.json

# 本仓库
cargo test -p nsh-app-cursor-byok-next --lib prompt_model_metadata
```

`model_vendor::prompt_vendor`（测试 `recognises_model_families_from_any_of_the_three_names`、`a_run_with_no_configured_model_uses_openai`）锁定识别规则：`providerType` 整词命中 `anthropic` / `claude`，或 id/名字含 `anthropic` / `claude` / `sonnet` / `opus` / `haiku` → `anthropic`；`google` / `gemini`（`providerType` 整词）或 `google` / `gemini` / `gemma`（名字）→ `google`；`xai` / `grok` → `xai`；`zai` / `zhipu` / `glm`（`z.ai` 同族）→ `zai`；`magpie` / `plugin` / 空串与 DeepSeek / Kimi / Qwen / Matterhorn 等无专属分支的模型 → `openai`。用例锁定三条误判防线：`providerType="notanthropic"` 与协议名 `messages` 都落 `openai`（只有真正的 Anthropic 端点才落 `anthropic`）；`providerType="anthropic"` + `gemini-3-pro` / `gpt-5-codex` 按 id 落 `google` / `openai`，不再被网关品牌抢先，反向 `providerType="openai"` + `claude-haiku-4.5` 仍落 `anthropic`。`a_precise_model_name_outranks_the_gateway_brand` 同时断言 vendor、`self_summary_flavor` 与完整代际位集合，把“元数据三处一起错”锁成一个用例；`explicit_model_names_outrank_the_gateway_brand_for_bits` 断言代际位同样按 id 走。`prompt_versions_follow_the_family_the_client_maps` 锁定 `prompt_version` 的三个取值（`haiku` / `cursor-0226` / `latest`），并锁定 token 边界：`decomposer-7b`、`grok-4.50` 保持 `latest`，`grok-4.5-fast` 命中 `cursor-0226`。`prompt_model_metadata_family_bits_follow_the_folded_vendor` 锁定 `is_claude_4x` / `is_sonnet4` / `is_gpt5` 跟着折叠后的 vendor 走，`prompt_model_metadata_sends_allowlisted_vendors_and_prompt_versions` 锁定 wire 值只落在白名单。

---

## 11. `estimated_cache_ttl_ms`

### 11.1 字段

```text
protocols/cursor/run_inference.proto
└── RunInferencePromptModelMetadata
    └── optional int32 estimated_cache_ttl_ms = 33     # 服务端→客户端：provider 前缀缓存窗口（毫秒）
```

它是**模型缓存窗口的声明**，不是 provider 参数：既不作为请求字段发给 Anthropic/OpenAI，也不改变 `cache_control` 的形态。它的唯一作用是在客户端生成 `Await` 工具 description 时，把「等待切片建议」对齐到这个窗口。

```text
server: run_ready.prompt_model_metadata.estimated_cache_ttl_ms
   │      (field 33；每个 run 一次，随 RunInferenceRunReady 下发)
   ▼  client: 121.js b() 纯赋值 → estimatedCacheTTLMs
   ▼  commonOptions → await 工具 props.promptCacheTTLMs
   ▼  prompt: Await 的 description 文本（tool 定义前缀的一部分）
   ▼  provider: 只看到被改写的 description，看不到这个数字
```

它与 `RunInferencePromptCacheRefillConfig`（`RunReady.prompt_cache_refill = 25`，`idle_threshold_ms`）是**两件不同的事**：后者控制客户端是否在空闲后重放上一轮请求以「预热」缓存，前者只控制等待建议的措辞。本地 loop 两个都没广告。

### 11.2 客户端消费链路（Cursor 3.32.10）

```text
extensions/cursor-agent-host/dist/121.js
  module 26814 b(metadata, resolvedModelId)
    └── estimatedCacheTtlMs: e.estimatedCacheTtlMs      # 纯赋值，不从模型名反推
  module …（工具集构造）… void 0 === t.estimatedCacheTtlMs
    ? {} : { estimatedCacheTTLMs: t.estimatedCacheTtlMs }

extensions/cursor-agent-host/dist/7764.js
  await 工具的两个生成分支（DSV3 / 默认工具集）各有一处
  props.promptCacheTTLMs: e.estimatedCacheTTLMs
  I3({ … promptCacheTTLMs }) → description 文本

extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs
  同上：props.promptCacheTTLMs: props.estimatedCacheTTLMs / buildNotifyFirstAwaitDescription
  formatPromptCacheTTLWaitGuidance(ms) → 分档文案
```

全 bundle 里 `estimatedCacheTTLMs` 的读取点只有 `Await` 工具 description 及相关 props 传递（另有一个覆盖来源，见 11.4），没有任何 prompt 分支、工具集或上游请求体读它。

这条链上有两种拼写，检索时都要覆盖：wire 反序列化出来的 metadata 字段叫 `estimatedCacheTtlMs`（`121.js` 的 `b()`），传给工具 props 后变成 `estimatedCacheTTLMs`（`7764.js` / daemon 的 `props.estimatedCacheTTLMs`）。

`Await` 只在这个 `prompt_version` 分支里使用该值：`cursor-0226` / `dsv3-1205` / `dsv3-1018` / `gpt5-codex` / `codex-cloud` / `latest` / `haiku`。本地 loop 派生的三个值（`latest`、`haiku`、`cursor-0226`，见 §9.6）都在其中，所以分支一定命中。若不填，客户端走 `perCallLimitMs` 的固定文案，不会报错，也不会关闭任何 prompt 分支——这点与 §9/§10 的布尔位和标签位不同：缺省是安全的降级。

还有一层门控（容易漏）：`getDescription6` 只在 **`enableJobCompletionNotifications === true`** 时调用 `buildNotifyFirstAwaitDescription`（TTL 文案在这里）；否则调用 `buildLegacyAwaitDescription`，那段文本**完全不读 TTL**。判据在 `7764.js` 的 `ld(e)` / daemon 的 `shouldEnableJobCompletionNotifications`：

```js
enableJobCompletionNotifications = featureFlags?.disableBackgroundTaskFollowUp === false
```

也就是说：`estimated_cache_ttl_ms` 只在 `prompt_version` 命中 + `disableBackgroundTaskFollowUp` 显式为 `false` 时才影响 prompt。upstream `docs/up_sample.json:253` 正是 `false`；本地 A6 已把该位置成显式 `false`（`J` 兜底），门控打开，但 TTL 本身仍留空，走 notify-first Await 描述的通用 `60–270s` 切片。

### 11.3 生成的文案（`formatPromptCacheTTLWaitGuidance`）

`ttlSeconds = round(ms/1000)`，`ttlMinutes = round(ttlSeconds/60)`：

| 分档 | 生成的 `Await` 描述片段（节选） |
|---|---|
| `ttlMinutes == 1` | `When waiting further, avoid round 1-minute waits: prefer slices of up to {30}s (keeps prompt cache warm) or {240}s+ (one cache miss buys a long wait).` |
| `1 ≤ ttlMinutes ≤ 30` | `When waiting further, avoid round {n}-minute waits: prefer slices of 60–{ttl-30}s (keeps prompt cache warm) or {4×ttl}s+ (one cache miss buys a long wait).` |
| `ttlMinutes ≤ 360`（含 1h） | `When waiting further, avoid waiting {h}h or more: prefer slices of 60s-{m-1}m (keeps prompt cache warm). Size slices based on expected progress; when progress is unclear, exponential backoff is useful.` |
| `> 360` | `When waiting further, size slices based on expected progress. When progress is unclear, exponential backoff is useful.` |
| **未下发**（`undefined`） | `perCallLimitMs < 20min`：`prefer slices of 60–270s, which keep the prompt cache warm.`；否则 `prefer slices of 60–270s (keeps prompt cache warm) or 1200s+ (one cache miss buys a long wait).` |

用途一句话：**让模型在轮询长任务（`Await`）时的切片长度落在缓存命中窗口内**，避免每次等待都让整段 prompt 打成 cache miss 重付。

同一段文案在 `I3` 里还会按 `compact` 分叉：`compact && hasShell && !enableSubagentAwaiting` 走精简版，把 TTL 建议放在 “Size `block_until_ms` to the command's expected runtime. {guidance}” 这一行；非 compact 走 “When you monitor closely … {guidance}”。两处用的是同一份 `formatPromptCacheTTLWaitGuidance` 结果。

### 11.4 upstream 实抓与覆盖来源

| 来源 | 值 | 说明 |
|---|---|---|
| `docs/up_sample.json:46` | `3600000`（1h） | Cursor 3.32.10 / `cursor-grok-4.5-high`；同抓包 `feature_flags.disableBackgroundTaskFollowUp = false`（`:253`），所以确实走 TTL 文案 |
| `agent-host/dist/main.js`、`daemon.cjs` 静态模型表 | `grok-4.5` / `grok-4.6` 的 `answer` = `36e5`；`unclassified` 代理 = `3e5`（5min） | 客户端内置的模型默认值 |
| 模型元数据 `cache_ttl_ms` | 覆盖上面两项 | `createPrivateInferenceModelMetadata`：`estimatedCacheTtlMs: model.cacheTtlMs ?? admitted.estimatedCacheTtlMs`；`cacheTtlMs` 由模型表 `cache_ttl_ms` 解析 |

注意：`Await` 的描述由客户端生成，本地 loop 无法替换这段文案，只能靠发 / 不发这个字段来选「按 TTL 分档」还是「固定 60–270s」。

### 11.5 本地 loop 的取值决定

```text
apps/desktop/src/loop_service/inference/mod.rs
└── prompt_model_metadata()
     estimated_cache_ttl_ms: 未设置（..Default::default() → None；门控见 §11.2）
```

- **为什么不填**：这个值必须来自**插件模型已知的 provider 缓存策略**。`LocalModel` 只有 `display_name / model_id / provider_type`（见 `model_vendor.rs`），没有任何「缓存窗口」来源；按厂商猜（anthropic → 5min、openai → 5–10min 不透明、grok → 1h）会把猜测写进 prompt 前缀，且和 `plugins/adapters/anthropic.rs` 实际发送的 `cache_control: {type: ephemeral}`（默认 5 分钟）可能不一致。
- **缺省的后果**：`disableBackgroundTaskFollowUp` 已显式为 `false`，客户端走 notify-first Await 描述；TTL 未填时切片建议是通用 `60–270s` / `1200s+`。行为正确，只是等待建议不知道具体窗口；对 BYOK 场景（很多上游根本没有可配置 TTL、或由网关决定）这是更保守的选择。
- **门控已开、值仍空**（§11.2）：A6 把 `disableBackgroundTaskFollowUp` 置成 `false` 之后，填了 TTL 就会进 prompt。所以更不能猜：没有稳定缓存窗口来源就继续留空。
- **若要补齐**：值只能由稳定模型配置推导（插件模型描述新增的缓存窗口字段，或 `protocol` + 模型家族常量），不能按回合/请求变化——它在 tool 定义前缀里，翻转会让 prefix cache 失效；并且应与 `plugins/adapters/` 真正发送的 `cache_control` 策略对齐，否则 prompt 说 1h、报文只保 5min。
- **单位与类型**：`int32` 毫秒，上限约 24.8 天。未知就不要填：走通用回退比填错值好。

### 11.6 与 provider 侧 `cache_control.ttl` 的关系

两者不是一回事，不要用一个代替另一个：

| 层 | 字段 | 谁消费 | 效果 |
|---|---|---|---|
| Cursor 协议 | `prompt_model_metadata.estimated_cache_ttl_ms` | 客户端 | 改 `Await` 工具 description 措辞 |
| 客户端 → provider | `cache_control: {type:"ephemeral"}` / `{type:"ephemeral", ttl:"1h"}` | Anthropic | 真正决定 provider 缓存多久 |

Cursor 客户端的 `InferenceCacheControl` wire schema 只有 `type`（`static $() → "InferenceCacheControl|1 type 9"`），即客户端构造的 `cache_control` 不带 `ttl`；proto 里的 `ClaudeCacheTtlPolicy`（`STANDARD_5M` / `EXTENDED_1H`）属于团队 `GetTeamPromptCachingSettings`，与这条 run_ready 字段无关。本地 loop 的 `plugins/adapters/anthropic.rs` 目前只发 `{type:"ephemeral"}`；若要利用 Anthropic 的 1h 缓存，需要在那里显式加 `ttl`，而不是只填这个元数据字段。

### 11.7 验证

```bash
A=/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist
D=$A/agent-host-daemon/dist/bin/daemon.cjs

# 唯一消费点：await 工具 description
rg -o 'promptCacheTTLMs:e\.estimatedCacheTTLMs' $A/7764.js
rg -o 'promptCacheTTLMs:props\.estimatedCacheTTLMs' "$D"
rg -o 'function formatPromptCacheTTLWaitGuidance.{0,900}' "$D"

# 门控：TTL 文案只在 enableJobCompletionNotifications 时使用
rg -o 'function ld\(e\)\{.{0,120}' $A/7764.js
rg -o 'function shouldEnableJobCompletionNotifications[^}]*\}' "$D"
rg -n 'disableBackgroundTaskFollowUp' docs/up_sample.json

# 赋值链（纯赋值，无名字反推）
rg -o '.{0,120}estimatedCacheTTLMs:t\.estimatedCacheTtlMs.{0,80}' $A/121.js

# 覆盖来源
rg -o 'estimatedCacheTtlMs:model\.cacheTtlMs\?\?.{0,80}' "$D"
rg -o '"estimatedCacheTtlMs":[0-9]+' $A/main.js | sort | uniq -c

# wire 对照
rg -n 'estimated_cache_ttl_ms' docs/up_sample.json protocols/cursor/run_inference.proto

# 本仓库（未设置，靠 Default）
rg -n 'estimated_cache_ttl_ms' apps/desktop/src
```

---

## 12. `persona` 与 `self_identity_name`

### 12.1 字段

```text
protocols/cursor/run_inference.proto
└── RunInferencePromptModelMetadata
    ├── string persona = 35              # DSV3 分支的「自称」枚举；只对 dsv3 配置生效
    └── string self_identity_name = 44   # unified 分支的「自称」自由文本；DSV3 分支也用它
```

两者都是 **server → client 的自称标签**，不改 provider 请求，唯一作用是改 system prompt 开头那句「你是谁」以及 communication 段里的自称行。区别只在**客户端读哪一条、谁做白名单**：

| 位 | 客户端读取方 | 取值类型 | 不在白名单时 |
|---|---|---|---|
| `persona` | 仅 `createManagedLocalDsv3AgentConfig` | 枚举 7 值 | 被过滤成 `undefined` → 整轮抛 `dsv3-persona-unavailable` |
| `self_identity_name` | unified + DSV3 两条路都读 | **无枚举**，任意 UTF-8 字符串 | 无白名单；空串 → `undefined` → 兜底 `"Cursor"` |

`self_identity_name` **没有选项表**：客户端不做白名单、不做大小写折叠、不做本地化，原样插进 prompt。实际出现过的值只有以下几类：

| 值 | 来源 | 说明 |
|---|---|---|
| `"Auto"` | `docs/up_sample.json:591` | 用户在 picker 里选 Auto；unified + `latest` 时直接进首句 |
| `"Grok 4.5"` / `"Grok 4.6"` | daemon 的 pinned 预设 | 显式选该模型时的固定组合 |
| `<modelName>` | `unpinned(modelName)` | 客户端给未收录模型的兜底，值就是 model id |
| `""`（未设） | 客户端 `unclassified` 基座 | 落 `undefined` → `"Cursor"` |
| `"Cursor"` | 本仓库、`docs/local_sample.json:36` | 中性名，也是空串的兜底值 |
| `"Composer"` | 客户端内部硬编码 | composer-2 云测试 prompt 覆盖用，服务端设不了 |

### 12.2 客户端消费链路（Cursor 3.32.10，`121.js` + `daemon.cjs`）

```text
RunInferenceRunReady.prompt_model_metadata
        │
        ▼  cursor-agent-host/dist/121.js  module 26814
    KNOWN_PERSONAS = ["anonymous","composer","auto","grok",
                      "grok-4.5","grok-4.6","grok-4.7"]
    persona: KNOWN_PERSONAS.find(known => known === metadata.persona)   # 精确匹配，不折叠大小写
    nameWeTellTheModelToCallItself:
        metadata.selfIdentityName === "" ? undefined : metadata.selfIdentityName
        │                                                              # 空串即「没填」
        ▼  daemon.cjs  selfIdentityName(metadata)
    = metadata.nameWeTellTheModelToCallItself ?? "Cursor"
        │
        ├── useDsv3Harness = false ──► createManagedLocalUnifiedAgentConfig
        │       只读 nameWeTellTheModelToCallItself；persona 完全不参与
        │       prompt: "You are an AI coding assistant, powered by <name>."
        │
        └── useDsv3Harness = true  ──► createManagedLocalDsv3AgentConfig
                persona === undefined → throw UnsupportedResolvedModelError(
                                            "dsv3-persona-unavailable", resolvedModelId)
                prompt: Dsv3Agent0226SharedPrefix({ persona, ... })
                  ├── 头部 "powered by ${POWERED_BY_NAME_BY_PERSONA[persona]}"
                  └── communication 段 persona 行（switch 命中才追加）
```

`dsv3-persona-unavailable` 的用户可见文案（`daemon.cjs`）：

> The server sent no self-identification persona for `<model>`. The backend may predate persona delivery, or this build does not recognize the persona; update Cursor, retry later, or disable agent_host_local_loop.

注意判据是 `persona === undefined`，而 `persona` 已被白名单过滤——所以**空串、大小写不符（`"Auto"`）、未收录的值（`"gemini"`）三者等价于「没发」**，在 DSV3 分支都是整轮失败，不会降级成无自称。

`self_identity_name` 没有这层门控：空串只导致兜底 `"Cursor"`，任何字符串都会原样进 prompt。两个分支的落点不同：

| 分支 | 模板 | 文件 |
|---|---|---|
| unified | `You are an AI coding assistant, powered by <name>.` | `DefaultSystemPromptComponent`（daemon.cjs） |
| unified（codex 系） | `You are <name>. ...` | `openAICodexAgentPrefix` |
| DSV3 `cursor-0226` | `You are an AI coding assistant, powered by ${POWERED_BY_NAME_BY_PERSONA[persona]}.` | `Dsv3Agent0226SharedPrefix` |
| DSV3 `dsv3-1205` | `You are an AI coding assistant, powered by Composer.`（写死） | `Dsv3Agent1205SharedPrefix` |
| DSV3 `dsv3-1018` | `You are a powerful agentic AI coding assistant powered by Cursor.`（写死） | `Dsv3Agent1018SharedPrefix` |

即：**只有 `cursor-0226` 的 DSV3 prompt 会从 `persona` 取 powered-by 名字**；1205/1018 写死。`persona` 在 1205/1018 里只决定 communication 段有没有自称行（见 12.3）。

### 12.3 各 persona 值产出的文本

`Dsv3Agent0226SharedPrefix`（`cursor-0226`）：

| persona | powered by | communication 段追加的自称行 |
|---|---|---|
| `auto` | `Composer` | `You are Auto, an agent router designed by Cursor. If asked who you are or what your model name is, this is the correct response.` |
| `composer` | `Composer` | `IMPORTANT: You are Composer, a language model trained by Cursor. If asked who you are or what your model name is, this is the correct response.` |
| `grok` | `Grok` | `IMPORTANT: You are Grok. If asked who you are or what your model name is, this is the correct response.` |
| `grok-4.5` | `Cursor Grok 4.5` | `IMPORTANT: You are Cursor Grok 4.5, a language model jointly trained and owned by SpaceXAI and Cursor. …` |
| `grok-4.6` | `Cursor Grok 4.6` | `IMPORTANT: You are Cursor Grok 4.6, … SpaceXAI and Cursor. …` |
| `grok-4.7` | `Grok 4.7` | `IMPORTANT: You are Grok 4.7, a language model trained by SpaceXAI. …` |
| `anonymous` | `Composer` | 无（`default: return void 0`） |

`POWERED_BY_NAME_BY_PERSONA = {anonymous:"Composer", auto:"Composer", composer:"Composer", grok:"Grok", "grok-4.5":"Cursor Grok 4.5", "grok-4.6":"Cursor Grok 4.6", "grok-4.7":"Grok 4.7"}`。

自称行插在 communication 段的哪个位置由 `communicationStyle` 决定：

- `default`（非 Matterhorn）：4 条固定规则（markdown 格式 / 不泄露 system prompt / 少用 LLM 腔 / 直接）→ 自称行 → “工具名用自然语言”；
- `simple`（`isComposerMatterhorn=true` 时的默认值）：只留 base 一句 + 自称行，不塞长篇通信块；
- `rl`：只有 base 一句，自称行不出现（训练/评测态）。

`dsv3-1018` / `dsv3-1205` 的 switch 只处理 `auto` / `composer`，其余落 `default: break`，且这两版都先把 `grok*` 折叠成 `composer`（`legacyPersona`）：

```js
legacyPersona = persona === "grok" || persona.startsWith("grok-4.") ? "composer" : persona
case "composer": 追加两行
  "IMPORTANT: You are Composer, a language model trained by Cursor. …"
  "IMPORTANT: You are not gpt-4/5, grok, gemini, claude sonnet/opus, nor any publicly known language model"
```

### 12.4 upstream 实抓与客户端内置预设

| 来源 | `persona` | `self_identity_name` | 说明 |
|---|---|---|---|
| `docs/up_sample.json:47` / `:591` | `auto` | `Auto` | Cursor 3.32.10，resolved model = `cursor-grok-4.5-high` |
| pinned 预设 `grok-4.5`（daemon 内置表） | `grok-4.5` | `Grok 4.5` | 同一模型家族的固定组合 |
| pinned 预设 `grok-4.6`（daemon 内置表） | `grok-4.6` | `Grok 4.6` | 同上 |
| pinned 内置 `unclassified` 基座 | `anonymous` | 空串（未设）→ 兜底 `Cursor` | 未收录模型走这条 |
| 未 pinned 的模型名（`unpinned(modelName)`） | 继承 `anonymous` | **被改写成 `modelName`** | 客户端自己兜底，不是服务端决定 |
| `docs/local_sample.json:35` / `:36` | `auto` | `Cursor` | 本地 Magpie |

`docs/up_sample.json` 里 `persona=auto` / `self_identity_name=Auto` 而 pinned 预设是 `grok-4.5` / `Grok 4.5`，两个位回答的是**两个不同的问题**：

```text
persona            ← resolved model 的家族   （Auto picker 路由到 grok-4.5 ⇒ 家族位 grok-4.5）
self_identity_name ← 用户在 picker 里选的名字（选的是 Auto ⇒ 自称 "Auto"）
```

`up_sample` 的抓包落在 Auto picker 上，所以 `persona` 保留 `auto`（Auto 本身也是一个合法的 persona 值），`self_identity_name` 才是面向用户的那个名字。pinned 预设出现在用户显式选了 `grok-4.5` 时，此时两者同族。

### 12.5 本地 loop 的取值决定

```text
apps/desktop/src/loop_service/inference/mod.rs
└── prompt_model_metadata()
     persona:            "auto"      # 常量
     self_identity_name: "Cursor"    # 常量
     use_dsv3_harness:   未设 → false（见 §9.5）
```

- **`persona` 在我们的路径上是死字段**：`use_dsv3_harness=false` ⇒ 客户端走 `createManagedLocalUnifiedAgentConfig`，那条路径只调用 `selfIdentityName(metadata)`，从不读 `persona`。写 `"auto"` 是为了「万一 DSV3 分支打开时也在白名单内」，同时保持常量、不随模型名抖动。
- **真正生效的是 `self_identity_name`**：unified 分支的 `DefaultSystemPromptComponent` 渲染 `You are an AI coding assistant, powered by Cursor.`——我们 provider 侧看到的这句话来自 field 44，而不是 field 35。
- **为什么不自称具体模型**：插件模型名是任意字符串（`plugin:…/dumate/deepseek-v41-flash`、`Composer 2.5 Fast`），直接回显会得到「powered by dev.cursorbyoknext…」这类无语义文本，且不同模型之间会让 system prefix 抖动。`"Cursor"` 与上游 `unclassified` 基座一致，是唯一稳定的中性值。
- **`"Cursor"` 与上游预设的差别**：上游 pinned/unpinned 会写 `modelName`（`"Auto"`、`"Grok 4.5"`），本地 loop 写 `"Cursor"`。这是一处**已知差异**（`docs/diff.md` §1 已记录 `vendor/prompt_version/self_identity_name` 三件套）。它只影响首句自称，不影响工具集、prompt 分支或任何握手检查；改成 `modelName` 反而会把插件的品牌名放进 prompt 前缀。
- **`persona` 若将来要接 DSV3 分支**：必须与 resolved model 的家族一致（Grok 模型 → `grok-4.x`，Composer → `composer`），且必须整组一起开（`vendor=cursor` + `prompt_version=cursor-0226` + `use_dsv3_harness=true` + `is_raw_training_slug=false`，见 §9.5）。只填 `persona` 不开 harness 不会生效；开 harness 却发 `"Auto"` 或空值则整轮 `dsv3-persona-unavailable`。
- **稳定性**：两个位都在 system prefix 开头，且都只依赖常量 / 稳定模型配置，不按回合变化，prefix cache 不受影响。

### 12.6 验证

```bash
A=/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist
D=$A/agent-host-daemon/dist/bin/daemon.cjs

# 白名单与精确匹配（persona 被过滤成 undefined 的机制）
rg -o 'KNOWN_PERSONAS=\[[^]]*\]' "$D"
rg -o 'persona:KNOWN_PERSONAS\.find\([^)]*\)' "$D"
rg -o 'persona:p\.find\(\(t=>t===e\.persona\)\)' $A/121.js

# 硬失败点
rg -o '.{0,200}dsv3-persona-unavailable.{0,200}' "$D"

# 两个分支各自的读取点
rg -o 'createManagedLocalDsv3AgentConfig.{0,600}' "$D" | rg -o 'persona.{0,120}'
rg -o 'nameWeTellTheModelToCallItself:selfIdentityName\(metadata\)' "$D"

# powered-by 模板与 persona 文案表
rg -o 'POWERED_BY_NAME_BY_PERSONA=\{[^}]*\}' "$D"
rg -o 'function Dsv3Agent0226SharedPrefix.{0,2600}' "$D"
rg -o 'powered by"," ",nameWeTellTheModelToCallItself,"\."' "$D"

# 旧版 DSV3 的 legacyPersona 折叠
rg -o 'const legacyPersona=props\.persona.{0,200}' "$D"

# 客户端内置预设（unclassified / grok-4.5 / grok-4.6）
rg -o 'persona:"anonymous",promptVersion:"latest"' "$D"
rg -o 'persona:"grok-4\.5",promptVersion:"cursor-0226",selfIdentityName:"Grok 4\.5"' "$D"
rg -o 'metadata\.selfIdentityName=modelName' "$D"

# wire 对照
rg -n '"persona"|"self_identity_name"' docs/up_sample.json docs/local_sample.json
rg -n 'persona = 35|self_identity_name = 44' protocols/cursor/run_inference.proto

# 本仓库
rg -n 'persona|self_identity_name' apps/desktop/src/loop_service/inference/mod.rs
cargo test -p nsh-app-cursor-byok-next --lib prompt_model_metadata_keeps_the_identity_fields_constant
```

`prompt_model_metadata_keeps_the_identity_fields_constant` 用 DeepSeek / Opus 5.5 / Grok 4.6 / Matterhorn / 空模型五个输入锁死 `persona="auto"` 与 `self_identity_name="Cursor"` 都不随模型变化：前者在 unified 路径上是死字段，后者是真正进 prompt 的「powered by」名字，两者都必须留在常量位。