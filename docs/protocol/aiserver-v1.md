# aiserver.v1 字段分析

源文件：`protocols/cursor/aiserver_v1.proto`（约 190 万字符，40 个服务）。
本包绝大多数方法属于 Cursor 云端产品功能，local loop 只需要 `BidiService`、`InferenceService` 两组，外加 `AiService` 里少量模型能力方法；其余按服务登记，需要时再单独开节。

## 服务索引

`local loop` 列标 ✓ 的是本仓库要接管的服务。

| 服务 | proto 行 | local loop | 用途 |
|---|---|---|---|
| `AiService` | 56606 | 部分 | 老一代 chat / edit / 模型能力接口；`AvailableModels` 的模型列表 shape 与 `agent.v1.AgentService/GetUsableModels` 的关系待确认，`model_picker_badges` 见文末 |
| `BidiService` | 57255 | ✓ | `BidiAppend`：local loop 的写方向（读方向是 `InferenceService/RunInference*`） |
| `InferenceService` | 58435 | ✓ | `RunInference` / `RunInferenceSSE` / `RunInferencePoll`：模型推理主链路 |
| `PrivateInferenceService` | 58482 | 不接管 | 私有部署配额：`AdmitRun` + `ReportUsage`，不是推理帧 |
| `ServerConfigService` | 58542 | 待定 | `GetServerConfig`：服务端功能开关，local loop 可能也要返回一份 |
| `AuthService` | 56877 | 不接管 | 登录、邮箱、隐私模式、订阅身份（任意改写会打断真实登录） |
| `ConversationsService` | 57324 | 不接管 | commit metrics 查询，与会话 checkpoint 无关 |
| `DashboardService` | 57350 | 不接管 | 用量 / 订阅面板 |
| `McpToolService` / `MCPRegistryService` | 58451 / 58446 | 不接管 | MCP 工具注册与执行 |
| 其余 30 个服务 | — | 不接管 | 产品功能（automations、bugbot、metrics、upload 等） |

跳过的服务不写字段分析；它们的消息仍会出现在 `RunInference` 的字段里时，在那个字段下就地解释。

## local loop 两组接口（推理链）

术语见 [`README.md`](README.md#传输形态)。`RunInference` / `RunInferenceSSE` / `RunInferencePoll` 是同一个逻辑流在 http2 / http1+SSE / http1+poll 下的三条落地路径，选择规则见 `cursor-inference-service.md` §2。

这四条加 `Stream` 全部属于 local loop；`AgentService/Run*` 属于 backend loop，不在本表（见 `cursor-agent-loop-routing.md`）。

| rpc | proto 行 | 请求 | 响应 | 传输形态 | 分析状态 |
|---|---|---|---|---|---|
| `BidiService/BidiAppend` | 57256 | `BidiAppendRequest` | `BidiAppendResponse` | unary | 已确认（见下，链路见 `cursor-inference-service.md` §2.1） |
| `InferenceService/RunInference` | 58439 | `stream RunInferenceClientMessage` | `stream RunInferenceServerMessage` | bidi | 已确认（`cursor-inference-service.md` §1-§2） |
| `InferenceService/RunInferenceSSE` | 58440 | `BidiRequestId` | `stream RunInferenceServerMessage` | server-stream，关联 `RunInference` 的写流 | 已确认（同上 §2.2） |
| `InferenceService/RunInferencePoll` | 58441 | `BidiPollRequest` | `stream BidiPollResponse` | poll | 已确认（同上 §2.3） |
| `InferenceService/Stream` | 58436 | `InferenceStreamRequest` | `stream InferenceStreamResponse` | server-stream | 已确认：直接推理 RPC；local loop 将其适配成 `RunInference.invoke_model`，见下节 |

`BidiAppend` 与读流是**并发**的两条 HTTP 请求，共用同一个 `x-request-id`：`BidiBaseTransport.stream()` 先起读流，同时在后台把客户端帧逐条 `BidiAppend`（`daemon.cjs:9234-9235`）。因此不能假设「先 append 再拉读流」。`BidiRequestId` 的生成与生命周期见 `cursor-inference-service.md` §2.1。

## 节内格式

按 `README.md` 的字段表展开。`RunInferenceServerMessage` 是 oneof，每个分支单独一节，并额外标注它在客户端侧触发的 UI 行为（流式文本、工具调用、thinking 等）。

以下两节列已确认帧结构。

### `BidiService/BidiAppend`

| # | 类型 | 含义 | 方向 | 取值 | 证据 |
|---|---|---|---|---|---|
| 1 | `string data` | 客户端帧的 hex 文本；与 `data_binary` 二选一 | 客户端→服务端 | 空串表示改用 `data_binary` | proto 4269；`daemon.cjs:9238` |
| 2 | `BidiRequestId request_id` | 逻辑流 id，等于读流请求头里的 `x-request-id` | 客户端→服务端 | UUID 字符串 | proto 4270；`daemon.cjs:9230 / 9238` |
| 3 | `int64 append_seqno` | 追加序号，从 0 起逐帧 +1，服务端需按序拼接 | 客户端→服务端 | 0,1,2,… | proto 4271；`daemon.cjs:9236 / 9238` |
| 4 | `bytes data_binary` | 客户端帧的二进制编码；kill switch `bidi_append_binary_encoding_disabled` 打开时改用 field 1 | 客户端→服务端 | 未压缩 protobuf 字节 | proto 4272；`daemon.cjs:9232 / 9392` |

`data` / `data_binary` 的内层载荷是 **`aiserver.v1.RunInferenceClientMessage`**（proto 41145），与 `InferenceService/RunInference` 的客户端帧是同一套 oneof。它是 pump 对 `input.toBinary()` 的原样转储（`daemon.cjs:12353`：`payloadBytes=result.value.toBinary()`），因此 `run_request` / `invoke_model` / `finish_run` / `client_heartbeat` 等都会出现；例如一帧 `data_binary = 22 02 10 01` 即 `finish_run { turn_completed: true }`。注意**不要**解成 `agent.v1.AgentClientMessage`：那个类型只走 backend loop 的 `AgentService/RunSSE`，对本地 append 帧（`BidiService/BidiAppend`）套用会因字段 4 的 wire type 不符而报 `invalid wire type: Varint`。

`BidiAppendResponse` 当前为空消息（proto 4276），因此 ack 语义只能体现在 HTTP 状态码上。

### `InferenceService/Stream`

**本机证据版本**：Cursor `3.30.14`，commit `5f54c8173e5552412beb40702adac16275677fa0`。下文 `daemon.cjs` 均指本机 `extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs`。

**结论：`Stream` 与 `RunInference` 共用一次模型调用的内层载荷，但 local loop 的普通模型调用并不直接发 `/Stream`。** agent-host 业务层只持有带 `.stream()` 方法的推理 client；`createInvocationClient` 把该方法适配成外层 `RunInferenceClientMessage.invoke_model`，响应则从 `invocation_response.response` 拆回来（`daemon.cjs:25620-25623 / 25627`）。因此 `InferenceStreamRequest` 和 `InferenceStreamResponse` 是两条链路共用的模型协议，不等于两条 RPC 都要接管。

```text
ProtoPromptExecutor.stream                         daemon.cjs:25534-25535
└── client.stream(InferenceStreamRequest)
    ├── local loop 普通/总结/thinking-note/cache-refill 调用
    │   └── createInvocationClient                 daemon.cjs:25620-25623
    │       ├── C→S  RunInference.invoke_model
    │       │        ├── invocation_id = 1        ← 外层生成/保留
    │       │        └── request = 2              ← InferenceStreamRequest
    │       └── S→C  invocation_response.response ← InferenceStreamResponse
    └── 直接 RPC 形态（供同一 client 使用）
        └── InferenceService/Stream
            ├── C→S  InferenceStreamRequest
            └── S→C  stream InferenceStreamResponse
```

本机普通调用与后台 cache refill 都是通过这套适配器进入 `RunInference`，不能仅凭 `.stream()` 调用点断定网络上出现 `/Stream`。官方后端内部的实际 `/Stream` 流量仍未抓包确认；BYOK 最小接管集合仍是 `RunInferenceSSE + BidiAppend`，不需要另加 `/Stream` handler。

#### `InferenceStreamRequest`：模型调用载荷

`proto:26314-26345`，30 个字段。除特别说明外均由本机 `buildStreamRequest` 写入（`daemon.cjs:25524-25527`），方向为客户端→服务端。下面「保留」指 `sanitizeInvokeRequest` 是否把它留在 `invoke_model.request` 内（`daemon.cjs:25594`）。

| # | 类型 | 含义 | 取值 / `invoke_model` 中的处理 | 证据 |
|---|---|---|---|---|
| 1 | `repeated InferenceCoreMessage messages` | 完整对话上下文，不是仅增量消息 | system/user/assistant/tool 为 4/1/2/3；assistant 的 text、reasoning、tool_calls 分开保存；**保留** | `daemon.cjs:25508-25518 / 25524` |
| 2 | `repeated InferenceAgentTool tools` | 客户端工具目录 | name/description/parameters/custom_tool_format；parameters 是完整 JSON Schema Struct，不需要外包 `jsonSchema`；**保留** | `daemon.cjs:25521-25524` |
| 3 | `repeated InferenceNamedProviderDefinedTool provider_defined_tools` | 不属于普通函数工具的 provider 原生工具 | name/id/type/options；与 field 2 分组发送；**保留** | `daemon.cjs:25522-25524 / 25533` |
| 4 | `optional InferenceModelConfig model_config` | 本次生成参数 | max_tokens/temperature/top_p/stop_sequences/top_k/chat_template_kwargs/continue_final_message；**保留** | `daemon.cjs:25527`；proto 26180-26188 |
| 5 | `optional string model_id` | 旧/直接 RPC 的模型 id | 本机 local-loop 构造器不写；**清除**，以 run 的 `requested_model` 和 `run_ready.resolved_model` 为准 | `daemon.cjs:25524-25527 / 25594` |
| 6 | `optional string invocation_id` | 一次模型调用的关联 id | 构造时可能写入；适配器取用或生成 UUID，放到外层 field 1，**内层清除** | `daemon.cjs:25525 / 25620` |
| 7 | `optional InferenceRequestedModel requested_model` | 调用侧选择的模型与 reasoning/context 参数 | model_id/max_mode/parameters/built_in_model；**清除**，以 run 握手为准 | `daemon.cjs:25525 / 25594` |
| 8 | `optional string conversation_id` | 会话 id | **清除**，以 `RunInferenceRunRequest.conversation_id` 为准 | `daemon.cjs:25525 / 25594` |
| 9 | `repeated string accepted_unadvertised_tool_names` | 允许模型使用、但本轮未在工具目录广告的名字 | 原样字符串集合；**保留** | `daemon.cjs:25525 / 25533` |
| 10 | `optional string automation_id` | 自动化任务 id | **清除**；local-loop run 级关联，不在 invocation 内重复发送 | `daemon.cjs:25525 / 25594` |
| 11 | `optional InferenceReason inference_reason` | 特殊推理用途 | 0 未指定；1 Gemini video 子代理；2 Grok bot proactive 子代理；3 prompt cache keepalive；**清除**，改由外层 `purpose` 表达特殊调用 | `daemon.cjs:25526 / 25594`；proto 26231-26236 |
| 12 | `optional string conversation_group_id` | 会话分组 id | **清除**，以 run 级字段为准 | `daemon.cjs:25525 / 25594` |
| 13 | `optional string parent_request_id` | 父请求追踪 id | 原样；**保留** | `daemon.cjs:25526` |
| 14 | `optional string root_parent_request_id` | 调用树根部追踪 id | 原样；**保留** | `daemon.cjs:25526` |
| 15 | `optional string parent_agent_tool_call_id` | 触发子代理的父工具调用 id | 原样；**保留** | `daemon.cjs:25526` |
| 16 | `optional string subagent_type` | 子代理类型 | 原样；**保留** | `daemon.cjs:25526` |
| 17 | `optional int32 compaction_epoch` | 上下文压缩代次 | 客户端上下文回调提供的整数；**保留** | `daemon.cjs:25526 / 25535` |
| 18 | `optional string turn_unit_id` | 本地 agent loop 的 turn 单元 id | 原样；**保留** | `daemon.cjs:25526` |
| 19 | `optional string turn_unit_type` | turn 单元类别 | 原样字符串；**保留** | `daemon.cjs:25526` |
| 20 | `optional string originating_flow` | 调用来源流程标记 | 原样字符串；**保留** | `daemon.cjs:25526` |
| 21 | `optional string routing_reason` | 调用方给出的路由原因 | 原样字符串；**保留** | `daemon.cjs:25526` |
| 22 | `optional int32 summarized_message_count` | 已被摘要覆盖的消息数 | 客户端上下文回调提供的整数；**保留** | `daemon.cjs:25526 / 25535` |
| 23 | `optional bool is_simulated_msg` | 当前用户消息是否由程序模拟 | 仅明确取得布尔值时写入；**保留** | `daemon.cjs:25526 / 25533-25535` |
| 24 | `optional int32 simulated_msg_reason` | 模拟消息的原因码 | 原样整数；枚举语义未在本机 schema 中展开；**保留** | `daemon.cjs:25526 / 25535` |
| 25 | `optional bool parent_conversation_call` | 是否父会话发起的调用 | 仅 true 时写入；**保留** | `daemon.cjs:25526` |
| 26 | `optional int32 system_static_prefix_length` | 首条 system 消息中稳定前缀的长度 | 客户端按 system 内容计算；**保留**；字符数还是 token 数需抓包确认 | `daemon.cjs:25526 / 25533-25535` |
| 27 | `optional InferenceCompactionTrigger compaction_trigger` | 触发压缩时的上下文用量 | used_tokens/reserved_tokens/window_fraction；**保留** | `daemon.cjs:25523 / 25526` |
| 28 | `optional bool automation_next_run_within_hour` | 自动化下一次运行是否在一小时内 | 仅 true 时写入；**保留** | `daemon.cjs:25525` |
| 29 | `optional bool automation_previous_run_within_hour` | 自动化上一次运行是否在一小时内 | 仅 true 时写入；**保留** | `daemon.cjs:25525` |
| 30 | `optional bool automation_conversation_call` | 是否自动化会话调用 | 仅 true 时写入；**保留** | `daemon.cjs:25525` |

#### `InferenceStreamResponse`：两条链路共用的输出帧

`proto:26348-26363`；方向均为服务端→客户端。local-loop 客户端按 `invocation_id` 将 `response` 投递给对应 `.stream()` 调用方（`daemon.cjs:25610`），`invocation_end` 才是这次调用的终止帧，不能拿 `is_final` 当成整个 invocation 结束。

| # | 类型 / oneof 分支 | 含义 | 取值 / 客户端行为 | 证据 |
|---|---|---|---|---|
| 12 | `InferenceFirstOutputTiming first_output_timing` | 首次输出计时，独立于 response oneof | provider_ttft_ms/server_first_output_ms/server_dispatch_ms；可与其他分支同帧 | `daemon.cjs:25636`；proto 25983-25988 |
| 1 | `InferenceTextStreamPart text_part` | 正文增量 | text 为增量；is_final=true 表示正文段结束 | proto 26371-26375；上游 `inference/service.rs:698-705` |
| 2 | `InferenceToolCallStreamPart tool_call_part` | 工具调用及参数增量 | tool_call_id/tool_name/args/is_complete/tool_index/call_signature；完成且带签名时通知客户端保存签名 | `daemon.cjs:25610`；proto 26405-26413 |
| 3 | `InferenceUsageInfo usage` | 基础 token 用量 | prompt_tokens/completion_tokens/total_tokens | proto 26431-26436；上游 `inference/service.rs:792-812` |
| 4 | `InferenceResponseInfo response_info` | 响应 id、实际模型及规范化输出消息 | id/model/created_at/messages/error_message 等；客户端转换为最终 response；created_at 按毫秒构造 `Date`；**优先于流缓冲**，是 reasoning 签名与消息 id 的唯一可靠来源 | `daemon.cjs:25523`；proto 26256-26267 |
| 5 | `InferenceExtendedUsageInfo extended_usage` | 缓存、reasoning、上下文窗口等扩展用量 | input/output/cache_read/cache_write/max_tokens/reasoning_tokens/context_input_tokens | proto 25954-25963；上游 `inference/service.rs:813-820` |
| 6 | `InferenceProviderMetadataInfo provider_metadata` | provider 私有元数据 | Struct，按 provider 名分组；本机转成 JS metadata | `daemon.cjs:25529-25530` |
| 7 | `InferenceInvocationIdInfo invocation_id` | provider 侧模型调用 id | 与外层路由 invocation_id 是不同层级，不能用来路由 RunInference 帧 | proto 26357；上游 `inference/service.rs:776-779` |
| 8 | `InferenceStreamError error` | 模型输出流内错误 | message/code/token-limit 标志/error_type；输入与输出 token limit 会映射为客户端专用错误 | `daemon.cjs:25523`；proto 26291-26310 |
| 9 | `InferenceThinkingStreamPart thinking_part` | reasoning 增量与签名 | text/signature/is_final/is_already_summarized/model_name/redacted_data；本地在 delta / end / signature 三帧上带块级 `is_already_summarized`（Anthropic `display:"summarized"` / Responses `reasoning_summary_text` 为 true，Chat / `reasoning_text` 为 false），`start` 不发帧 | proto 26377-26384；上游 `inference/service.rs:706-733`；本地 `loop_service/response_info.rs` (`ResponseEncoder::push()`) |
| 10 | `InferenceImageDescriptionsInfo image_descriptions` | 输入图片的描述，回写到后续请求的图片 part | message_index/part_index/exp_content_index/description；不是生成图片的输出 | `daemon.cjs:25528-25529 / 25532` |
| 11 | `InferenceLineageTagsInfo lineage_tags` | 服务端为已有请求消息及 reasoning 分配的 lineage 标记 | 客户端按 message_index 写回消息，供后续请求保留；delta 模式下还更新缓存副本 | `daemon.cjs:25592-25593 / 25610` |

#### `thinking_part.is_already_summarized` 与 `response_info` 的配合

两位描述同一段 reasoning 的两个视图，客户端按后者回放：

```text
服务端流
├── thinking_part{text, is_already_summarized, signature, model_name}
│   └── 121.js protoResponseToStreamParts → {type:"reasoning"|"redacted-reasoning",
│                                             providerOptions.cursor.isAlreadySummarizedThinking}
├── text_part / tool_call_part
└── response_info{messages[assistant{content, tool_calls,
                                    reasoning_parts[{signature, model_name, redacted_data}]}]}
```

| 客户端行为 | 证据 |
|---|---|
| 流内 reasoning 段累积时，只要同一块带过 `isAlreadySummarizedThinking`，整块的 `providerOptions.cursor` 都保留该位 | `7764.js`（`"reasoning"===n.type` 分支） |
| 回放前 `A$`（同 `sanitizeContentBufferForReplay`）：`isAlreadySummarizedThinking` 为真且 `signature` 非空 ⇒ 换成 `{type:"redacted-reasoning", data:signature}`；`modelName` 缺失 ⇒ **整段删除**；`signature` 缺失 ⇒ 也整段删除。只有非摘要段才原样保留文本 | `7764.js` `function A$(e)`；`C$(e)` / `E$(e)` 的「有内容」判定 |
| `response_info` 到达即 `resolveResponse(...)`；客户端**优先**采用它给出的 `messages`，只在拿不到或漏掉流内工具调用时退回自己的缓冲 | `121.js` `protoMessagesToResponseMessages` 与 `7764.js` 的 `b.messages.some(...) && !responseOmitsStreamedToolCall(...)` |
| 没有 `response_info` 时落 `resolveResponse({id:"",modelId:"",timestamp:new Date,messages:[]})`，历史缺签名与消息 id | `121.js` 的 `l||(s?...:t.resolveResponse({id:"",...}))` |

因此「已摘要」只能来自 provider 的摘要形态，且必须与 `response_info` 的 `reasoning_parts` 一起使用：

| 场景 | 正确取值 | 理由 |
|---|---|---|
| Anthropic（本仓库固定请求 `display:"summarized"`） | true | 返回的 thinking 文本就是摘要，签名可回放 |
| Responses `reasoning_summary_text.*` | true | 明确是摘要 |
| Responses `reasoning_text.*` | false | 原始推理，客户端应保留原文 |
| Chat `reasoning_content` / `reasoning` | false | 原始思维链 |
| 插件 SDK `thinking-start.summarized` | 插件自报，缺省 false | 宿主无法判断，缺省按原文 |

写 true 但不发 `response_info`，或发 `response_info` 但把原始思维链标 true，都会让客户端在回放时用签名替换（或在缺 `modelName` 时丢弃）本应保留的文本。另一个形状约束：空的 thinking 帧不能凭空造。`121.js` 的 `protoResponseToStreamParts` 对 `text` 为空且带 `signature` 的帧只出 `reasoning-signature`，但对**没有 signature 的空帧**会补一条 `{type:"reasoning", textDelta:""}`，在流缓冲里多出一段空 reasoning。上游从未发这种帧，所以 `ThinkingStart` 只当边界标记处理。

#### `RunInferenceInvokeModel` 相对 `Stream` 的外层增量

`proto:41274-41283`。这些是 `RunInference` 的外层 envelope 字段，**不是** `InferenceStreamRequest` 的额外版本。

| # | 类型 | 含义 | 取值 / 与 `Stream` 的差异 | 证据 |
|---|---|---|---|---|
| 1 | `string invocation_id` | 同 run 内模型调用的路由 id | 从内层 field 6 取得或生成 UUID；所有 response/end/cancel 都用它配对 | `daemon.cjs:25620-25623` |
| 2 | `InferenceStreamRequest request` | 完整模型调用载荷 | 与 `/Stream` 请求同型；上表 7 个字段已清除 | `daemon.cjs:25594 / 25622` |
| 3 | `RunInferenceInvocationPurpose purpose` | 特殊 invocation 用途 | 0 普通；1 上下文总结；2 thinking note；3 prompt cache refill；各使用独立的 `.stream()` 适配器 | `daemon.cjs:25626-25627`；proto 41253-41259 |
| 4 | `repeated RunInferenceToolCallBatch tool_call_batches` | 与调用一起上报的工具执行批次 | 仅 `run_ready.accepts_tool_call_events=true` 时积累并随下一次 invocation 发送；本地 loop 不消费，建议保持 false | `daemon.cjs:26831 / 26836`；见下文「`accepts_tool_call_events`（field 15）」 |
| 5 | `optional RunInferenceDeltaBase delta_base` | 相对哪次 invocation 做增量请求 | 只有握手同时接受 delta 才启用；最小实现不广告即可始终全量 | `daemon.cjs:25606 / 25610` |
| 6 | `optional bytes config_fingerprint` | speculative 预写的配置指纹 | 只有客户端手上有上一轮 `run_ready` 的 `config_fingerprint` 时才附带；普通路径为空。语义与整条 speculative 链见下文「`config_fingerprint`（field 17）」 | `daemon.cjs:25621-25622 / 26819` |
| 7 | `RunInferenceCompressedRequest compressed_request` | 压缩后的 `InferenceStreamRequest` | 与 field 2 二选一；只有服务端通过 `request_compression` 广告且抽到 treatment 才使用 | `daemon.cjs:25612-25614 / 25622` |
| 8 | `RunInferenceRequestEncodingArm request_encoding_arm` | 请求压缩实验臂 | 0 未指定、1 control、2 treatment；control 不发送压缩体 | `daemon.cjs:25612 / 25622` |

#### 对 local loop 实现的约束

1. **模型以 `RunInferenceRunRequest.requested_model` / `run_ready.resolved_model` 为准，会话以 `RunInferenceRunRequest.conversation_id` 为准**，不要依赖已被清空的 `invoke_model.request.requested_model`。
2. **复用一套 `InferenceStreamRequest → provider` 投影与 `provider event → InferenceStreamResponse` 编码器**；`RunInference` 只额外负责 run、invocation id、cancel/end 与能力协商。
3. `tools.parameters` 直接就是 JSON Schema；上游 `cursor-byok` 当前 `project.rs` 对外包 `jsonSchema` 的兼容输入仍可取内层，但不应把它误当本机唯一合法形状。
4. 不广告 `accepts_delta_invocations`、`request_compression`、`prompt_cache_refill` 时，可只处理未压缩全量请求；仍需实现每次 invocation 的 `invocation_end`，包括无错误结束。本地 loop 的写方向是 `BidiAppend` → `127.0.0.1`，这三位优化的都是公网传输，**本仓库定为有意不对齐**（`apps/desktop/docs/RUN_READY_PARITY.md` §C）。
5. `/Stream` 的独立 server-stream handler 当前不是最小接管项；若未来启用，应复用同一编码器，而不是返回 `RunInferenceServerMessage` 或在 `RunInferenceSSE` 上模拟它。

### `InferenceService/RunInference`

客户端 → 服务端 `RunInferenceClientMessage`（proto 41145），字段号有跳号（8 缺失）：

| # | 分支 | 分析状态 |
|---|---|---|
| 1 | `RunInferenceRunRequest` | 建会话；字段见 `cursor-inference-service.md` §1 |
| 2 | `RunInferenceInvokeModel` | 真正发起一次模型调用，载荷是 `InferenceStreamRequest`（`request=2`） |
| 3 | `RunInferenceCancelInvocation` | 仅 `invocation_id` |
| 4 | `RunInferenceFinishRun` | `aborted` / `turn_completed` / `tool_call_batches`（批次受 `accepts_tool_call_events` 控制，见下文该字段一节）；是否带 `aborted` 取决于 `accepts_aborted_finish` |
| 5 | `RunInferenceClientHeartbeat` | 与 `run_ready.accepts_client_heartbeat` 配对，客户端默认 5s 一次 |
| 6 | `RunInferenceAgentEvent` | 埋点事件回传，受 `accepts_agent_events` 控制（见上文该字段一节） |
| 7 | `RunInferenceRunRequestLog` | `agent_run_request` 原样字节，受 `agent_run_request_log_requested` 控制 |
| 9 | `RunInferenceResolveSubagentModels` | 子代理模型解析请求，响应在 server 分支 5 |
| 10 | `RunInferenceClientFirstCallTimings` | 遥测；`http1_sse/poll` 下改用 client heartbeat 携带 |
| 11 | `RunInferenceDeltaBaseSeed` | prompt 前缀复用，受 `accepts_delta_invocations` + `accepts_delta_base_seeds` 双重控制 |

服务端 → 客户端 `RunInferenceServerMessage`（proto 41503）：

| # | 分支 | 分析状态 |
|---|---|---|
| 1 | `RunInferenceHeartbeat` | `accepts_speculative_invocations` 等预写协商，非 speculative 场景可空；`config_fingerprint`（field 17）的整条链路见 `aiserver-v1.md`「`config_fingerprint`（field 17）」 |
| 2 | `RunInferenceRunReady` | 握手；`resolved_model` 必须存在，`accepts_*` 位见 `cursor-inference-service.md` §4、下文 field 8 / 15 两节；`summarization` 与 `thinking_notes` 见下两节 |
| 3 | `RunInferenceInvocationResponse` | `response: InferenceStreamResponse`，真正的 token / 工具调用流 |
| 4 | `RunInferenceInvocationEnd` | `error` / `delta_refused`；`refusal=CONFIG_MISMATCH` 会使客户端整轮失败 |
| 5 | `RunInferenceSubagentModelsResolved` | 与 client 分支 9 的 `resolution_id` 配对 |

`RunInferenceRunReady` 里的 `accepts_*` 布尔位决定客户端后续发哪些帧，逐位含义必须和客户端行为对齐后再动，否则客户端会停发或错发。逐位契约见 `cursor-inference-service.md` §4。
`RunInferenceInvocationResponse.response` 就是 `aiserver.v1.InferenceStreamResponse`，与 `Stream` 方法共用同一形状，因此 local loop 只需要一套 `InferenceStreamResponse` 编码器。

`RunInferenceRunReady.prompt_model_metadata.subagent_model_config`（field 4 → 49）与 client 分支 9 / server 分支 5 的子代理模型协商单独成文：[`cursor-subagent-model-config.md`](cursor-subagent-model-config.md)（`parent_requested_model_name` 的用途、Task 默认模型、resume 校验）。

#### `RunInferenceRunReady.accepts_agent_events`（field 8）

服务端在握手帧里声明「这条 run 的写通道会收下 `RunInferenceClientMessage.agent_event`」。它只改变客户端**上报**什么，不进入模型输入；两端现有的 handler 对收到的 agent_event 都不做业务处理，直接丢弃（上游 `server/src/cursor/inference/service.rs:406-412`、本仓库 `apps/desktop/src/loop_service/inference/mod.rs:620-626`）。

| 谁 | 做什么 | 证据 |
|---|---|---|
| 官方服务端 | 回 `true` | `docs/up_sample.json:792`；proto 41447 |
| 客户端 | 以 `runReady.acceptsAgentEvents` 构造 sink；false 时整轮只记一条 warn `RunInference server does not accept agent events` 并丢掉全部事件 | `daemon.cjs:26833` |
| 客户端（绑定前缓冲） | tracker 在绑定 sink 前最多缓存 256 条，绑定后按序补发 | `daemon.cjs:26546-26549`（`MAX_BUFFERED_EVENTS=256`） |
| 客户端（abort） | 中断 attempt 时最多等 250ms 让在途事件写完再断流 | `daemon.cjs:26810 / 26837`（`AGENT_EVENT_FLUSH_ON_ABORT_MS`） |
| 客户端（间接副作用） | `acceptsAgentEvents=true` ⇒ `agentEventsRecorded=true` ⇒ `ClassifyAgentAutoReviewRequest.caller_records_classifier_call=true`（proto 6218，field 5），即分类器调用由客户端自己上报，服务端不再重复记 | `daemon.cjs:26593 / 26651` |
| 本仓库 | `run_ready_defaults` 不设该位 ⇒ false | `inference/mod.rs:772-787` |

开启后实际写入的 `RunInferenceAgentEvent`（proto 41056）：

| 字段 | 取值 | 证据 |
|---|---|---|
| 1 `method_name` | 22 个可转发方法之一；`trackSummaryLifecycle` / `trackSummarizationPersistedForQualityGrading` 不可转发 | `daemon.cjs:26135-26136` |
| 2 `options_json` | 方法专属 zod schema 序列化后的 JSON；字符串字段按各自上限截断（多数 1024 字符），超过 16 KiB 整条丢弃；`trackSkillApplied.skillPath`、`trackMcpToolCallResult.paramsJson/providerError` 属客户端专用键，序列化前剥掉 | `daemon.cjs:26133-26143` |
| 3 `client_reported_at_ms` | 客户端 `Date.now()` | `daemon.cjs:26546-26547` |

同一轮「hello」实抓 3 条（`~/.cursor-byok-next/cursor-proxy-debugger.db` id 22/34/35；http1 下作为 `BidiAppend` 的 seqno 1/4/5 发出）：

```text
trackPromptTokens      → mcpToolTokens / ruleTokens / skillTokens / conversationHistoryTokens / fileAttachmentTokens / invocationId
trackUnfinishedTodos   → {unfinishedTodoCount: 0}
trackNumberOfToolCalls → {numberOfToolCalls, numberOfFailedToolCalls, numberOfUnexpectedToolCallErrors, success}
```

**用途边界**：纯产品分析埋点，内容是计数与分类标签，不含 prompt 文本，也不是取消/终止信号。与相邻两位的分工：

| 位 | 走哪条帧 | 承载什么 |
|---|---|---|
| 8 `accepts_agent_events` | `agent_event`（独立客户端帧） | 埋点事件 |
| 15 `accepts_tool_call_events` | `invoke_model.tool_call_batches` / `finish_run.tool_call_batches` | 工具执行批次，见下一节 |
| 7 `accepts_client_heartbeat` | `client_heartbeat` | 保活与时序 |

**local loop 取舍**：本仓库已对齐设为 `true`（`run_ready_defaults`），消除客户端每轮的 `RunInference server does not accept agent events` 警告。`BidiAppend` 已在白名单、local loop 已解析并忽略 `AgentEvent` 分支，不需要额外处理逻辑。

#### `RunInferenceRunReady.accepts_tool_call_events`（field 15）

与 field 8 同类（服务端声明「收不收埋点」），但**搭车发送**：工具执行批次写进已有的 `invoke_model.tool_call_batches`（proto 41278，field 4）或回合末的 `finish_run.tool_call_batches`（proto 41209，field 3），不新增帧。它同样不进入模型输入。

| 谁 | 做什么 | 证据 |
|---|---|---|
| 官方服务端 | 回 `true` | `docs/up_sample.json:810`；proto 41453 |
| 客户端（收集） | `recordToolCallEvents` 在 `!runReady.acceptsToolCallEvents`、`finishRunBatchesTaken` 或 attempt 已出错时直接 `return`，`pendingToolCallBatches` 始终为空 | `daemon.cjs:26836` |
| 客户端（生产者） | `createToolCallEventMiddleware` 包住 `promptToolSession.getExecutor`，每次工具执行结束产出一条事件；`DeferredInteractionResponseError` 不产出（留到重试） | `daemon.cjs:21581-21583 / 26857` |
| 客户端（发送） | 在下一次 `invoke_model` 前 `takePendingToolCallBatches()`；剩余的并入 `finish_run` 后清空 | `daemon.cjs:26824 / 26831` |
| 客户端（关掉时） | **完全静默**：无 warn、无遥测，只是不发送 | `daemon.cjs:26836` |
| 服务端 | 两端都不读批次：上游只看 `finish.aborted`，本仓库只看 `finish.aborted` | 上游 `service.rs:390-398`、本仓库 `inference/mod.rs:603-610` |

批次载荷（proto 41570 / 41576）：`invocation_id` 分组，每条 `RunInferenceToolCallEvent` 是 `tool_call_id`、`tool_identifier`、`started_at_ms`、`ended_at_ms`、`success`、可选 `error_class` / `error_classification` / `result_chars` / `result_images`。只含工具名、时间与结果规模，不含参数、输出正文或模型文本。

与 field 8 的差别：

| | `agent_event`（field 8） | `tool_call_batches`（field 15） |
|---|---|---|
| 关掉时的噪声 | 每轮一条 warn | 完全静默 |
| 传输成本 | 额外 `BidiAppend` 帧（http1） | 搭在已有帧里，不新增帧，但会撑大帧体 |
| 附带副作用 | 翻转 `caller_records_classifier_call` | 无 |
| 数据可复得性 | 事件只存在于流里，关掉即永久丢失 | 大多数事件是「工具已执行完」的事后统计，可本地重算 |

**用途边界**：服务端侧的产品统计（每个工具调用的耗时、成功率、结果规模），与工具结果回灌、重试判定、`invocation_end` 终止都无关。

**local loop 取舍**：**建议保持 false**。

- 本地 handler 不消费该字段（`inference/mod.rs:603-610` 只读 `aborted`），开了也只是把数据收下即丢，无功能收益。
- 本地不广告 `request_compression`（`diff.md` §1，有意不对齐：写方向是 loopback，压缩没有收益），批次走明文，工具密集的一组回合会让 `invoke_model` 帧体额外膨胀数 KB，换取一份本地无人读的统计。
- 关掉是零代价：无日志、错误码、帧顺序或其它字段受影响，客户端仅是 `pendingToolCallBatches` 恒空。
- 唯一该开的场景是「与上游 `run_ready` 逐位对齐做 parity 对比」，且需与 `accepts_agent_events` 一起开，并在 `docs/diff.md` §1 记成已对齐；若目标改为让本地 backend 真正统计工具耗时，动作不是打开这位，而是在 `start_invocation` / `finish_run` 里把批次读出并落库（目前两端都没有这条链路）。

#### `RunInferenceRunReady.accepts_client_first_call_timings`（field 16）与其 heartbeat 变体（field 23）

第三位同族埋点位，但**比前两位更容易踩坑**：它不只控制「有没有人读」，还决定客户端收 `run_ready` 之后**发哪一种帧**。

| 位 | 官方 | 关掉的影响 | 证据 |
|---|---|---|---|
| 16 `accepts_client_first_call_timings` | `true` | 客户端不发独立的 `client_first_call_timings` 帧 | `docs/up_sample.json:811`；proto 41454 |
| 23 `accepts_client_first_call_timings_on_heartbeat` | `true` | 客户端不发「借 `client_heartbeat` 捎带时序」的那条帧 | `docs/up_sample.json:830`；proto 41461 |

客户端选帧逻辑（`firstCallTimingsFrame`，`daemon.cjs:15845`）：

```text
field 23 为 true                → 时序塞进 client_heartbeat.first_call_timings（优先，覆盖下面两条）
field 16 为 true 且 transportMode 非 http1_sse / http1_poll → 发独立 client_first_call_timings 帧
otherwise                       → 不发
```

`transportMode` 取自响应头 `x-cursor-agent-transport-mode`（`AGENT_TRANSPORT_MODE_RESPONSE_HEADER`，`daemon.cjs:671`；attempt 内由 `onHeader` 写入，`daemon.cjs:26590`）。上游实抓的那条 `RunInferenceSSE` 响应只有 `content-type: text/event-stream`、没有该头，因此 `transportMode` 停在初值 `"unknown"`，时序帧照发；本仓库响应同样不带该头，行为一致。

两个连带事实：

| 事实 | 说明 | 证据 |
|---|---|---|
| 它是「一次性」的 | 只针对**第一次** `purpose=UNSPECIFIED` 的 invocation；`takeTimings()` 取走后即清空，后续调用不重发 | `daemon.cjs:15848`（`written` → `marks.takeTimings()`）、`15842` |
| 它会额外产生一条 heartbeat 帧 | field 23 打开时，首帧写定后再发一条**带 `first_call_timings` 的 `client_heartbeat`**；它与 `accepts_client_heartbeat`（field 7）控制的 5s 周期空心跳并存，且不受 field 7 约束 | `daemon.cjs:15845 / 26827`；debugger.db id 23 |
| 客户端 run_request 会提前声明 | `RunInferenceRunRequest.sends_client_first_call_timings`（proto 41490，field 21）取自客户端自己的 ctx 标记（`localLoopFirstCallMarksKey`），与 `run_ready` 无关；两侧实抓都是 `true` | `daemon.cjs:26809 / 26862 / 15847`；debugger.db id 17（upstream）/ 226（local） |

**载荷**：`RunInferenceClientFirstCallTimings`（proto 41108）——`invocation_id` 加 26 个 `double` 时序，覆盖传输（`stream_open_to_first_server_byte_ms`、`stream_open_to_run_ready_ms`）、prompt 准备（`prep_system_prompt_ms`、`prep_pre_turn_snapshot*`）、首帧（`frame_encode_ms`、`frame_handed_to_write_settled_ms`、`frame_bytes`）与 `prewarm_skip_reason`。不含 prompt 文本、工具名或模型参数。

**服务端消费**：**无**。上游 `service.rs:406-412` 与本仓库 `inference/mod.rs:620-626` 都把 `ClientFirstCallTimings` 和 `client_heartbeat` 一起忽略。

**与 field 8 / 15 的关键差异**：

| | `agent_event`（8） | `tool_call_batches`（15） | `client_first_call_timings`（16/23） |
|---|---|---|---|
| 关掉时的噪声 | 每轮一条 warn | 完全静默 | **完全静默** |
| 帧数影响 | 增加独立帧 | 不加帧 | 全关时不发；**开 23 会多一条心跳帧**（且不受 field 7 控制） |
| 有额外协商位 | 无 | 无 | `run_request.sends_client_first_call_timings`（客户端自报意愿，不改变服务端行为） |
| 数据可复得性 | 流内独占 | 可本地重算 | 只影响首帧时延观测，客户端另有 `ttftBreakdownEmitter` 记录同一批阶段 |

**local loop 取舍**：**建议维持 false**（本仓库现状）。

- 开了也不会被读（两端 handler 都忽略），收益为零。注意 `http1_sse` / `http1_poll` 的拦截依赖响应头 `x-cursor-agent-transport-mode`；本仓库不返回该头，一次开 16 就会真的发出时序帧，**不要指望 http1 让它自动失效**。
- 若开 23，会改变**心跳帧的语义**：客户端在首个 invocation 写定后补发一条带 26 个时序字段的 `client_heartbeat`，与 5s 周期空心跳并列；任何「心跳只当保活」的薄实现都要多处理一条分支。
- `run_request.sends_client_first_call_timings` 与其它 `supports_*` 位一样只是客户端自报意愿，不改变本地行为；`diff.md` §1 已据实记成 `true / 缺`，不是待补项。

## `RunInferenceRunReady.config_fingerprint`（field 17）

**结论：这是 `run_ready` 的配置版本号，只服务「握手前预写 invocation」（speculative）的等值校验。** 它不进 prompt、不进 provider 投影，也不参与 delta 以外的任何解码路径；本地不启用 speculative，因此保持为空。

```text
RunInferenceRunReady.config_fingerprint = 17  bytes   # 服务端算，样本 32B（SHA-256 长度）；`docs/up_sample.json:812`
RunInferenceRunRequest.cached_config_fingerprint = 19  optional bytes   # 客户端回显上一轮的值
RunInferenceRunRequest.speculative_invocations = 20    bool             # 声明「我按这份配置预写了」
RunInferenceInvokeModel.config_fingerprint = 6         optional bytes   # 每条预写调用再带一次
RunInferenceHeartbeat.accepts_speculative_invocations = 1  bool          # 服务端放行预写
```

三处字段号在 compact schema 里可核对：`RunInferenceRunReady|…|17 config_fingerprint 12|…`（`main.js`），`RunInferenceRunRequest|…|19 cached_config_fingerprint 12*|20 speculative_invocations 8|…`，`RunInferenceInvokeModel|…|6 config_fingerprint 12*|…`。

proto 现状：`run_inference.proto` 的 `RunInferenceHeartbeat` 只声明了 field 1（`accepts_speculative_invocations`），缺 field 2 `accepts_compressed_speculative_invocations`（`aiserver_v1.proto:41223-41225`）；本仓库发空心跳，两个字段号都无需补。`RunInferenceRunReady` 17 / `RunInferenceRunRequest` 19/20 / `RunInferenceInvokeModel` 6 三处本地 proto 都已有声明，不填即可。

### 客户端消费链

```text
RunReadySpeculation（每份「请求形状」缓存一次 run_ready，`daemon.cjs:26881`）
 ├─ key = toRunInferenceRunRequest() 置空 conversationId / conversationGroupId /
 │        promptCacheKey / routingConversation / previousRequestId / executePlan，
 │        requestHeaders 排序后序列化（`daemon.cjs:26865`）
 └─ apply(options, {attempt})
      attempt !== 0                         → 不预写
      缓存无 fingerprint（undefined / 长度 0） → 不预写
      否则                                    → cachedConfigFingerprint = fingerprint
                                                 speculativeRunReady = 缓存的 run_ready
                                                 （routed 模型另看 field 29 routed_speculation）
────────────────────────────────────────────────────────────────
openRunInferenceAttempt（`daemon.cjs:26811`）
 declaredFingerprint = speculativeConfigFingerprint(speculativeRunReady)
 有值  → runRequest.speculative_invocations = true
         runRequest.cached_config_fingerprint = 该值
         并用缓存里那份 request_compression 预先选定编码臂
         （TREATMENT 时再置 compresses_speculative_invocations=true，field 26）
 空    → await ready2（真实 run_ready）后才允许写 invocation，全量非推测
────────────────────────────────────────────────────────────────
心跳放行（`daemon.cjs:26818`）
 heartbeat.accepts_speculative_invocations === true
   → allowInvocationWrites(declaredFingerprint)，排队中的 invocation 开始写
   → 若心跳还带 accepts_compressed_speculative_invocations 且客户端选了 TREATMENT，
     换用预建的 speculativeRequestEncoder
────────────────────────────────────────────────────────────────
真实 run_ready 到达（`daemon.cjs:26819`）
 assumed === undefined                         → 直接采信，放行
 sameSpeculatedRunReady(assumed, served)       → 一致则 allowInvocationWrites(served 指纹)
   两边指纹都非空：只比指纹（bytesEqual）
   否则：整条消息 equals，仅归一化 agentRunRequestLogRequested /
         configFingerprint / labelingUsageToken
 不一致 → RunInferenceSpeculationMissError("RunInference run_ready differed from the one the attempt assumed", Unavailable)
          → failEverything + abort（`daemon.cjs:26577`）
          → classify 特判：attempt === 0 时按 retry / immediate，不计 server error、不计 transport error（`daemon.cjs:26601`）
```

### 关键语义

| 事实 | 说明 | 证据 |
|---|---|---|
| 空 = 不预写 | `RunReadySpeculation.apply` 的预写分支要求 `cached !== undefined && fingerprint !== undefined && attempt === 0`；`speculativeConfigFingerprint()` 对 `undefined` 与长度 0 都返回 `undefined`。服务端不填 17 ⇒ 客户端永远拿不到指纹 ⇒ 既不置 `speculative_invocations`，也不看心跳放行位，直接「等 `run_ready` → 全量写」 | `daemon.cjs:26577 / 26881` |
| 回退比对为什么存在 | `sameSpeculatedRunReady` 在任一侧指纹为空时退化成整条消息 `equals`（并把 served 的 `configFingerprint` 归一化成 assumed 的值再比）。assumed 侧必然非空，所以这个分支只服务「served 侧为空」，即同一 run 的两帧来自配置不同的服务端实例（滚动发布、多副本） | `daemon.cjs:26576-26577 / 26819` |
| 它比较的是「本轮配置」而不是 prompt 前缀 | 指纹覆盖整份 `run_ready`（能力位、模型身份、压缩配置…），不是 `delta_base.prefix_sha256`（`aiserver_v1.proto:41168-41171`，那份才是 prompt 前缀） | proto 41280 / 41455；`RunInferenceDeltaBase` field 3 |
| 必须是稳定派生 | 指纹进的是「上一轮假设 = 这一轮实际」的等值比较；按回合/请求变化会让每轮都 miss，等于把预写路径变成固定的「一次重试」 | 同 `smart_mode` 文档结尾约束；miss 后的 retry 分支见上表 |
| 不一致不是 `CONFIG_MISMATCH` | 不一致由客户端自己抛 `Unavailable` 并立即重试；`invocation_end.error.refusal = CONFIG_MISMATCH` 是另一条路径，会让客户端整轮失败 | `cursor-inference-service.md` §4 |
| 与 routed 模型叠加 | 经典 Auto 的 `routed_speculation`（field 29）额外受 10 分钟 miss 退避与 23 分钟缓存年龄限制（`ROUTED_SPECULATION_MISS_BACKOFF_MS` / `ROUTED_SPECULATION_MAX_AGE_MS`） | `daemon.cjs:26852-26853` |

### local loop 取舍：保持为空

- 本地 `run_ready_defaults`（`inference/mod.rs:774-788`）不填 17；`RunInferenceRunRequest` 也不读 19 / 20；`emit_heartbeat`（`inference/mod.rs:1258-1267`）发的是空 `RunInferenceHeartbeat`，从不回 `accepts_speculative_invocations`。整条链路两端都关，客户端走 `await ready2` 的全量路径。
- 只填 17 而不回放行位是纯噪声：客户端拿到指纹却等不到心跳，`awaitInvocationWriteTag` 会一直等到 `run_ready` 或取消（`daemon.cjs:26826-26827`），预写不会发生。
- 要开需要三件事一起做：① 心跳回 `accepts_speculative_invocations`；② `begin` 允许在 `run_ready` 之前到达的 `invoke_model` 排队（并接受 `speculative_invocations` / `cached_config_fingerprint`）；③ 17 由稳定配置派生（例如对「去掉会话相关字段后的 `run_ready` 序列化」取 SHA-256），保证同一模型配置每轮一致。代价是多一条状态机分支与一个必须稳定的派生规则。

#### 补上能省多少：本机实测

预写能省的**只有「客户端本地发 `run_request` → 收到 `run_ready`」这一段**，省不掉 provider 首包。下面是本机两轮 local run 的 `BidiAppend` 时间线（`~/.cursor-byok-next/cursor-proxy-debugger.db`；两轮各自的 `RunInferenceSSE` 是 id 12 与 81）：

| 交换 | 相对起点 | 内容 | `durationMs` |
|---|---|---|---|
| 12 | 0 | `RunInferenceSSE` 起流（读方向） | 3,405（整轮） |
| 13 / 15 / 19 | +7 / +104 / +3,405 | `BidiAppend` run_request / invoke_model / finish_run | 31 / 1 / 1 |
| 82 / 83 / 89 | +5 / +288 / +6,318 | 第二轮 `BidiAppend` run_request / invoke_model ×2 | 148 / 118 / 1 |

即从 `run_request` 落到 `invoke_model` 的间隔是 **≈97 ms（首轮）/ ≈283 ms（次轮）**，全程在本机 `127.0.0.1`。这段里 `run_ready` 由 `run_ready_message`（`inference/mod.rs:632`）同步生成：读一次 `knowledge.local_cursor_rules()`（`knowledge.rs:397`，走 blocking pool 读规则目录）+ `project::requested_context_window` + `run_ready::summarization_config` + `prompt_model_metadata`。这三步都在本次 run 内一次性计算，正是 speculative 想绕开的那部分。

可对照上游同一位置的实际构成（`docs/up_sample.json:850-853`）：

```text
provider_ttft_ms        = 629.9 ms   ← provider 首包，预写省不到
server_first_output_ms  = 644.2 ms   ← 到首个输出帧
server_dispatch_ms      =  13.0 ms   ← 服务端派发，这才是 speculative 想压缩的量级
```

所以本地的收益上限 ≈ 客户端写 `run_request` 的往返 + 握手窗口，实测 **≈100–300 ms**，且只在同一会话的第二次及以后尝试、请求形状命中缓存（`attempt === 0` 且 `RunReadySpeculation.served` 有该 key）时才有候选；首轮永远无从预写。注意 283 ms 里有相当部分是客户端自己组装 prompt，不属于握手，预写只能覆盖其中的握手段。

#### 为什么可能为负

| 风险 | 机制 | 证据 |
|---|---|---|
| 每轮 miss → 固定多一次 attempt | 指纹按整份 `run_ready` 比对，而本地的 `run_ready` 含 `non_file_rules`（读盘结果随规则编辑变化）、`summarization`（随窗口缩放）、`routed_model_display_name`（随解析出的插件模型变化）。任一项变化即 `RunInferenceSpeculationMissError`，客户端对 attempt 0 的处置是 `retry / immediate`（不记 server/transport error，但**多一次真连接**） | `daemon.cjs:26601` |
| 掩盖配置漂移 | 预写意味着「服务端先按上一轮的配置断言，再在真实 `run_ready` 回来时校验」。不一致时只能静默 abort 重试；不能用 `CONFIG_MISMATCH`（那会让客户端整轮失败，`cursor-inference-service.md` §4），问题更难定位 | 同上 |
| 本地没有公网 RTT 可省 | 上游要它压的是到 `api2.cursor.sh` 的跨网握手；本地写方向 `BidiAppend` 与读方向 `RunInferenceSSE` 都落在 `127.0.0.1`（`harness/proxy.rs` 的 host 白名单把 `*.cursor.sh` 改写到本地） | `docs/diff.md` §4；`docs/protocol/cursor-inference-service.md` §2 |
| 收益不落在用户可感的位置 | 省下的是「握手等待」，不改变 provider TTFT（约 630 ms / 插件模型可能更长），也不改变首 token 之后的速度 | `up_sample.json:850` |

#### 结论

- **不补 17，保持整条 speculative 链关闭**：本地净收益在噪声区间，且增加了必须长期稳定的派生约束与一条掩盖配置漂移的回退路径。
- 若将来真要降首字延迟，性价比更高的两个落点（本仓库当前缺口）：`first_output_timing`（本地能真实量到 `server_dispatch_ms` / `provider_ttft_ms`，现在客户端走兜底）与 `response_info`（影响两轮以上会话的 reasoning 签名回放，见 `apps/desktop/docs/RUN_READY_PARITY.md` §A5）。
- 唯一会改变这个判断的前提：本地 `run_ready` 也改成「按请求形状缓存」（现在每 run 重算 `summarization_config` / `prompt_model_metadata` / 读盘 rules），那时指纹是缓存改造的顺手产物，不是独立收益项。

## `RunInferenceRunReady.thinking_notes`（field 20）

**结论：这不是 prompt 字段，是「语音通话口播摘要」专用小模型的广告位。** 服务端在这里声明「客户端可以用哪个模型把 agent 的私有 reasoning 压成一句人话」；真正的调用是客户端发回的独立 `invoke_model`，`purpose = THINKING_NOTE(2)`。

```text
RunInferenceRunReady.thinking_notes = 20
└── RunInferenceThinkingNotesConfig
    └── 1 model: InferenceRequestedModel        # 本机 upstream 为 gemini-3.5-flash-lite（docs/up_sample.json:822-827）
```

与服务端无关的三点：它不是 `prompt_model_metadata` 的一部分（不改 system prompt / 工具描述）、不是 `summarization` 的一部分（不参与上下文压缩）、也不是 `InferenceThinkingStreamPart.is_already_summarized`（后者是主模型 reasoning 自己的摘要标记）。

### 客户端消费链

| 环节 | 行为 | 证据 |
|---|---|---|
| 握手解码 | `run_ready.thinking_notes.model` 缺省则不构造，整条链不装 | `121.js`：`thinkingNotes: void 0===Ie.thinkingNotes?.model ? void 0 : { model, inferenceClient: ze(THINKING_NOTE) }` |
| 注入 run | 装配成 `session.thinkingNoteSession`（用 `createProtoSessionProvider` 建的独立 session，剥掉 thought-signature marker） | `daemon.cjs:26835`；`withoutThoughtSignatureMarkers(...)` |
| 累积 | `onThinkingSealed(text)` 把已封口的 reasoning 追加进 buffer，按 message id 分段 | `7764.js` `class ThinkingNotes` / `onThinkingSealed` |
| 触发 | buffer ≥ 40 字符 **且** 距上次调用 ≥ 5s（`MIN_THINKING_CHARS=40`、`MIN_CALL_INTERVAL_MS=5000`） | 同上 `schedule()` |
| 调用 | 一次 `invoke_model`：`maxTokens=60`、3s 超时（`NOTE_TIMEOUT_MS=3000`）、`purpose=THINKING_NOTE` | 同上 `summarize()` / `requestNote()` |
| prompt | system 要求「把 coding agent 的私有推理翻成一句 ≤25 词、不提工具/命令/路径/代码/URL/模型名的人话」；user 为 `Request(≤300) + Last note(≤200) + Reasoning(≤4000)`（`THINKING_NOTE_MAX_NOTE_CHARS=200`、`THINKING_NOTE_MAX_THINKING_CHARS=4000`） | 同上 `requestNote()` / `thinkingNoteUserText()` |
| 输出 | 规范化引号、压空白、只取第一句、截断到 200 字符；与上一条相同则丢弃 | 同上 |
| 下发 | `listener.sendUpdate(thinkingNote)` → 客户端把它当 `agent.v1.ThinkingNoteUpdate`（`agent_v1.proto:5598` field 28）推给 UI/语音播报 | `7764.js` `thinkingNote(e)` |
| 失败 | 调用失败或拿不到 session ⇒ `memory.stopped = true`，**整轮 run 不再发 note**；不影响主模型链路 | 同上 `catch` |

### local loop 取舍：保持不广告

- 本地没有语音通话消费端，`start_invocation`（`inference/mod.rs:660`）不读 `invoke.purpose`，会把 `purpose=2` 的 invocation 当普通模型调用转发给插件 provider。
- 广告后客户端会以约 5s 的节奏持续发这类调用；插件模型没有 flash 档，代价按主模型计，产物无人消费。
- 客户端在 `notes` 缺席时完全静默（不构造 session、不打日志），关掉零代价。
- 唯一该开的场景是「完整语音通话 parity」，前提是本地先有口播消费端与便宜模型分级。

## `RunInferenceRunReady.summarization`（field 5）

**本机证据版本**：Cursor `3.32.10`，工件 `extensions/cursor-agent-host/dist/121.js`（wire → 内部结构）、`7764.js`（压缩策略与阈值判断）、`.../agent-host-daemon/dist/bin/daemon.cjs`（local loop 消费）。压缩后的变量名与模块号随版本失效，定位方式见文末「验证」。

**结论：这段是服务端在声明「客户端的上下文压缩（compaction）策略」，不是让服务端去总结。** 桌面版把压缩完全放在 agent-host 里执行，服务端只给模型、字符预算和 6 个阈值；真发出去时是一条普通的 `invoke_model`，`purpose = CONTEXT_SUMMARIZATION(1)`（`RunInferenceInvokeModel` field 3，见上文）。

```text
RunInferenceRunReady.summarization = 5                  # 每个 run 由 RunRequest 生成一次
├── model = 1                     InferenceRequestedModel  # 总结器身份
├── is_fallback_to_main_model = 2 bool                     # “它就是主模型”
├── max_prompt_chars = 3          int32                    # 总结 prompt 的字符预算
└── background = 4                RunInferenceBackgroundSummarizationConfig
    ├── 1 unused_tokens_threshold_to_start          int32?
    ├── 2 unused_percent_tokens_threshold_to_start double?
    ├── 3 unused_tokens_threshold_to_persist        int32?
    ├── 4 unused_percent_tokens_threshold_to_persist double?
    ├── 5 require_trigger_threshold_for_mid_loop_persist bool
    └── 6 discard_on_error                               bool
```

`unused_*` 一律指**窗口还剩多少空闲**（`maxTokens - usedTokens`），不是已用多少。四者分两组：`to_start` 决定何时在后台起跑总结任务，`to_persist` 决定何时把已完成摘要并入上下文。

| # | 类型 | 含义 | 方向 | 取值 | 证据 |
|---|---|---|---|---|---|
| 1 | `InferenceRequestedModel model` | 总结器模型身份（model_id / parameters / built_in_model），与 `resolved_model` 同型 | 服务端→客户端 | `docs/up_sample.json:763-772` 为独立 flash 模型；本仓库复用主模型 | proto 41554；`121.js` `Ve(Ie.summarization)` 要求该字段存在，否则整段 config 视为未广告 |
| 2 | `bool is_fallback_to_main_model` | 声明「总结器就是主模型」，服务端没有独立 summarizer | 服务端→客户端 | 上游 true；本仓库 true | proto 41555；三个副作用见下节 |
| 3 | `int32 max_prompt_chars` | 序列化后总结 prompt 的**字符**预算（含 `<summarization_request>` 后缀） | 服务端→客户端 | 上游 `2,800,000`；本仓库按窗口缩放（356k → `996,800`）；`<=0` 视为未设 | proto 41556；`7764.js` `ht()` 超出时按 max-min 公平分配丢弃/截断最旧消息 |
| 4.1 | `optional int32 unused_tokens_threshold_to_start` | 剩余 token 少于该值即起跑后台总结 | 服务端→客户端 | 上游 `10000`；本仓库未设 | proto 41095；`7764.js` `a()` 转成 `maxTokens - N` 候选，与其它 start 候选取 min |
| 4.2 | `optional double unused_percent_tokens_threshold_to_start` | 剩余 token 比例低于该值即起跑（0.1 = 剩 10%） | 服务端→客户端 | 上游 `0.1`；本仓库 `0.1` | proto 41096；同上，转成 `maxTokens*(1-p)` 候选 |
| 4.3 | `optional int32 unused_tokens_threshold_to_persist` | 剩余 token 少于该值才允许把**已完成**摘要并入上下文（回合结束、云代理主动压缩、仍值得压缩的复核） | 服务端→客户端 | 上游 `10000`；本仓库未设 | proto 41097；`7764.js` `rh()` = 先满足 start **且**（`unused<=N` 或 `unused/max<=p`）；mid-loop 是否走这个判定由 4.5 决定 |
| 4.4 | `optional double unused_percent_tokens_threshold_to_persist` | 同上，按比例 | 服务端→客户端 | 上游 `0.1`；本仓库 `0.1` | proto 41098；同上，两条件 OR |
| 4.5 | `bool require_trigger_threshold_for_mid_loop_persist` | 回合中途并入摘要前，是否要求已到达 **start（trigger）** 阈值 | 服务端→客户端 | 上游 true；本仓库未设（false） | proto 41099；`7764.js` `runWithSummarizationRetry`：`shouldPersistMidLoop = 图片阈值 \|\| 请求体阈值 \|\| !d \|\| start阈值(Xx) \|\| idle_timer`；`d=false` ⇒ 后台完成即并入，不再回看 start 阈值 |
| 4.6 | `bool discard_on_error` | 后台总结出错时直接丢弃候选，保留压缩前上下文 | 服务端→客户端 | 上游 true；本仓库未设（false） | proto 41100；`7764.js` `handleSummarization`：`!1 !== discardOnError` 才走「丢弃 + 保留旧上下文」；否则落 placeholder 分支，`WaitForCompletion` 模式下抛错 |

字段号在 `main.js` 的 compact schema 里可核对：`RunInferenceSummarizationConfig|1 model #0|2 is_fallback_to_main_model 8|3 max_prompt_chars 5|4 background #1`，`RunInferenceBackgroundSummarizationConfig|1 …5?|2 1?|3 …5?|4 1?|5 …8|6 …8`。

### 客户端消费链路

```text
121.js  Ve(Ie.summarization)                        # 只有 model 存在才构造
 ├── maxPromptChars = value > 0 ? value : undefined
 └── backgroundProps = Fe(background)               # 6 字段逐项改名为 *BackgroundSummarization 后纯赋值
        │
        ▼  attempt = { summarization, backgroundSummarizationProps }
 ├─ shouldStartBackgroundSummarization(used, max)   # 后台并发预压缩的触发
 ├─ runWithSummarizationRetry → mid-loop persist      # 摘要并入上下文的触发
 ├─ handleSummarization → 失败分支                     # discard_on_error / placeholder
 └─ promptSession(model, inferenceClient = CONTEXT_SUMMARIZATION)
        └── 真发 LLM 调用时走 invoke_model，purpose = 1
```

**缺席语义**：`summarization` 或它的 `model` 缺席时 `Ve()` 返回 `undefined`，客户端退化成「主模型 + 2.8M 按窗口缩放」的总结器（`121.js` `he(e)`：`le=28e5`、`ue=1e6`，即窗口 ≥1M 时取 2.8M，否则 `floor(2.8M × window / 1M)`）。因此这段是**可选广告**，不是必填契约。

这两处默认常量与本仓库 `SUMMARY_PROMPT_SCALE_WINDOW` / `DEFAULT_SUMMARY_PROMPT_CHARS` 同值，说明本仓库的缩放公式是照客户端写的。

### 两组阈值怎么合

客户端 `7764.js` 的三个纯函数（`a` 构造 start 阈值，`Xx` 判 start，`rh` 判 persist）：

```text
Xx(used, max) = used >= a(max, props)
  a(max) = min( [ max - unusedTokensToStart,
                  max * (1 - unusedPercentToStart),
                  usedTokensToStart ] 中的已设置项 )      # usedTokens* 只能由客户端内部产生

rh(used, max) = Xx(used, max) && (
        max-used <= unusedTokensToPersist
     || (max-used)/max <= unusedPercentToPersist
     || (used >= usedTokensToPersist) )                   # 第三项同样是客户端内部项
```

`max` 是 `tokenDetails.maxTokens`，来自客户端对自身 usage 的归一化：`extended_usage` 的 `max_tokens` 位（`121.js` `resolveExtendedUsage({... maxTokens: e.maxTokens ...})`）。本仓库在 `inference/mod.rs:1210` 用 context window 填这个位；上游 `docs/up_sample.json:1450` 同样是 `256000`。**没有这个分母，`unused_percent_*` 与 self-summary 的 0.9 窗口都算不出来。**

上游 `docs/up_sample.json:762-782`（窗口 256k）的合成结果：

| 阈值 | 计算 | 触发点 |
|---|---|---|
| `to_start`: 10,000 tokens | used ≥ 246,000 | |
| `to_start`: 0.1 | used ≥ 230,400 | 取 min ⇒ **230,400（90%）** |
| `to_persist`: 10,000 | used ≥ 246,000 | |
| `to_persist`: 0.1 | used ≥ 230,400 | 与 start 取 AND ⇒ **246,000（96.1%）** |

即「90% 时后台起跑，96% 时才敢把摘要换进去」。绝对 token 值只在窗口很小时成为主约束：32k 窗口下「剩 10,000」= 68.75% 已用，先于「剩 10%」触发。

本仓库 `docs/local_sample.json:199-222` 只给两个 `0.1`：起跑与 persist 都落在 90%，且 `require_trigger_threshold_for_mid_loop_persist` 未设，回合中途只要后台完成就并入，persist 带宽实际没有起作用。

`rh()`（persist）在客户端有四处判定、外加一次存档复核，全部走同一组字段：回合末的 `End-of-turn` 并入、`runStep` 中途并入、`cloudAgentProactiveTokenLimitError` 主动压缩前的检查，以及恢复存档时 `stillWarrantsCompaction`。所以 `unused_*_to_persist` 不只影响「什么时候换上下文」，也影响云代理是否抛主动压缩错误。

### `is_fallback_to_main_model` 的三个副作用

`121.js` 的 `new o5(promptSession, isFallbackToMainModel, opts)`：

1. `maxPromptChars = opts.maxPromptChars ?? scaled(2.8M × 窗口/1M)` —— 只有 fallback 才允许按窗口派生默认值；非 fallback 又未给值时没有预算。
2. `serverSwitchesSummarizer = !isFallbackToMainModel` —— 非 fallback 时重试会让服务端换 summarizer；fallback 时客户端不请求换模型。
3. `maxOutputTokens = fallback ? undefined : 32_000` —— 用主模型总结时不额外限输出长度；独立 summarizer 默认 32k。

指标 `agent.summarization.fallback_attempts` 也由该位驱动。本仓库设 `true` 且复用主模型，三点自洽；接独立 summarizer 时三处要一起改。

### `max_prompt_chars` 是双预算

- **字符预算**：`max_prompt_chars`。本仓库按 `2.8M × window / 1M` 缩放，等价于「字符数 ≈ 窗口 token × 2.8」，即最多允许把整个窗口的对话塞进总结 prompt。
- **字节预算**：客户端硬顶 9 MiB（`7764.js` `at=9437184`）。实测 bytes/char 会把字符预算顶穿时，自动下调预算再截断（对中文/代码密集场景才会命中）。
- 截断只丢**最旧**的整条消息，剩余按 max-min 公平分配字符；最后仍放不下任何一条会抛 `Cannot fit any summarization message within prompt char budget` 并进入重试（预算每轮下调，最低 50,000）。

### 后台总结 ≠ 谁真正做压缩

`supports_self_summary = 2` 为 true（本仓库已设）时，客户端优先**自总结**：主模型在自己的会话里内联压缩（`7764.js` `getSummarizer`：`forceExternalModel` 未设且 `canUseSelfSummary` 为真就走 self summarizer）。`background` 阈值只是「另一条触发条件」。`summarization.model` 主要服务于：强制压缩、自总结撞 input-limit 后的 fallback、以及 `WaitForCompletion` 阻塞式压缩。

这解释了为什么独立模型缺席也不致命：本仓库的场景几乎总走 self-summary，外部 summarizer 只是兜底。注意 `supports_self_summary` 是 `RunInferenceRunReady` 的**独立 field 2**，不在 `summarization` 里；两位要一起看。self-summary 具体用哪套模板、摘要消息里带不带 transcript 指针，由同一条消息的 field 21 / 22 决定，见下文「`self_summary_flavor`（field 21）/ `self_summary_include_transcript`（field 22）」。

### 与 compaction 上报的关系

压缩发生时，下一次 `invoke_model` 可带 `InferenceStreamRequest.compaction_trigger`（field 27；proto 133-137：`used_tokens` / `reserved_tokens` / `window_fraction`）。它不是压缩结果回执，而是**本回合压缩规则本身的快照**：客户端 `compactionTrigger(ctx)` 把同一批阈值拆成三个候选数组（`unused_tokens_to_start → reserved_tokens`、`unused_percent_to_start → 1-p`、self-summary 的 0.9 窗口 → `window_fraction`），各自取 min/max 后由 `compactionTriggerToProto` 写入。

它只在**尚未产生任何 summary archive** 时随请求发出（`withModelCallState`：`summaryArchives.length > 0 ? undefined : orchestrator.compactionTrigger(ctx)`），也就是首个压缩发生前的那次调用。本仓库不读这个字段。

### 本仓库现状 vs 上游

对应代码 `apps/desktop/src/loop_service/run_ready.rs:78-102`（`summarization_config`）：

| 项 | upstream（`up_sample.json:762-782`） | 本地 | 后果 |
|---|---|---|---|
| `model` | 独立 flash 模型 | 复用 `resolved_model` | 可用；外部总结失败无独立降级 |
| `is_fallback_to_main_model` | true | true | 一致 |
| `max_prompt_chars` | 2,800,000（显式） | 996,800（按 356k 缩放） | 同一公式；上游在 256k 窗口仍给满 2.8M，说明官方是显式给值，不靠客户端派生 |
| start 阈值 | 10,000 + 0.1 | 只有 0.1 | 小窗口下比上游晚起跑（上游 32k 时 68.75% 就起跑） |
| persist 阈值 | 10,000 + 0.1 | 只有 0.1 | 大窗口下一样（都是 0.1 生效）；小窗口下本地更早允许并入 |
| `require_trigger_threshold_for_mid_loop_persist` | true | 未设 | 回合中途不再回看 start 阈值，后台一完成就并入；回合末那条 `rh()` 判定不受影响 |
| `discard_on_error` | true | 未设 | 失败走 placeholder/抛错而非静默保留旧上下文 |

差距登记在 `docs/diff.md:135`（P1）。补齐时按上表逐项写即可；`model` 用独立模型需要插件侧真有可用的小模型，否则维持 fallback 更安全。

### 未确认

- 客户端内部还有 `usedTokensThreshold*`、`requestBodyCharsThreshold*`、图片数 ≥ 85（`GH=85`）等触发维度，但 compact schema 只有上述 6 个字段，其余只能由客户端本地配置产生，服务端无法设置。
- `require_trigger_threshold_for_mid_loop_persist=true` 时「回合结束仍保留未完成的后台尝试」（`[summarization-hold] Keeping the attempt open…`）的完整时序没有逐行验证，只知道它与 persist 判定、`discard_on_error` 同处 `runWithSummarizationRetry` 分支。

### 验证

```bash
A=/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist
# 1) wire → 内部结构（6 字段改名）
rg -o 'function Fe\(e\)\{.{0,700}' $A/121.js
# 2) 阈值合成与 persist 短路
rg -o 'unusedTokensThresholdToStartBackgroundSummarization&&n\.push.{0,900}' $A/7764.js
rg -o 'requireTriggerThresholdForMidLoopPersist.{0,400}' $A/7764.js
# 3) 失败分支
rg -o 'discardOnError.{0,400}' $A/7764.js
# 4) 字段号
rg -o 'RunInferenceBackgroundSummarizationConfig\|[^"]{0,300}' $A/main.js
```

## `RunInferenceRunReady.self_summary_flavor`（field 21）/ `self_summary_include_transcript`（field 22）

**本机证据版本**：Cursor `3.32.10`，工件 `extensions/cursor-agent-host/dist/{121.js,7764.js,main.js}` 与 `.../agent-host-daemon/dist/bin/daemon.cjs`。

**结论：`supports_self_summary`（field 2）决定「谁来压缩」，这两位决定「压缩用什么模板、压缩后的替代消息里放不放 transcript 指针」。** 三者是同一段压缩能力的三个独立开关，缺一个只会退化成默认形态，不会关掉压缩。

```text
RunInferenceRunReady
├── 2  supports_self_summary            bool    # 开关：客户端可以「让主模型在自己会话里内联压缩」
├── 21 self_summary_flavor              string? # 选哪套压缩 prompt / 哪种摘要消息形态
└── 22 self_summary_include_transcript  bool    # 摘要消息里是否插入 transcript 位置指针
```

同一名字还出现在 `InferenceResponseInfo.self_summary_flavor`（field 9）：压缩那次 invocation 的响应可以再回一次 flavor。本机 bundle 里这条只被拷进 `resolveResponse(...)` 的结果对象，没有任何语义读取点（`121.js`、`daemon.cjs` 各一处纯赋值），因此**不能靠响应中途改 flavor**；真的只在 `run_ready` 读。

| # | 类型 | 含义 | 方向 | 取值 | 证据 |
|---|---|---|---|---|---|
| 21 | `optional string self_summary_flavor` | 选哪套 summarizer 实现与压缩 prompt | 服务端→客户端 | 白名单 `generic` / `anthropic-explicit` / `openai-compact` / `xai-compact`；样本 `xai-compact` | proto 41459；compact schema `RunInferenceRunReady\|…\|21 self_summary_flavor 9?`（`main.js`）；白名单 `KNOWN_SELF_SUMMARY_FLAVORS`（`daemon.cjs`）；`docs/up_sample.json:828` |
| 22 | `bool self_summary_include_transcript` | 摘要替代消息里是否插入「完整 transcript 的路径 + 检索方法」 | 服务端→客户端 | 布尔；样本 `true` | proto 41460；schema `22 self_summary_include_transcript 8`；`docs/up_sample.json:829` |

### 客户端消费链

```text
run_ready                          daemon.cjs（local loop）/ 121.js（wire → 内部）
 ├── supportsSelfSummary = runReady.supportsSelfSummary      # field 2，独立读取
 ├── selfSummaryFlavor    = parseSelfSummaryFlavor(runReady.selfSummaryFlavor)   # field 21
 │       parse = 白名单内原值，其余（含 undefined）→ undefined
 └── selfSummaryIncludeTranscript = runReady.selfSummaryIncludeTranscript        # field 22
        │
        └─ 装配 selfSummaryConfig（仅当 supportsSelfSummary === true）
              flavor: attempt.selfSummaryFlavor ?? "generic"
              enableTranscriptEnrichment: attempt.selfSummaryIncludeTranscript === true
                    │
                    ├─ getSummarizer → new <按 flavor 选的 class>
                    └─ buildSummaryMessage → k8(flavor, ctx, { includeTranscript })
```

`getSummarizer` 的 flavor 分支（`7764.js`）：

| flavor | summarizer | 压缩 prompt / 摘要消息 |
|---|---|---|
| `generic` | `xa`（`SelfSummarizer`） | `You are an intelligent assistant, tasked with summarizing … <summarization_request>`；替代消息为 `<summary_content>…</summary_content>` + 「Total summaries generated so far … 继续工作」；`includeTranscript` 透传给 `k8("self-summary", …)` |
| `xai-compact` | `ZV extends xa`（`XaiCompactionHandler`） | `You are a conversation compactor …` 九段模板，输出 `<summary>…</summary>`；替代消息包成 `<conversation_summary>This session is being continued …`；客户端本地把本次摘要写成 `compaction/segment_NNN.md` + `compaction/INDEX.md`（`persistCompactionSegmentAfter`），并在消息尾部插入 segment 目录指针；`agentTranscriptsFolder` 缺失时回落到 `enableTranscriptEnrichment` |
| `openai-compact` | `HV`（`OpenAICompactionHandler`） | OpenAI 的 compaction prompt 变体；保留至多 10,000 token 用户消息；`settledSnapshotCacheSafe = true`（后台压缩只取已稳定前缀，保 prefix cache）；`renderDurableBlocks("openai-compaction", …)` 默认带 transcript 指针 |
| `anthropic-explicit` | `ja`（`AnthropicCompactionHandler`） | Anthropic 的 `<analysis>` + `<summary>` 压缩 prompt 变体（剥离 `<analysis>` 只留 `<summary>`）；`settledSnapshotCacheSafe = true`；`renderDurableBlocks("anthropic-compaction", …)` 默认带 transcript 指针 |

flavor 还决定 `partitionMessages` 里 leading / trailing 段的排列：`7764.js` 的 `le` 表对 `self-summary` / `openai-compaction` / `anthropic-compaction` / `xai-compaction` 各有一套顺序（`xai-compaction` 的 `transcript` 段排最后）。

### field 22：它加的是什么

`include_transcript = true` 时，`he()`（`7764.js`）在 trailing 段插入一段**指针文本**，不是 transcript 内容本身：

```text
### Transcript location:
  This is the full JSONL transcript of your past conversation with the user (pre- and post-summary): <path>

  If anything about the task or current state is unclear (missing context, ambiguous requirements,
  uncertain decisions, exact wording, IDs/paths, errors/logs), you should consult this transcript.

  How to use it:
  - Search first for relevant keywords (task name, filenames, IDs, errors, tool names).
  - Then read a small window around the matching lines to reconstruct intent and state.
  - Avoid reading linearly end-to-end; the file can be very large and some single lines can be huge.
  - Files contain one structured json event per line including user/assistant messages.
    Currently tool calls and results are excluded.
```

`useXml = true` 时外面套 `<transcript_location>…</transcript_location>`；external summarizer 的 override 走 `he(e, t, false)` 的 markdown 形式。

三种来源，按上下文依次尝试：

| 上下文 | 注入内容 |
|---|---|
| `agentTranscriptsFolder`（本地 IDE / CLI） | 该目录下的 `<convoId>/<convoId>.jsonl`；subagent 走 `<parent>/subagents/<subagentId>.jsonl` |
| `cloudTranscriptFetchable && conversationId`（云端） | 提示调用 `cursor-cloud-batch-fetch-details {bcIds:[id], includeTranscripts:true}` 把 transcript 写成文件再读 |
| `transcriptLookupHint`（外部 summarizer） | 原样注入「用你的 transcript 工具读」的说明 |

三者都空时 `he()` 返回 `undefined`，这段文本不会出现。

指针文本里那句「Currently tool calls and results are excluded」与 3.32.10 的实际文件不符：本机 `agent-transcripts/<convoId>/<convoId>.jsonl` 的 `content[].type` 统计为 `text` 113、`tool_use` 181、`turn_ended` 1，即**工具调用有、工具结果没有**。这是文案滞后于实现，说明 agent 能回查「调了什么、参数是什么」，但查不到工具输出。

**两个边界**：

1. **它影响的是持久化消息，不是压缩请求。** transcript 段加在 `buildSummaryMessage` 产出的**替代消息**里（和摘要一起留在会话中，之后每轮回灌），`generateSummary` 的输入是 `inContextMessages + summarizationPrompt`，不含这段。代价是压缩后每轮的 prompt 多几百字节，收益是后续 agent 能回查原话/路径/报错。
2. **只有 `run_ready` 能设。** `InferenceResponseInfo`（响应侧）没有 `include_transcript`，没有按 invocation 覆盖的通道。

`xai-compact` 与它是两种互斥的带外记录方案：`xai-compact` 一旦拿到 `compactionSegmentsDir`，`k8` 的 `includeTranscript` 被写成 `void 0 === o && enableTranscriptEnrichment`，即**主动关掉 transcript 指针**，改用 segment + `INDEX.md` 指针（`Full verbatim rollouts of previous segments are available at <dir>/segment_*.md … See <dir>/INDEX.md for a table of contents`）。segment 只含本次被压缩的那段，transcript 含全量。

两套目录其实是同一根下的兄弟：`compactionSegmentsDir = <agentTranscriptsFolder>/<convoId>/compaction`（subagent 为 `<agentTranscriptsFolder>/<parentConvoId>/subagents/<subagentId>/compaction`，`7764.js` 的 `Jd = "compaction"`），而 transcript 是 `<agentTranscriptsFolder>/<convoId>/<convoId>.jsonl`。差别只在「本次被压缩的那段 + 索引」与「全量 + 不含 tool result」。

### local loop 实现：按模型家族派生 `self_summary_flavor` + `self_summary_include_transcript = true`

- 四套 compaction handler（含 `xai-compact` 的 `persistCompactionSegmentAfter` / `writeCompactionSegment` 本地 segment 写盘）全部在客户端（`daemon.cjs` / `7764.js`）内执行，服务端只负责把标准 completion 流跑通并下发白名单 flavor。
- 本地 `run_ready_defaults`（`apps/desktop/src/loop_service/inference/mod.rs`）由 `model_vendor::self_summary_flavor` 按稳定模型配置派生 field 21，并同时下发 `self_summary_include_transcript = true`（field 22）：
  - `anthropic` 族 → `"anthropic-explicit"`（`<analysis>`/`<summary>` 提取 + `settledSnapshotCacheSafe`）
  - `xai` 族 → `"xai-compact"`（九段模板 + 客户端本地 `compaction/segment_NNN.md` 落盘，与 `docs/up_sample.json` 一致）
  - 显式 OpenAI / GPT / o1 / o3 / o4 / Codex → `"openai-compact"`（handoff 压缩 + 10k token 用户消息保留 + `settledSnapshotCacheSafe`）
  - `google` / `zai` 与走 `vendor="openai"` 工具集兜底的模型（DeepSeek / Qwen / Kimi 等）与未知模型 → `"generic"`（配合 field 22 带上 transcript 指针）。

### 未确认

- 响应侧 `InferenceResponseInfo.self_summary_flavor` 的用途未定位到消费点。本机只见「写入 `resolveResponse` 结果对象」，之后无读取；可能是为将来「按响应改压缩格式」预留，也可能在别的 bundle（`cursor-local-agent-runtime`）里被消费，未验证。
- 本地机器上 `~/.cursor/projects/<project>/agent-transcripts/<convoId>/` 下目前只有 `<convoId>.jsonl`，还没有 `compaction/` 子目录：`xai-compact` 未被本机上游会话触发过（`docs/up_sample.json` 是 Grok 轮次，不代表每次都压缩），所以 segment 文件形状只按 `V_()` 的模板核对，未做文件级验证。

### 验证

```bash
A=/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist
# 1) flavor 白名单与解析
rg -o 'KNOWN_SELF_SUMMARY_FLAVORS=\{.{0,200}' $A/agent-host-daemon/dist/bin/daemon.cjs
# 2) run_ready → attempt 的两位
rg -o 'selfSummaryFlavor:parseSelfSummaryFlavor.{0,300}' $A/agent-host-daemon/dist/bin/daemon.cjs
# 3) summarizer 分支
rg -o 'switch\(a.onSelfSummaryStart.{0,1600}' $A/7764.js
# 4) transcript 指针文本
rg -o 'function he\(e,t,n\)\{.{0,900}' $A/7764.js
# 5) 字段号
rg -o 'RunInferenceRunReady\|.{0,900}' $A/main.js
rg -o 'InferenceResponseInfo\|.{0,200}' $A/main.js
```

## 模型 picker：`AvailableModel.model_picker_badges`

`aiserver.v1.AiService/AvailableModels`（proto 56606 附近；消息 `AvailableModelsResponse.AvailableModel`，proto 3045）里，默认 local loop 只做 merge：把插件模型追加到官方响应之后，其余字段照抄官方。系统设置「不显示官方模型」开启后改为只下发本地目录，并写 `display_configuration.routed_model_view_config.hide_routed_model_view = true` 隐藏 Auto；`GetUsableModels` 同样跳过上游。

### `AvailableModel.model_picker_badges`（field 48）

| # | 类型 | 含义 | 方向 | 取值 | 证据 |
|---|---|---|---|---|---|
| 48 | `repeated ModelPickerBadge` | 模型行右侧的小标签，与模型名同行渲染 | 服务端→客户端 | 空 = 不显示 | proto 3092；本地截图（下方「取值」） |

`ModelPickerBadge`（proto 3126）：

| # | 类型 | 含义 | 取值 | 证据 |
|---|---|---|---|---|
| 1 | `string label` | 标签文字 | 任意短文本，本仓库曾填插件名 `"Magpie"` | proto 3137 |
| 2 | `Variant variant` | 配色 | `0` unspecified、`1` ACCENT、`2` NEUTRAL、`3` SUCCESS、`4` WARN、`5` DANGER | proto 3128-3135 |
| 3 | `bool dismiss_on_selection` | 用户选中该模型后是否隐藏 | 布尔 | proto 3139 |

`Variant` 的取值与截图对照（本机实测 Cursor 3.x）：

```text
variant = 1 (ACCENT)  → 蓝底标签，即本地曾出现的 "MAGPIE" 胶囊
variant = 2 (NEUTRAL) → 中性灰标签
```

**用途边界**：这是**分类/状态标记**，不是模型身份。模型身份由 `name`（field 1）、`server_model_name`（field 18）、`vendor`（field 42）与 `named_model_section_index`（field 38）表达；picker 的分组由 section 索引决定，与标签无关。

**local loop 的取舍**：本仓库保留 field 48 的结构声明（与 proto 一致，便于对照官方模型带的标签），但插件模型把它留空（`Vec::new()`），所以 picker 不渲染标签。每个插件模型都带同一个 `ACCENT` 标签时，picker 每行都出现同一块蓝底文字，既不是需要扫描的状态，也没有新信息（来源已由 `plugin:` 前缀的 id、vendor 名与插件分组表达）。官方模型自己用的标签（例如订阅档位、Beta）仍原样转发。

**同一语义的第二个位置**：`EnumParameterValue.model_picker_badges`（proto 32279，field 6）是同一结构挂在枚举参数取值上，用来标记某个参数取值（如某档 effort）附带标签；本仓库不写参数级标签。

## 关联

- 抓包：`apps/desktop/docs/CURSOR_CAPTURE.md`
- 上游同语义实现：`jsProject/cursor-byok/server/src/cursor/inference/`（请求投影、调用生命周期、响应编码）
- 相邻包：`agent.v1` 的 `AgentService`（见 `agent-v1.md`；其中 `Run*` 属 backend loop，不接管）
- 两条 loop 的取舍：`cursor-agent-loop-routing.md`
- 模型 picker：`agent.v1.AgentService/GetUsableModels` 与 `aiserver.v1.AiService` 的模型列表方法，两者关系待确认；`AvailableModel.model_picker_badges` 的语义见上文