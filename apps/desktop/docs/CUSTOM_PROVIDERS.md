# 自定义供应商（Standalone Custom Providers）

参考界面：Magpie「模型 / 供应商」主列表与自定义供应商详情页；架构上完全独立于 QuickJS 插件宿主与 `.byokplugin` 包目录，由原生 Rust 存储与共享协议适配器直接驱动。

## 模块结构

```text
apps/desktop/src/
├── storage/
│   ├── mod.rs                # 原生共享原子写边界（供 providers/plugins/harness/calls 等复用）
│   └── atomic.rs             # temp + rename 原子落盘（含 write_with_mode）
├── model/
│   ├── mod.rs                # CatalogModel 统一模型目录描述符与调度元信息
│   └── id.rs                 # CUSTOM_MODEL_ID_PREFIX ("custom:") 与 ADAPTER_ID_PREFIX ("plugin:")
├── providers/
│   ├── mod.rs                # 对外入口：shared_store() / stream_model() / Bridge 类型重导出
│   ├── store.rs              # Store：providers.json 持久化、多密钥轮询、脱敏快照、CRUD
│   ├── client.rs             # resolve_endpoint / resolve_models_url / auth_headers / stream_model
│   ├── fetch.rs              # GET /models 拉取与有界 JSON 解析（4 MiB；普通 30s，探测前 8s）
│   ├── detect.rs             # 添加表单的协议探测：流式最小请求问 Chat / Responses / Anthropic / Gemini，读到首字即返回
│   ├── bridge.rs             # #[class] Providers 异步桥接（仅暴露脱敏视图）
│   └── adapters/             # 原先 plugins/adapters/* 下沉后的共享协议适配器
│       ├── mod.rs            # ProtocolKind + PreparedBody + prepare_stream_request / execute_stream
│       ├── chat.rs           # OpenAI Chat Completions 流式适配器
│       ├── responses.rs      # OpenAI Responses 流式适配器
│       ├── anthropic.rs      # Anthropic Messages 流式适配器
│       ├── gemini.rs         # Gemini GenerateContent 原生流式适配器与签名回放
│       └── system_one.rs     # System One / Decisions 非流式分类适配器
└── screens/
    ├── Providers.tsx         # 供应商列表页（搜索/打码工具栏、启用列表、可折叠已关闭区）
    ├── ProviderAddDialog.tsx # Magpie 式添加表单：两列、协议芯片、检测协议、字母图标、获取模型
    ├── providerForm.ts       # Base URL 按协议改写、模型 ID 拆分
    ├── ProviderDetail.tsx    # 供应商详情对话框（基本信息、多密钥轮询、分组模型芯片、草稿与右键菜单）
    ├── providerModelGroups.ts # 模型按厂商分组的固定顺序与启发式识别
    └── ModelSettingsDialog.tsx # 单个模型的完整设置对话框（只写草稿，不直接落盘）
```

`src/ui/Chip.tsx`：共用的大圆角切换芯片（主色淡底 + `✓` 预留槽位表示已选），被 `ProviderAddDialog` 的候选模型、`ProviderDetail` 的模型目录与 `ModelSettingsDialog` 的推理档位共用；模型目录通过 `children` 把协议 / 上下文 / 图片 / 草稿 / 测试徽标挂在同一个芯片里。

同时已接入以下宿主模块：

- `src/backend/{mod.rs,catalog.rs}`：合并已启用自定义供应商（且至少有一个已启用密钥与已启用模型）到 `available_models()`；`catalog.json` 的 `hideOfficialModels` 为真时改为只下发本地目录。
- `src/loop_service/inference/mod.rs`：根据 `custom:` 前缀把本地循环推理分发到 `providers::stream_model`。
- `src/calls/mod.rs`：按 `custom://<provider>` 记录自定义供应商调用，保持 `CallRecorder` 与凭据脱敏链路一致。

## 与 Magpie 供应商系统的对照与差异

| 维度 | Magpie 原版对照 | Cursor-BYOK-Next 实现 | 原因 |
|---|---|---|---|
| 宿主归属 | 通过插件网关与套餐视图统一展示 | 独立 Rust `ProviderStore` 与 `Providers` 页面，与 `Plugins` 解耦 | 本阶段优先落地纯自定义供应商，避免与插件 VM 状态耦合 |
| 协议适配 | 插件 JS 侧或独立适配器处理 | 共享 `providers/adapters/` 原生适配器（`openai-chat` / `openai-responses` / `anthropic` / `gemini`） | 与插件复用同一套请求编码、SSE 解析与敏感头过滤，消除重复逻辑 |
| 协议选择 | 供应商协议选择 | 供应商默认协议 + 可选单模型协议覆盖（`protocol: Option<ProtocolKind>`） | 同一兼容网关常混合路由 OpenAI 与 Claude 系列模型 |
| 密钥管理 | 多密钥管理与列表页「账号打码」切换 | 每供应商维护多个密钥（备注 / 启停 / 轮询索引），`账号打码` 控制列表与详情脱敏显示 | 支持多 key 负载均衡，同时保护录屏或共享屏幕时的片段预览 |
| 模型目录 | 同步 `/models`、手动配置；模型行右键菜单（测试 / 复制 ID / 图片开关 / 设置）；改动先写 `draft.modelPrefs`，保存时一次落盘 | `GET /models` 拉取 + 搜索多选弹窗 + 手动添加；模型行右键菜单与「模型设置」对话框；改动写 `draftModels`，页面「保存更改」一次 `updateModels` | 同时兼容提供标准 `/models` 与仅文档给出模型 ID 的上游；草稿层让多项模型修改只产生一次原子写盘 |
| 添加表单 | 两列编辑器：协议芯片、检测协议、字母图标、逗号分隔模型；framed sheet 给标题栏 / 字段区 / 按钮栏划定高度，字段区滚动；有未保存输入时 Cancel / Escape / 点遮罩先问 Discard | `Dialog size="sheet"`（860×720、`max-h-[88%]`）原生 Inspector Sheet（与详情页同构）：固定 `bg-popover` 实时预览页头（可点击头像切换域名/名称首字母）+ `bg-background` 滚动凹槽（基本信息、协议探测、模型目录三张 `bg-card` 卡片，`InspectorRow` 对齐）+ 固定 `bg-popover` 底栏；协议包含 Chat / Responses / Anthropic / Gemini / System One；名称 / Base URL / 密钥 / 模型 / 试用模型 / 候选草稿任一有内容时，关闭前弹出放弃确认（空表单直接关） | 与详情页形成连续一致的 Inspector Sheet 体验；探测区块放在 Base URL 与 API 密钥之后以符合填写顺序；不存图标文件、去掉无实际调用价值的端点预览与高级开关；NSH 的 `closeOnEscape` / `closeOnBackdropPress` 必须在 dirty 时预先关掉 |
| 协议探测 | `Detect APIs` 对每个协议发流式最小请求，读到首个 delta 即返回；每协议挑为它而生的模型；连不上的 host 一次判死 | `providers.detectProtocols` / `detectModels`，12s 超时、10s 连接上限，最多 30 个模型、8 并发（见下文「协议探测的请求形态」） | 添加时就能知道中转站讲哪种协议，不必先保存再试；耗时按首字算而不是整轮回复 |
| 未保存就拉模型 | 添加表单 `Fetch models` 用当前 URL+密钥问 `/models` | `providers.previewModels`，保存前不写盘；拉取后以芯片展示候选模型，带实时「已选 n / all」计数与「全选 / 全不选」按钮 | 与 Magpie 一样：先挑模型再添加；一键全选 / 全不选避免逐个点选 |
| 余额查询与批量模式 | 行内显示余额、工具栏「选择」批量编辑 | v1 暂不包含余额查询与批量选择模式 | 先收敛核心配置、多密钥轮询与 Cursor 端到端推理闭环 |

## 模型芯片选中态（2026-12-04，2026-12-05 改为大圆角胶囊）

候选模型与供应商详情页的模型目录共用 `ui/Chip`（基于 `nsh/base` 的 `Button`，`selected` 交给读屏器播报），一次点选即切换；详情页通过 `children` 在同一个芯片尾部挂协议 / 上下文 / 图片 / 草稿 / 测试徽标，两边外观一致：

| 状态 | 样式 | 说明 |
|---|---|---|
| 未选 | `rounded-full border-border bg-transparent` + `text-muted-foreground` | 发丝描边胶囊，hover 提亮描边与背景，active 再抬一档 |
| 已选 | `rounded-full border-primary/40 bg-primary/10` + `text-primary font-medium`，标签前加 `✓` | 与详情页模型芯片同一套：主色淡底 + 主色描边 + 对勾；亮暗外观都靠这三样表达选中，不依赖实心填充 |

原因：供应商详情页的模型芯片本就是「大圆角胶囊 + 主色淡底 + ✓」，添加表单的候选芯片原先用 `rounded-(--radius)` 与实心 `primary` 填充，两处视觉不一致。统一成胶囊后未选中与已选中的轮廓不变，选中状态用对勾与主色直接读出来，不靠填充深浅。对勾外面套一个固定宽度的槽位，未选中时槽位仍在、只是不画对勾，所以点选只换描边/底色/对勾，芯片宽度不会变。

验证：`nsh check`、`nsh test`（候选芯片、模型设置与详情页模型列表用例）。

## 供应商详情页页头（2026-12-07）

原先「返回 / 名称 / 主机 / 启停开关 / 删除」整行是 `PageScroll` 内容的第一项，滚到页面底部的模型目录时它跟着滚出视口，想回列表只能先把滚动条拉回顶部。现在与 `CallDetails` 一致：页头与操作错误行钉在滚动区外，`PageScroll` 只承载卡片，页头底部一条 `border-border/60` 发丝线划定滚动边界，内外共用 `px-4` 内缩。

原因：返回是离开本页的唯一入口，任何滚动位置都必须可点；NSH 的 `Scroll` 没有 sticky，把页头放到滚动区外是唯一不依赖滚动位置的做法。操作错误行一并与页头钉住，模型测试 / Local Magpie 同步失败时不会随内容滚走。

返回改成一个图标按钮（`ui/IconButton` + `arrowLeft`，`size="md"` 即 32pt 命中框、18pt 字形、`variant="ghost"` 不画自己的描边），`label` 仍是 `common.back`，所以读屏器、tooltip 与 `provider-detail-back` 这个 testID 都不变。图标在 `assets/icons/lucide.json` 登记为 `arrowLeft`（lucide `arrow-left`）后由 `npm run icons:sync` 生成，没有手写 SVG。这样页头一行只剩「图标 / 名称 / 主机 / 开关 / 删除」，给长供应商名留出更多宽度。

`IconButton` 的 `size` 只决定命中框与字形（24pt / 14pt 与 32pt / 18pt），观感由新增的 `variant`（默认 `ghost`，`outline` 保留原来的描边方块）决定：图标按钮放页头时与旁边的开关、删除同一行高，却不会多画一个边框。`Overview` 的刷新按钮显式写 `variant="outline"` 维持原样。

验证：`nsh check`、`nsh test`；`test-fixtures/Visual.test.tsx` 改为滚到模型目录后直接点 `provider-detail-back`，不再先滚回顶部。

## 供应商详情改为对话框（2026-12-07）

列表行点击不再切换整页，改为打开 `ui/Dialog` 的 sheet：`ProviderDetailDialog`（`ProviderDetail.tsx`）以 `size="sheet"` 给出 860×640 的有界框架，`ProviderDetail` 自带的 `PageScroll` 在框内滚动，标题区与底部「关闭」按钮固定。上一节的页头保留在对话框内容顶部：名称 / 主机 / 开关 / 删除仍随详情一起展示，返回箭头移除，关闭统一交给对话框按钮（testID `provider-detail-close`；按 Escape / 点背景同样走这个按钮的路径）。

关闭仍先过脏检查：`ProviderDetailDialog` 的关闭入口只 bump `closeTick`，`ProviderDetail` 的 effect 收到后调用原来的 `requestBack()`，有草稿就弹「放弃未保存的更改？」，确认后才 `onBack()` 关对话框。`Dialog` 同时设 `closeOnEscape={false}` / `closeOnBackdropPress={false}`，避免原生关闭绕过确认。

一个必须记住的坑：对话框的 `open` 只能绑定稳定的选择状态（`selectedId !== null`），**不能绑定 `selectedProvider() !== null`**。后者依赖供应商快照，保存或启用开关都会重算 `open`；NSH 会因此重建对话框的 children，`ProviderDetail` 随之重新挂载，刚写入的「已保存」与草稿一起丢失（表现为保存后按钮已禁用、却没有“已保存”）。同一原因下 `ProviderDetailDialog` 常驻在列表页，`ProviderDetail` 在第一次选中供应商后锁存挂载（`mounted` 只从 false 变 true 一次），供应商快照的后续更新不会再让它重挂载。

验证：`nsh check`、`nsh test`（创建供应商后保存、脏草稿关闭确认、Local Magpie 同步后关闭、列表删除确认全部覆盖）；`nsh test test-fixtures/Visual.test.tsx --target macos` 的红/亮两套截图确认 sheet 内滚动、固定标题与关闭按钮。

## 供应商详情视觉重设计（2026-12-08）

为消除「通用对话框标题 + 详情标题」双页头、多层套框与长表单双栏拉伸问题，将 `ProviderDetail` 收敛为原生 macOS Inspector Sheet 形态：

| 改动点 | 改前 | 现设计 | 原因 |
|---|---|---|---|
| Sheet 框架（`ui/Dialog.tsx`） | 通用 `py-5` + 独立「供应商详情」标题 + 独立底部「关闭」行 | `size="sheet"` 时去掉通用标题与通用底部栏（保留 `accessibilityLabel`），交由子视图渲染贴边页头与底栏 | 消除双页头与割裂的底部按钮区（`放弃更改 / 保存更改` 与 `关闭` 分处两行） |
| 详情页头（`ProviderDetail.tsx`） | 纯文本名称 + 徽章 + 主机，下方多一层「基本信息」大卡片 | 固定 `bg-popover` 贴边页头：`LetterMark`（36pt）+ 名称/徽章 + 状态点/同步时间/主机/协议副标题 + 右侧操作（「立即同步」或「删除」）与总开关 | 一眼建立对象身份、当前在线/同步状态与主开关，不再需要通用「供应商详情」标题 |
| 滚动区与分组卡片 | `bg-popover` 上堆叠三层嵌套边框（`Surface` 内再套 `bg-muted/30` 边框盒） | 滚动视口使用 `bg-background` 作为凹槽底色，各区块（基本信息、API 密钥、模型目录）以 eyebrow 标题 + 单层 `bg-card` 卡片承载 | 利用背景明度差与单层 `border-border/60` 形成清晰层次，取消内嵌边框盒 |
| 表单行（`ui/FormRow.tsx` `InspectorRow` + `ui/Field.tsx` `FieldInput` / `DirInput`） | 每个控件垂直堆叠标签与全宽输入框 | 水平键值行：`w-28` 左标签 + `flex-1` 控件，行间用 `border-t border-border/50` 发丝线分隔；URL 与目录路径使用 `font-mono text-xs`；目录选择按钮改用 `outline` 方框图标按钮 | 在 860px 宽 sheet 中形成稳定的垂直对齐脊线，显著降低纵向高度与视觉散乱度 |
| 固定底栏 | 保存与放弃按钮缩在「基本信息」卡片底部，「关闭」孤立在 sheet 最底行 | 固定 `bg-popover` 底栏左侧展示状态点与保存/未保存提示，右侧统一收口 `放弃更改`、`保存更改`、竖线分隔与 `关闭` | 无论是改基本信息、目录还是模型草稿，保存与关闭都在同一操作焦距内 |

## 添加供应商弹窗视觉重设计（2026-12-08）

为对齐 `ProviderDetail` 的 macOS Inspector Sheet 形态、修正操作顺序并收敛暗色边框与分段器质感，对 `ProviderAddDialog` 与共用 `ui/` 基础控件做如下重设计：

| 改动点 | 改前 | 现设计 | 原因 |
|---|---|---|---|
| Sheet 框架与层次 | `Dialog size="xl"` 扁平单层 `bg-popover` + 5 个浮动 `FormRow` + 底部大块空白 | `Dialog size="sheet"`：固定 `bg-popover` 实时预览页头 + `bg-background` 滚动凹槽 + 3 张单层 `bg-card` 卡片（`基本信息`、`协议探测`、`模型目录`）+ 固定 `bg-popover` 底栏 | 与添加后自动打开的 `ProviderDetail` 保持完全同构的材质层次与 `w-28` 垂直对齐脊线 |
| 页头身份预览 | 表单中部单独占一行的 `?` 图标行 | 36pt 可点击头像触发器（未输入时为 `primary/10` 主色图标块，输入后实时切换为 `LetterMark`），右侧动态预览名称徽章、状态点、解析后端点 URL、协议与模型数 | 消除空表单 `?` 占用主区并即时反馈 `respellUrl` 解析结果 |
| 工作流顺序与探测反馈 | 「检测协议」挤在 Base URL 行内、位于 API 密钥之前；结果矩阵直接输出 `"✓"` / `"✗"` 字符 | 探测独立成第二张卡片置于 Base URL 与密钥之后；结果摘要行展示可用比例与「使用这些」，协议结果与逐模型矩阵使用 SVG `check` / `x` 图标与等宽毫秒徽标 | 用户填好 URL 与密钥后再发起探测；矢量图标与列头让矩阵状态清晰可读 |
| 暗色令牌与控件统一 | `dark.input` `#52525b`、`segment-selected` `#52525c`、`ChoiceGroup` 圆角 `rounded-sm` 与全宽拉伸、`Chip`/`GroupHeading` 文本 `✓` | 调柔暗色 `input`（`#43434c`）与 `segment-selected`（`#3a3a44`）；`ChoiceGroup` 改为 `w-fit` + `rounded-(--radius-inset)` / `rounded-(--radius)` 同心圆角；`SecretInput` 使用等宽输入与图标化 `secondary` 切换按钮；全应用 `✓` 文本统一改为 Lucide SVG `check` | 消除暗色下输入框刺眼边框与分段器粉白描边，保证所有选中对勾遵守 SVG 图标规范 |

## 协议探测的请求形态（2026-12-04，对齐 Magpie `probe`）

原实现每条探测发非流式请求、读完整个 body：点击「检测协议」的耗时等于「整轮生成 + 中转站缓冲」，在真实中转站上要好几秒。现按 Magpie 的 `probe` / `streamAnswer` / `detectModel` / `withUnreached` / `DetectModels` 改写 `detect.rs`，耗时改为「首字延迟」。

| 维度 | Magpie | 改前 | 现在 | 原因 |
|---|---|---|---|---|
| 请求体 | `stream: true`（`internal/provider/test.go` 的 `probeStreaming`） | 无 `stream` 字段 | Chat / Responses / Anthropic 带 `stream: true`；Gemini 由 `:streamGenerateContent?alt=sse` 表达流式 | 非流式要等上游生成完整回复；流式在第一个 token 就有答案 |
| 读到哪 | `streamAnswer`：读到第一个 delta，或流里第一个 error | 读到 8 KiB 或 EOF | `first_word()`：逐行解析 `data:`，首个 content delta 立即返回；`type:"error"` / `response.failed` 立即失败 | 同上；`MAX_PROBE_STREAM_BYTES` 1 MiB 兜底 |
| 模型选择 | 每协议一个 `detectModel`，候选按探测成本排序 | 同一个模型打三个协议，取「手输 → picked 首个 → 列表字母序首个」 | `pick_model()`：Claude → Messages、OpenAI 系（`gpt-`/`codex`/`o<n>`）→ Responses、Gemini / Gemma → GenerateContent、其余 → Chat；只有一个候选时所有协议共用（手输模型的语义不变） | 错族模型会被上游重试/排队，白等超时。**按成本的排序没有移植**：`model/` 目录没有价格字段，`byProbeCost` 在这里会变成猜 |
| 不可聊模型 | embedding/rerank 在 Chat 的 `/embeddings`·`/rerank` 问；image 模型跳过 | 无判断，照发 | `unaskable()` 直接给原因、不发请求（embedding / rerank / image / speech / transcription） | 适配器没有 retrieval 端点，发出去只会等超时 |
| 连不上 | `connectWait` 10s，同一 host 一次判死（`withUnreached`） | 每条探测各吃满 12s；「每个模型」8/4 并发下会被重复等 | 探测专用 client（`HttpClients::probe_client_for`）`connect_timeout` 10s；`Probe` 按 host 记一次失败，后续探测立即返回同样的话 | 死 host 的成本从「批次数 × 12s」降到一次 |
| 超时 | 12s（detect）/ 20s（test） | 12s | 12s，超时文案「no answer in 12s」 | 对齐 |
| 失败重试 | 400 时换 token 字段 / 「Stream must be set to true」时改流式（`probeAt`） | 无 | 只加反向的一条：400/422 且错误里提到 stream（如 "streaming is not supported"）时去掉 `stream` 重发一次 | 换流式后，只能收整包的中转站会假失败；token 字段重试与「必须流式」的重试没有移植（默认就发流式，遇不到后者） |
| 每模型探测 | `DetectMax` 30、`DetectWide` 8 | 8 / 4 | 30 / 8，结果按 `[模型][协议]` 固定顺序 | 与上游一致，且网格顺序不再取决于谁先返回 |
| 探测前的模型列表 | 8s 上限（`catalog.FetchURL`） | 30s，且串行挡在探测前 | `fetch::probe_models`，8s | 列表慢时不该让探测先等半分钟 |
| 结果呈现 | 全部返回后一次画 | 同 | 同（未改） | 逐条回填要改 `#[class]` 桥的返回形状，留待有需求时再做 |

`Detection.ms` 现在表示「到首字的时间」，与 Magpie 的 `Result.Millis` 一致，不再是整轮响应耗时。

未移植（只影响「判断准不准」，不影响「快不快」）：`missingV1`（404 后换 `/v1` 再问）、`NotAnAPIReply`（中转站网页回 200 不算答案）、400 的 `max_tokens`/`max_completion_tokens` 字段重试、Stop（中止整次探测）。

验证：`cargo clippy -p nsh-app-cursor-byok-next --all-targets --all-features -- -D warnings` 全绿；`cargo test -p nsh-app-cursor-byok-next --lib providers::` 全绿。新增测试：`answers_at_the_first_word_without_reading_the_rest`（服务端 6s 后才结束的流，3s 内拿到答案）、`a_stream_error_inside_200_fails_the_probe`、`a_relay_that_refuses_the_stream_is_asked_whole`、`an_unreachable_host_is_said_once_per_run`、`picks_a_model_made_for_each_protocol`、`leaves_out_models_no_chat_probe_can_read`、`reads_the_first_word_of_a_stream`、`probe_body_asks_for_a_stream`。

## 模型行右键菜单与草稿层（2026-12-04）

模型目录每一行的左侧信息区包在 `ui/Menu.tsx` 的 `ContextMenu` 里（右侧「设置 / 开关 / 删除」按钮不在菜单触发区内）。菜单顺序对齐 Magpie，只去掉供应商代理、账户与 Grok 概念：

| 菜单项 | 行为 | 落盘 |
|---|---|---|
| 测试此模型 | `providers.testModel(providerId, modelId)`：忽略供应商与模型自身的 `enabled`，但要求存在启用的密钥；只问该模型生效的协议，读到首字即返回 | 不写盘、不写 `calls.db`；行内显示 `测试中…` / `123 ms` / `未通过`（完整错误放 tooltip） |
| 复制模型 ID | `copyText(model.id)` | 不写盘 |
| 关闭 / 开启图片输入 | 按生效值取反，写入 `draftModels` | 只写草稿 |
| 模型设置… | 打开 `ModelSettingsDialog`，保存后写 `draftModels` | 只写草稿 |

添加表单里从 `/models` 拉到的候选芯片同样有右键菜单：测试此模型（用表单当前的 Base URL / 协议 / 密钥调 `providers.testPreviewModel`，不保存供应商）、复制模型 ID、暂存图片输入、打开模型设置；测试结果直接显示在芯片旁，图片与协议不显示徽标。设置对话框的改动写 `candidateDrafts`，提交「添加」时随 `addModels` 一起落盘；只改候选草稿也会让表单算作有未保存内容，关闭前先确认。

草稿语义（对齐 Magpie `draft.modelPrefs`）：

- `draftModels = Record<model id, ProviderModelView>`，只保存被改过的模型；条目值是完整模型视图，不是 partial patch。
- 行内、徽标、设置对话框都读 `effectiveModel(id) = draftModels[id] ?? provider.models`；有草稿的行显示「未保存」警告徽标。
- 点「保存更改」：基本字段脏 → `updateProvider`；草稿非空 → 一次 `providers.updateModels(providerId, updatesJson)`；两步都成功才清空草稿。
- `update_models` 在同一个 `mutate` 里先校验全部草稿再写入：任一模型非法或同一 ID 出现两次，整批不落盘。
- 点「放弃更改」清空草稿并回到快照；带草稿返回列表先弹「放弃未保存的更改？」。
- 设置对话框的「恢复默认」只删除当前模型的草稿条目；「取消」丢弃本次对话框编辑。

`ModelSettingsDialog` 字段（2c 全量）：
名称、只读模型 ID、协议覆盖、上下文窗口、最大输出 Token、接受图片、提供 Fast、推理档位（low / medium / high / xhigh / max）、价格（输入 / 输出 / 缓存读 / 缓存写 / 缓存写 1h，每 1M Token）+ 长上下文价格档（`above` 起）、系统提示词（追加到 Cursor 的 instructions 之前）、请求头（名称 / 值）。

Rust 侧对应字段：`CustomModelRecord` / `ProviderModelSnapshot` 新增 `context_window`、`price`（`ModelPrice` + `ModelPriceTier`）、`efforts`、`fast`、`system_prompt`、`headers`（`ModelHeader`，`Debug` 脱敏 value）。`CatalogModel` 同步携带 `context_window` / `efforts` / `fast`，`backend/catalog.rs` 据此收窄 picker 的上下文档位、推理档位与 Fast 变体。窗口不等于固定档位时，picker 另给一行该窗口本身的自定义档（见下节）。

价格消费方：`CallRecord.estimated_cost_usd` 在读取 `calls.db` 时按模型当前价格与 token 数计算（长上下文档按输入 token 命中的最高 `above` 档），不写回 SQLite；调用详细页显示「预估费用」，无价格显示 `—`。

未移植：供应商代理（proxy）项与 Magpie 的账户 / Grok 概念；设置里不做端点预览、模型导入导出。

验证补充：`App.test.tsx` 的「添加供应商的候选模型右键菜单可测试、复制、暂存图片与模型设置」覆盖候选芯片的四项菜单，以及设置草稿随「添加」写入。

验证：`nsh test App.test.tsx` 新增「模型行右键菜单提供测试、复制、图片开关与模型设置，改动先暂存再一次性保存」；Rust `store.rs` 新增新字段 round-trip、`update_models` 批量原子性与单模型测试目标；`detect.rs` 新增只问指定协议；`client.rs` 新增系统提示词 / 请求头进入上游请求；`backend/catalog.rs` 新增上下文 / 档位 / Fast 收窄。

## 供应商模型列表：按 id 前缀分组的芯片（2026-12-05）

模型目录从「每行一个模型 + 右侧设置/开关/删除」改成 Magpie 编辑器式的分组芯片网格，分组取模型 id 第一个 `/` 之前的前缀（`aihub-openai/gpt-6-astra` → `aihub-openai`）：

```text
模型目录  1 / 1 已启用
aihub-openai ✓            grok ✓
  [✓ GPT-6 Astra  922k]    [✓ Grok 4.6 @ 500k  500k] [✓ Grok 4.7 @ 500k  500k]
  [✓ GPT-6.2 Sol  500k]
runtoken ✓
  [✓ Claude Opus 5.5  1.0M] [✓ Claude Sonnet 5.5  1.0M]
```

每个组块仍是「组名一行 + 芯片一行」；外层是 `flex-row flex-wrap`，一个组块能整个放进上一行就并排，放不进才换行。单组内芯片仍按该组可用的宽度换行。

| 维度 | 行为 |
|---|---|
| 分组 | `providerModelGroups.ts` 取模型 id 第一个 `/` 之前的前缀为组名；组按首次出现顺序排列，组内保持供应商返回顺序；没有前缀（如手写的 `gpt-5`）归「其他」 |
| 组名 | 点组名整组启停：全组已启用时点一下停用全部，否则启用全部；一次 `providers.setModelsEnabled` 原子写入。全组启用时组名变主色并带 `✓`。添加表单的候选分组标题与详情页共用 `ui/GroupHeading` |
| 芯片 | 左侧 `✓` 表示已启用；标签取显示名并去掉 `/` 前缀；上下文窗口显示 `1.0M` / `128k`；未保存与测试结果作为小徽标跟在后面。图片与协议不在芯片上显示，放到模型设置里看 |
| 点击 | 点芯片切换该模型的 `enabled`（与旧开关一致，立即调 `setModelEnabled`） |
| 右键 | 测试此模型 / 复制模型 ID / 图片开关 / 模型设置… / 移除模型；原有行内按钮移除，删除改从这里走 |
| 折叠 | 首次最多显示 12 个芯片，余下按 `显示其余 N 个` 展开；展开后可 `收起` |

添加表单里从 `/models` 拉到的候选芯片也用同一套前缀分组，标题就是前缀（`aihub-openai`、`codearts`、`grok`…）。组名本身就是切换控件：该组未全选时点一下补齐组内全部候选，已全选时再点一下清空该组；全选时组名变主色并带 `✓`。弹窗顶部仍保留对所有组的全局「全选 / 全不选」，两处都实时反映「已选 n / all」计数。

与截图的差异：截图里的 `0.12×` 是 Magpie 的套餐计费倍率（`m.rate`），自定义供应商的模型没有这个字段，本实现不伪造倍率，只显示来自 `context_window` 的上下文徽标；Magpie 的发布日期排序也没有数据来源，因此同组按上游顺序保留。分组不再猜厂商（id 里没有 `maker` 字段），直接信上游 id 自带的厂商前缀。

验证：`providerModelGroups.test.ts` 覆盖分组顺序、厂商识别与「其他」兜底；`App.test.tsx` 覆盖分组标题、`1.0M` 徽标、12 个上限的折叠/展开，以及右键菜单中的「移除模型」项。

## 利用 `/models` 的能力元数据（2026-12-05）

`GET /models` 返回的不只是 `id`/`display_name`：每条还带上下文窗口、最大输出、模态、价格、推理档位、服务档位与原生端点。此前只取 id 与显示名，模型的窗口 / 价格 / 推理 / 图片 / 协议全部留空，用户得逐个手填。现在 `providers/fetch.rs` 的 `FetchedModel` 解析这些字段，`FetchedModelView` 原样镜像给 TSX，添加表单据此预填。

| `/models` 字段 | 落到 | 规则 |
|---|---|---|
| `display_name` | 模型显示名 | 空则回退 `id` |
| `context_window` / `context_length` | `contextWindow` | 取先有且 `>0`；不读 `max_context_window`（语义含输出，易夸大） |
| `max_output_tokens` | `maxOutputTokens` | `>0` 才取 |
| `modalities.input` 含 `image` / `pdf` | `images` | |
| `pricing.prompt` / `completion` / `input_cache_read` / `input_cache_write` | `price` | OpenRouter 风格「每 token」，×1e6 换成每百万并四舍五入到 1e-6；无长上下文分档 |
| `reasoning_levels` | `efforts` | 只保留 `low`/`medium`/`high`/`xhigh`/`max`（`none`/`ultra` 丢掉）；五个都在 → `None`（全开） |
| `service_tiers` | `fast` | 有档位 → `true`；缺失或空 → `false` |
| `native_endpoints` | 单模型 `protocol` | 恰好命中支持的协议之一 → 该协议；命中多个 → `None`，交给供应商默认 |

行为差异（相对此前只发 `{id}`）：

- 添加表单 `candidateBase` 用上述字段构造草稿；即使一个芯片都不改，`submit` 也按 `candidateModel(id)` 落盘完整字段（此前 `candidateDrafts()[id] ?? { id }` 把元数据全丢了）。
- 候选芯片标签改成「显示名 · 上下文」（同一供应商内显示名唯一）；候选芯片与保存后的模型芯片都不加图片 / 协议徽标，能力差异放到模型设置里看。
- 详情页「从接口拉取模型」勾选后以 camelCase 全字段 `addModels` 提交。此前发的是 `display_name` / snake_case，`AddModelInput`（`rename_all = "camelCase"`）会把 `displayName` 当缺省，显示名与最大输出实际被丢弃；手动「添加模型」同样从 `display_name` / `max_output_tokens` 修正为 `displayName` / `maxOutputTokens`。

已知限制：价格按「每 token」解释；若某上游 `/models` 直接给每百万价格会被放大 100 万倍，需在模型设置里手改。

验证：`cargo test -p nsh-app-cursor-byok-next --lib providers::` 新增 `reads_the_capabilities_a_model_list_advertises`（窗口/输出/图片/价格/协议/档位）、`keeps_only_the_effort_depths_the_picker_knows_and_single_protocols`（档位过滤、单/多协议、无 fast）；`App.test.tsx` 新增「添加供应商时把 /models 的上下文与显示名预填进模型」。图片与协议预填由上述 Rust 单测覆盖（芯片上不再显示徽标）。`cargo clippy`、`deslop-please`、`nsh check`、`nsh test` 全绿。

## 模型显示名不再拼供应商名（2026-12-05）

Cursor 的模型选择器已经按 vendor（`CatalogModel::provider_type`，即供应商名）分组，模型标签再拼一遍供应商名只会把标签写成 `DeepSeek-V4.1-Flash-1017 · CodeArts · magpie`（前两段来自上游 `/models` 的显示名，最后一段是应用拼的）。现在 `providers/store.rs::catalog_model` 只取模型自己的显示名，空则回退 `id`，不再追加 ` · <provider.name>`；`vendor` 仍按原样单独传给选择器，所以不同供应商下的同名模型在分组上依旧分得开。上游显示名自带厂商后缀（如 `… · CodeArts`）时原样保留。

验证：`providers::` 的目录断言改为 `GPT-5`，`backend::catalog` 的 `available_models_includes_enabled_custom_provider_models` 同步为 `GPT-5`。Cursor 侧读取的是现算的 `AvailableModels`，重启应用（重新接管）后选择器即显示新标签。

## 分组芯片不再重复组标题里的供应商（2026-12-07）

供应商详情页的「模型目录」与添加弹窗的 `/models` 候选，都以模型 id 的前缀（`aihub-openai/gpt-6-astra` → `aihub-openai`）分组，组标题已经写着供应商。上游显示名自带 ` · <provider>` 后缀时，芯片会写成 `✓ GPT-6 Astra · aihub-openai`，与组标题重复。

现在 `screens/providerModelGroups.ts::modelLabel` 是分组芯片显示名的唯一取法：取 `displayName`（空则 `id`），去掉最后一个 `/` 之前的路径段，再去掉末尾与组标题指向同一供应商的 ` · <suffix>`。比较前把两边压成小写字母与数字，所以 `runToken` / `runtoken`、`CodeArts` / `codearts` 视为同一供应商；后缀是该供应商标签的前缀时也算同一家（`AIHub` 对 `aihub-openai`）。组标题为空（`Other`）或后缀指别的名字时原样保留，避免误删模型自身名字里的 ` · `。

`ProviderDetail.tsx` 把组前缀传给 `ModelChip`，`ProviderAddDialog.tsx` 由 `prefixOf(item)` 取得同一前缀；两处都走 `modelLabel`，芯片上只留模型自己的名字（添加弹窗仍拼 ` · 上下文`）。不改 Rust：`displayName` 仍是上游原样的显示名，其他按供应商平铺的列表（Auto-Review、图片生成）继续保留后缀。

验证：`providerModelGroups.test.ts` 新增「组内芯片去掉组标题已写过的供应商」「组标题没写到的后缀保留」；`App.test.tsx` 的 Local Magpie 只读模型用例断言芯片为 `GPT-6 Astra`，不再出现 `GPT-6 Astra · acme-openai`。

## 关键不变量

1. **凭据原子持久化与 `0o600` 权限**：自定义供应商配置落盘到 `~/.cursor-byok-next/providers.json`，经 `storage::write_with_mode(..., 0o600)` 临时文件写入后原子替换；文件大小上限 16 MiB。
2. **明文密钥不跨边界**：
   - `ProviderKeyRecord` 手写脱敏 `Debug`（不打印 `secret` 明文）。
   - `#[class] Providers` 返回的 `ProviderKeyView` 仅含 `maskedSecret`（不超过 8 个字符返回 `••••`，否则为前 4 + `…` + 后 4 个字符）；TSX 列表开启「账号打码」时进一步统一显示 `••••••`。
   - `stream_model` 通过 `CallRecorder` 与 `is_sensitive_header` 过滤 `authorization` / `x-api-key` / `x-goog-api-key` 等敏感请求头。
3. **仅「三者同时启用」才暴露给 Cursor**：只有当供应商本身 `enabled`、至少存在一个 `enabled` 密钥且模型本身 `enabled` 时，模型才进入 `CatalogModel` 目录与 Cursor 模型选择器，模型 ID 规范为 `custom:<provider_id>/<upstream_model_id>`。
4. **多密钥轮询**：每个供应商维护独立的原子/锁内轮询游标，在当前所有 `enabled` 的密钥之间循环选取；没有可用密钥时拒绝进入选择器并在推理前显式报错。
5. **URL 与 `/models` 推导规则**：
   - 推理端点（`resolve_endpoint`）：若 `base_url` 已以协议后缀（`/chat/completions`、`/responses`、`/messages`）结尾则直接使用；若路径为空则自动补 `/v1<suffix>`，否则拼接 `<suffix>`。
   - 模型目录（`resolve_models_url`）：若已以 `/models` 结尾则直接使用；若以已知协议后缀结尾则替换为 `/models`；若路径为空则补 `/v1/models`，否则拼接 `/models`。
   - Gemini 使用 `POST <base>/v1beta/models/<model>:streamGenerateContent?alt=sse` 与 `GET <base>/v1beta/models`；也接受显式 `/v1`、`/v1alpha`、`/models` 或完整 GenerateContent 端点，模型 ID 的 `models/` 前缀不会重复。
   - 对环回地址（`localhost` / loopback IP）禁用环境代理（`no_proxy`），并统一禁止自动 HTTP 重定向以免泄露认证头；拉取 `/models` 限制 30 秒超时与 4 MiB 响应体积上限，协议探测自己那份列表上限 8 秒（不让列表挡住探测）。

## 验证命令

```sh
cargo fmt --all
cargo clippy --workspace --all-targets --all-features -- -D warnings
deslop-please --all-features
cargo test --workspace

cd apps/desktop
nsh check
nsh test
```

## 移除插件平台与 Magpie `/models` 兼容（2026-12-05）

应用精简了定位，移除独立 QuickJS 插件平台（`src/plugins/`、`packages/plugin-ui/`、`crates/builtin-magpie/`、`PluginView`、`PLUGIN_*` 文档）及 `CatalogMode::Live` 内存缓存：所有模型供应商（包括 Magpie 等多模型聚合网关）统一走自定义供应商配置，通过 `GET /models` 拉取目录、按需勾选并持久化。

为此 `providers/fetch.rs` 补充了以下兼容字段：

| 字段 / 规则 | 处理方式 |
|---|---|
| 信封键名 | 同时接受 `data` 与 Magpie 的 `models` 数组 |
| `kind` | 值为 `"image"` 或 `"video"`（大小写不敏感）时跳过，仅保留对话/推理模型 |
| 显示名优先级 | `magpie_label` → `display_name` / `displayName` → `name` → `id` |
| camelCase 别名 | 补充 `displayName`、`maxOutputTokens`、`nativeEndpoints` 别名，兼容不同网关 JSON 风格 |

同时移除了旧 `plugin:<plugin_id>/...` 模型 ID 前缀解析与回退逻辑，目录与调用记录只保留 `custom:<provider_id>/<upstream_model_id>` 与 `provider_request_url`（`custom://...`）。

## 模型窗口不是预设档位时的自定义档（2026-12-05）

问题：`/models` 回报 GPT-6.2 Astra 的 `context_window` 是 922000（`providers/local_magpie.rs` 的解析测试以此为样例），而 picker 的 Context 菜单只来自固定的 200k / 356k / 500k / 800k / 1m 五个档位。922K 的模型只能选到 800K，选不到它实际能吃的 922K。

上游 `server/src/cursor/services/model_catalog.rs` 的 `context_options` 已给出做法：若模型的窗口不等于任何固定档位，就在预设之后追加一行 `<格式化大小> (Custom)`，值是该窗口的 token 数。本次把这一行补进 nsh 的 `backend/catalog.rs`：

| 层 | 改动 |
|---|---|
| `backend/context.rs` | 新增 `ContextChoice`：一行 Context 菜单，要么是 `ContextPreset`，要么是模型窗口（`ContextChoice::window(922_000)` → 值 `"922000"`、标签 `"922K (Custom)"`）；`format_tokens` 按 `922K` / `2M` / 原始数的顺序命名 |
| `backend/catalog.rs` | `allowed_contexts` 返回 `Vec<ContextChoice>`：先放 `preset.tokens() <= context_window` 的预设，窗口不等于任何预设时再追加窗口本身；`parameter_definitions` 的 `context` 枚举与所有变体都读这一份列表 |
| `backend/catalog.rs` 变体命名 | 默认档的判断改成比较 token 数：自定义档永远不等于全局默认档，因此变体名会带 `922K (Custom)` 后缀，和 `800K` / `1M` 的处理一致 |

与上游的差异及原因：

| 上游 | nsh | 原因 |
|---|---|---|
| 固定五档全部发出，再按需追加自定义档 | 只发 `<= context_window` 的预设，再追加自定义档 | Cursor 的变体网格会把这些档位当作可选窗口；发出模型吃不下的大档位等于让用户选一个必然溢出的值。窗口小于 200K 时只剩自定义档（如 `100K (Custom)`），不会退回五档全给 |
| 插件模型走 `context_options(None)`，没有自定义档 | 自定义供应商模型带 `context_window`，因此有自定义档 | nsh 没有独立插件层，自定义供应商的模型就是 picker 里的全部插件模型；`/models` 已经给出窗口，丢掉它才会让 922K 无法选择 |

选中的值由 Cursor 原样作为 `context` 参数回传，本地 loop 侧 `loop_service/project.rs` 的 `parse_token_count` 已接受 `"922000"` 与 `"922k"` 两种写法，无需改动。

验证：`backend/context.rs` 覆盖自定义档的值 / 标签与 `format_tokens`；`backend/catalog.rs` 覆盖 922000 窗口得到 `["200k","356k","500k","800k","922000"]` 与 `922K (Custom)` 标签、100000 窗口只剩 `100K (Custom)`、窗口恰好等于预设时（800000）不重复追加。

## System One / Decisions 协议（2026-12-06）

为支持 `perplexity/pplx-decider-flash-v1.3:free`、`perplexity/pplx-decider-v1.3`、`typesafe/jev-1.14` 等非生成式分类决策模型作为 Auto-Review 分类器，新增 `ProtocolKind::SystemOne`（`"system-one"`）：

| 层面 | 改动与不变量 |
|---|---|
| `providers/adapters/system_one.rs` | 序列化 `{ model, state, questions }`（支持 `noul` 与 `choice`）；兼容解析 OpenRouter `/api/alpha/decisions`、TypeSafe `/api/v1/systemone`（对象或数组形式 `probabilities`）及 Perplexity 直连 `results` 响应与 `usage` |
| `providers/client.rs` | `resolve_endpoint` 对 `SystemOne` 支持显式 `/systemone` 或 `/decisions` 后缀，其余按 `/v1/systemone`（或 `<path>/systemone`）拼接；`decide_target` 走非流式 JSON POST 并写入 `CallRecorder`；`stream_model` 拒绝 `SystemOne` |
| `providers/fetch.rs` | 自定义与 Local Magpie 拉取 `/models` 时均保留 `kind == "decision"` 或 `output_modalities` 含 `decision(s)` 的模型并自动标记 `protocol = Some(ProtocolKind::SystemOne)`；OpenRouter `SystemOne` 供应商拉取时自动附加 `?output_modalities=decisions`；允许仅含 `prompt` 单价的模型；依靠 `providers/mod.rs` 隔离不变量避免进入聊天选择器 |
| `providers/detect.rs` | 通用 `detect_protocols` / `detect_models` 只测四种聊天协议；对显式 `SystemOne` 的 `test_model` 发送 1 题 `noul` 探针校验 `answers`/`results` |
| `providers/store.rs` & `mod.rs` | **隔离不变量**：有效协议为 `SystemOne` 的模型绝不进入 `configured_models()`、`model()` 或 Cursor `AvailableModels` / `GetUsableModels`；仅通过 `auto_review_model()` 暴露给 Auto-Review 与 `RunReady` 门控 |

## 按模型配置 `call_id` 截断（2026-12-08）

上游 `server/src/model/inference.rs`（`normalize_provider_tool_call_ids`）与此前 `nsh` 适配器无条件将工具调用 `call_id` 截断到前 64 个字符；当网关把 Gemini 的 `thought_signature` 编码在 `call_id` 中时，截断会破坏签名并触发 `Invalid thought signature`。现改为按模型显式配置 `CallIdPolicy`（`Preserve` / `Truncate64`，JSON/TS 侧为 `"preserve"` / `"truncate-64"`）：

| 层 | 改动 |
|---|---|
| `providers/store/mod.rs`、`bridge.rs`、`local_magpie/mod.rs` | 为 `CustomModelRecord`、`AddModelInput`、`ModelUpdate`、`ProviderModelSnapshot`、`ProviderModelView` 增加 `call_id_policy: CallIdPolicy`（JSON `callIdPolicy`，默认 `"preserve"`），并透传到 `ResolvedCallTarget` |
| `providers/adapters/{mod,tools,chat,responses,anthropic}.rs` & `client.rs` | 流式响应解析（`execute_stream`）始终保留完整 `call_id` 写入会话历史；`prepare_stream_request` 将 `CallIdPolicy` 传入各协议 `build_body`，`Preserve` 原样发送、`Truncate64` 仅在出站请求体中截取前 64 个字符 |
| `ModelSettingsDialog.tsx`、`locales/{zh-CN,en-US}.yml` | 在「模型设置 → 能力」下增加「截断工具调用 ID」开关（默认关闭，对应 `"preserve"`），保存到模型草稿并随供应商设置原子写盘 |

与此前行为的差异及原因：默认值由「一律截断」改为「默认保留（`CallIdPolicy::Preserve`）」。OpenAI / Anthropic 原生短 ID 本身小于 64 字符不受影响，而将签名编码进长 `call_id` 的网关（包括只读的 `LocalMagpie` 模型）无需逐一关闭即可工作；仅当上游严格限制 `call_id <= 64`（例如跨模型切换回放历史长 ID 到 OpenAI 接口）时，按模型开启此开关即可。

## Gemini 原生 GenerateContent 协议（2026-12-08）

新增 `ProtocolKind::Gemini`（持久化与 TS 值均为 `"gemini"`），走 Gemini 原生 GenerateContent，而不是把 Gemini 模型继续交给 OpenAI 兼容适配器。目录与职责：

```text
providers/
├── adapters/gemini.rs   # contents / systemInstruction / generationConfig / 原生工具与 SSE
├── client.rs            # 模型写入 URL、SSE alt=sse、官方与第三方认证差异
├── fetch.rs             # {models:[{name,displayName,...}]} 原生模型目录
├── detect.rs            # GenerateContent 最小探针与 candidates.parts 首字识别
└── local_magpie/mod.rs  # Magpie 的 gemini 声明与 Gemini / Gemma 模型名映射
screens/                 # 添加供应商、详情和模型设置共用同一个 Gemini 选项
backend/auto_review/     # Gemini 按普通流式聊天模型纳入 Auto-Review
```

请求与流式响应的不变量：

- 请求体只含原生 `contents`、`systemInstruction`、`generationConfig`、`tools` / `toolConfig`，不含顶层 `model` 或 `stream`。文本、图片和任意 MIME 文件使用 `inlineData`；函数声明递归转换 schema 的 `type` 为大写，原生搜索使用 `googleSearch: {}`。
- `maxOutputTokens`、`stopSequences`、`topP` / `topK` 与 `thinkingConfig` 对齐 GenerateContent；自适应思考为 `thinkingBudget: -1`，`low` / `medium` / `high` 映射为对应 `thinkingLevel`，`xhigh` / `max` 饱和到 `HIGH`。
- SSE 解析 `thought`、`thoughtSignature`、文本、`functionCall` / `willContinue`、grounding 引用和 `usageMetadata`（含缓存与 thoughts token）；`MAX_TOKENS` 映射为 `Length`，观察过函数调用的结束映射为 `ToolUse`。流内错误、prompt block 与缺失 `finishReason` 均显式失败。
- 原生 assistant parts 原样写入现有 `ProviderReplayState { provider_kind: "gemini", value: { parts: [...] } }`。下一轮优先回放这些 parts，保留函数调用顺序与 `thoughtSignature`，并剔除仅用于响应的函数 `id` / `willContinue`，不把其他协议的 ID 或思考格式混进 Gemini 历史。工具结果用 `functionResponse`；连续结果合并到同一个 user turn。
- 官方 `generativelanguage.googleapis.com` 仅发送 `x-goog-api-key`；第三方 Gemini 代理同时发送 `x-goog-api-key` 与 `Authorization: Bearer`，以兼容常见网关。两者都进入既有敏感头脱敏链路。

与参考实现的差异：CCursor 的 `handlers/llm/gemini.ts` 使用 `@google/genai` SDK，本实现沿用仓库已有 `reqwest` + 有界 SSE 读取器，不引入第二套 HTTP / 重试生命周期；请求字段、思考档位与 `willContinue` 语义保持一致。参考实现按进程计数器合成缺失的工具 ID，本实现按流内工具下标生成确定 ID，便于重放与测试。模型目录额外读取 `inputTokenLimit` / `outputTokenLimit`，并在上游给出 `supportedGenerationMethods` 时仅保留支持 `generateContent` 的条目。

数据库、Cursor 消息结构与 `providers.json` 形状均不变；新增枚举值由现有 serde / 原子写路径直接持久化。验证覆盖原生请求体、附件与工具 schema、签名跨轮回放、连续工具结果、流式文本 / 思考 / 工具 / 引用 / usage、截断与错误流、真实 mock HTTP 路径与认证头、模型目录及 UI 选择保存。
