# 移植记录：Cursor 协议调试器（Go cursor-capture → Rust）

上游实现：`cursor-byok/support/cursor-capture/`（2338 行 Go + 2179 行原版 web，无 Go 单测）。
本移植：`crates/cursor-capture/`（5454 行 Rust，含单测 + 204 行 build.rs；web 适配 local loop，2361 行）。

范围原来只有一件事：**独立进程把 Cursor API 流量转到 `api2.cursor.sh`，边转发边抓包，并用调试页查看**。独立 CLI 仍是这个模型（不改 harness MITM）。桌面应用在可选 Cargo feature `cursor-capture` 下把同一套流式抓包管线接入 `harness/proxy.rs` MITM `CursorRelay`，调试页挂在 backend 同一端口的 `/__debuger__/`，见文末「桌面接入」。

## 目录映射

```text
cursor-byok/support/cursor-capture/
├── main.go              50 行  CLI
├── types.go            189 行  配置 / Exchange / Payload / Frame
├── capture.go           95 行  限长拷贝读取器
├── capture_pipeline.go 345 行  请求响应捕获与解码收尾
├── decode.go           380 行  Connect 帧 + protobuf 视图
├── decode_stored.go    397 行  历史回填、HTTP 解压、动态类型
├── server.go           144 行  单端口反向代理
├── store.go            243 行  内存窗口 + SQLite 打开
├── store_queries.go    354 行  查询 / 关联会话 / SSE
├── web.go              141 行  调试 API + 内嵌静态页
└── web/               2179 行  原版调试界面

crates/cursor-capture/
├── src/
│   ├── main.rs         114 行  CLI（`--no-open`）
│   ├── lib.rs           25 行  模块入口
│   ├── config.rs       152 行  回环地址与默认值
│   ├── types.rs        268 行  JSON 契约（含 ExchangeRoute、SummaryPage）
│   ├── capture.rs      224 行  http_body 限长拷贝与收尾状态
│   ├── decode.rs      1322 行  Connect 帧 + prost-reflect
│   ├── record.rs       905 行  统一实时流式抓包管线（Recorder / Tee）
│   ├── sink.rs          98 行  后台单线程有界队列
│   ├── store.rs        999 行  捕获编号、内存窗口 + rusqlite
│   ├── proxy.rs        271 行  axum 转发（委托 Recorder）
│   ├── web.rs          245 行  调试 API / SSE / rust-embed
│   └── tests.rs        831 行  解码 / 存储 / 流式转发 / 调试 API
├── build.rs            204 行  清洗提取 proto 再编 FileDescriptorSet
└── web/               2361 行  调试界面（已适配 local loop）
```

行数为 `wc -l` 实测。web 在原版基础上已移除 `RunSSE` 过滤并适配 `RunInferenceSSE`、`Local`/`Upstream` 来源筛选与隐藏 `heartbeat` 帧开关。

## 差异清单

每一行都是**刻意**的，不是没抄完。

| # | 主题 | 上游 | nsh 版 | 原因 |
|---|---|---|---|---|
| 1 | 语言 / 进程 | 独立 Go module `cursor-proxy-debugger` | workspace crate `cursor-capture`，二进制同名 | 用户要求 Rust 写逻辑；不进 nsh 运行时 |
| 2 | web | `//go:embed web/*` | `rust-embed` 嵌同一份 `web/` | 用户要求 web 直接用原版，不重写成 NSH TSX |
| 3 | protobuf | `protoc-gen-go` 生成静态类型 + `protoregistry.GlobalFiles` | `protox` 编 FileDescriptorSet，`prost-reflect` 动态解码 | nsh 的 aiserver proto 太大，prost 生成代码不适合调试器；动态解码才能按 RPC 路径选消息 |
| 4 | 提取 proto 折行 | Go 生成器会写 `BUILT\` + 换行 | `build.rs` 先拼回 `BUILT_IN` | 标准 proto 词法不认反斜杠续行 |
| 5 | 嵌套类型名 | 字段写成 `Parent_Child` | `build.rs` 改成 `Parent.Child` | proto3 嵌套类型用点号；下划线名不存在 |
| 6 | 未解析压缩名 | Go 生成代码里没有 `K0` / `u0` | 编译失败时把未定义类型改成 `bytes` | 当前提取文件仍有未解析短名；改成 bytes 才能编过描述符，未知字段仍可当原始载荷看 |
| 7 | 反向代理 | `httputil.ReverseProxy`，`FlushInterval = -1` | axum + hyper 客户端，响应体边读边写 | Rust 标准库没有等价 ReverseProxy；http_body 流式拷贝保持 SSE / Connect 不缓冲 |
| 8 | 上游地址 | 写死 `https://api2.cursor.sh` | 默认相同，`Config.upstream_url` 可覆盖 | 单测必须打本地 echo，不能打外网 |
| 9 | SQLite | `modernc.org/sqlite` | `rusqlite` bundled | 纯 Rust 绑定，测试指向临时文件 |
| 10 | 数据目录 | `UserConfigDir()/cursor-byok/cursor-proxy-debugger.db` | `~/.cursor-byok-next/cursor-proxy-debugger.db` | 本应用标识是 Cursor-BYOK-Next；库文件名保持上游，方便对照 |
| 11 | 浏览器 | `github.com/pkg/browser`，`-open` 默认开 | `open` crate，`--no-open` 关掉 | 无头测试和 CLI 脚本不能弹浏览器 |
| 12 | SSE | `http.Flusher` + 15s `: heartbeat` | axum `Sse` + comment heartbeat | 契约仍是 `event: ready` / `event: update` / 心跳，原版 `EventSource` 不用改 |
| 13 | 调试路径 | `/__debuger__`（上游拼写） | 同 | web 的相对 `api/` 请求依赖这个前缀 |
| 14 | 清空期间的在途流 | 清库后独立重置编号，回调只带编号 | 存储层在同一把锁内清库、切换捕获代次、重置编号；拒绝旧代次更新 | 保留公开编号从 1 重启的行为，不让旧流污染新记录，也不取消旧流的转发 |
| 15 | 单帧更新 | Go 原地更新 | Rust 原地更新，帧所有权直接交给记录 | 避免每帧深拷贝已累计的 `Exchange`，保留实时可见和按需落盘的语义 |
| 16 | 正文收尾 | 以 `Read` / `Close` 返回值收尾 | 区分正常结束、读取错误、未读完即丢弃；取消信息沿用 `error` 字段 | 不把中断误记为 `completed`，同时保持现有 Web 状态契约 |
| 17 | 启动时的帧补齐 | 每次启动都重写全部行，无论是否真的补出帧 | `Hydration::{Changed, Unchanged}` 只在真写入或出错时返回 `Changed`；且改为在 `get(id)` 读取单条记录时按需补齐并回写 `payload_json` 与 `summary_json`，`ExchangeStore::persistent` 不再在启动时扫描全表回填或预加载 `load_recent` | 原启动全表批扫（`O(N^2)`）与预加载会在数据库体积大时卡住启动；按需补齐仅在查看具体记录时触发，且无变更时不写库 |
| 18 | 解码错误 | `Proto` / `Inflate` / `Hex` 都把底层错误压成 `String` | 变体携带 `#[source]` 的类型化错误（`hex::FromHexError` / `io::Error` / `prost::DecodeError`） | `Error::source()` 原先在这些分支恒为 `None`，日志里追不到根因；代价是 `DecodeError` 不再能 `Clone`/`Eq` |
| 19 | 帧数上限 | `frame_count(usize) -> i32` 名字像计数器 | `clamped_i32(usize) -> i32` | 函数做的是饱和转换，被当作计数器读会让人误以为它统计了什么 |
| 20 | `Debug` 与锁 | `Debug for ExchangeStore` 取存储锁 | 只打印 subscriber 数量 | 持锁回调里打印 `Debug` 会自锁 |
| 21 | 死代码 | 保留 `database_path()` | 删除 | 无调用点，保留只会漂移 |
| 22 | 正文收尾的执行域 | `poll_frame` / `Close` 内同步解码并写 SQLite | poll / Drop 只往有界队列（256 项）交一个任务，专用线程 `cursor-capture-store` 拥有解码器与 `Connection` | 在转发线程里做 JSON 序列化和 `busy_timeout=5s` 的同步写会卡住代理；析构里做递归重活也违反“析构不阻塞”。队列满是显式 `note_error`，转发照常 |
| 23 | 慢订阅者 | 无（Go 侧无回放队列） | 每订阅者有界队列（1024 帧），满了就断开该订阅者；历史同时受 4096 帧和 64 MiB 限制 | 无界积压的 `Bytes` 只能靠历史裁剪释放，慢读者会让内存随捕获增长 |
| 24 | 摘要查询 | 反序列化整行 `Exchange` 再取 summary | 只读 `summary_json` 轻量列，命中内存缓存时优先用它 | 摘要列表不该把正文与帧读进内存，历史越长暂停越久 |
| 25 | 摘要过滤 | memory 与 SQLite 两条路径行为不同 | 两条路径都按 `conversation_id` 过滤，并按 `started_at_ms DESC, id DESC` 分页 | 同一个 API 在不同后端给出不同结果是隐藏的契约分叉 |
| 26 | 更新闭包 | — | 闭包仍在锁内执行，但用线程局部深度标记拒绝回调 `get`/`status`/`summaries`/`conversations`/`clear`，拒绝原因写入独立的 `refusals`（不进 `last_error`，因为随后一次成功写会清掉它） | 非重入锁内回调 store 会自锁；不能只靠注释约束内部 API |
| 27 | 未压缩帧 | 每帧复制 payload | 未压缩帧直接用调用方的切片；只有解压分支拥有 `Vec` | 统一分支返回类型不值得给每帧一次整段副本（单帧上限 64 MiB） |
| 28 | 清空代数读取 | 无（Go 同步写库，无代次） | 转发路径 `AtomicU64` Acquire 读；`create_in_generation` 仍在锁内校验 | 后台写入持 store 锁做 SQLite I/O 时，读代数不能再抢同一把锁，否则请求在发往上游前等待上次落盘 |
| 29 | 丢包计数 | 无独立计数 | `note_error` 只碰独立的 `AtomicU64` + 短锁；`status` 把丢包文案并进 `databaseError`，成功写库不清掉它 | 队列满时若同步写 `inner.last_error`，会和慢数据库抢锁；成功持久化也不该把丢包藏起来 |
| 30 | 调试页耗时 | 收尾时 `now - startedAt` | 转发完成 / 失败 / 取消时用 `Instant` 钉死 `duration_ms`，再随记录入队 | 积压时后台解码和队列等待会把上游很快的请求显示成高延迟 |
| 31 | 摘要列表 | 无 LIMIT，全表 `ORDER BY` 后整表返回 | 默认 LIMIT 500、上限 2000；`GET /api/exchanges?limit=&offset=` 返回 `{items,total,limit,offset}`；调试页「加载更多」扩大窗口。不给 `state` / `route` / `path` / `method` / `requestKind` 建索引（前端内存过滤，选择性极低） | 行数一多，慢的是全表排序再吐给前端，不是缺过滤索引；会话筛选仍走 `conversation_id` |
| 32 | 列表索引 | `(conversation_id, started_at_ms DESC)` | 补 `exchanges_started_idx(started_at_ms DESC, id DESC)`；同名替换会话索引为覆盖 `(conversation_id, started_at_ms DESC, request_bytes, response_bytes)`，不增加索引数量 | `ORDER BY started_at_ms` 的 LIMIT 走 started 索引；`conversations()` 聚合可只扫覆盖索引。旧库按 `pragma_index_info` 列数重建一次，启动不每次 DROP |
| 33 | TLS 提供者 | Go 直接用 `crypto/tls` 默认配置 | `rustls` 显式安装 `aws-lc-rs` 作为进程默认提供者（`ring` 仍被 `rcgen` / `hyper-rustls` 传递进依赖图） | rustls 0.23.48 把 `crypto::ring::default_provider` 标为废弃：ring 不支持后量子密钥交换；且两个提供者同时在图里时 rustls 不会自己选。显式选 `aws-lc-rs`，与 `apps/desktop/src/harness/proxy.rs` 的 MITM 代理同一个提供者 |

启动后的正文收尾与流式帧都在 `cursor-capture-store` 线程上完成；转发路径只做有界入队。2 MiB 限制的是每方向原始正文副本，不是解码后帧的总内存；`max_exchanges` 也仅限制内存窗口，不限制磁盘保留量。

## 必须保持的语义（两侧一致）

| 不变量 | 上游 | nsh 版 |
|---|---|---|
| 只监听回环 | `validateLoopbackAddress` | `validate_loopback_address` |
| 调试页在 `/__debuger__/`，其余路径转发上游 | `server.go` mux | `proxy.rs` nest + fallback |
| 敏感头脱敏为 `[已隐藏]` | `isSensitiveHeader` | 同名单 |
| 单向载荷上限 2MiB，帧上限 2000 | `types.go` 默认值 | 同 |
| 抓包聚焦 local loop | 上游硬编码 `AgentService/RunSSE`（backend loop），web 过滤 `RunSSE` | 删除 `RUN_SSE_PATH` 硬编码与 web `RunSSE` 按钮，改为 `RunInferenceSSE` + `BidiAppend`；按 `rpc_method_descriptor` 反射解码流式类型，`UpdateConversationMetadataRequest` 与 `x-request-id` 参与会话关联；详情帧面板增加「隐藏 heartbeat」开关 | 本项目主打 local loop，不再接管 `AgentService/Run*` |
| 来源归属与统一流式管线 | 仅支持上游转发，无来源字段；`Recorder::tee_request` 完成后才入库 | `ExchangeSummary.route` 区分 `local` / `upstream`（UI 增加来源列与筛选）；`Server` 与 `Recorder` 共用同一套 `ConnectFrameDecoder` 增量解码管线，桌面端 `RunInferenceSSE` 进行中即实时显示 `Streaming` 与帧 | 桌面端抓包需要同时看到本地 local loop 与转发官方的流量并实时调试 |
| BidiAppend 解 hex/binary 内层 `RunInferenceClientMessage`，抽出 `conversation_id` | `decodeBidiClientMessage`（上游当时按 backend-loop 路径错解成 `AgentClientMessage`） | `decode_bidi_client_message` |
| 同 `request_id` 的捕获补齐 `conversation_id` | `associateConversationLocked` | `associate_conversation_locked` |
| JSON 字段名 camelCase：`startedAt` / `decodedLanguage` / `rawHex` | Go struct tag | serde `rename_all = "camelCase"` |
| 清空捕获后编号从 0 再加 | `clearExchanges` | `clear_exchanges` |

## 输出契约

调试 API 路径与上游相同：

- `GET /__debuger__/api/status`
- `GET /__debuger__/api/exchanges[?conversation_id=&limit=&offset=]`（`{items,total,limit,offset}`，默认 limit 500、上限 2000）
- `GET /__debuger__/api/exchanges/{id}`
- `GET /__debuger__/api/conversations`
- `DELETE /__debuger__/api/exchanges`
- `GET /__debuger__/api/events`（SSE）

前端仍请求相对路径 `api/status`，因此必须挂在 `/__debuger__/` 下。

## 验证

```sh
cargo test -p cursor-capture
cargo clippy -p cursor-capture --all-targets -- -D warnings
```

覆盖到的行为：

| 测试 | 固定的是 |
|---|---|
| `loopback_address_is_required` | 非回环地址拒绝启动 |
| `run_sse_uses_hardcoded_stream_types` | RunSSE 的请求/响应 protobuf 类型 |
| `connect_frames_decode_across_chunk_boundaries` | 5 字节 Connect 帧可跨 chunk 拼 |
| `gzip_json_content_is_pretty_printed` | gzip JSON 正文可展示 |
| `bidi_append_hex_client_message_extracts_conversation_id` | BidiAppend hex 内层 RunInference 消息 |
| `bidi_append_binary_finish_run_decodes_as_run_inference_client_message` | 真实捕获的 `data_binary`（`finish_run{turn_completed}`）按 RunInferenceClientMessage 解码成功 |
| `store_associates_conversation_by_request_id` | 同 request_id 补会话 |
| `debug_api_serves_original_ui_and_status` | 原版 HTML、status JSON、echo 正文与完成状态 |
| `stream_completes_and_persists_both_chunks` | 第二段发送前能读到第一段，重开 SQLite 后能读到完整捕获 |
| `clear_during_stream_does_not_overwrite_reused_id` | 清空后旧流继续转发，但不能覆盖复用编号的新记录 |
| `dropping_partial_stream_records_an_error_but_empty_body_completes` | 未读完丢弃记为错误，合法空体正常完成 |
| `an_update_closure_that_reaches_back_into_the_store_is_refused_not_hung` | 锁内回调再进 store 被拒绝并记录，不死锁 |
| `generation_and_queue_drops_do_not_take_the_store_lock` | 读清空代数、记丢包都不抢 store 锁；成功写库也不清掉丢包 |
| `record_buffered_keeps_pinned_duration_after_a_delayed_flush` | 入队前钉死的耗时不随后台解码等待膨胀 |
| `a_full_queue_is_reported_instead_of_blocking` | 抓包队列满时拒绝而非阻塞转发 |
| `store_associates_conversation_by_request_id`（memory 与 SQLite 各自运行） | 摘要过滤在两条路径上一致 |
| `summaries_page_limits_memory_and_sqlite_the_same_way` | 默认不再全表返回；limit/offset 与会话过滤在内存和 SQLite 上一致 |
| `persistent_store_replaces_conversation_index_with_covering_columns` | 旧的两列会话索引升级为覆盖索引，并补 `exchanges_started_idx`，不增加会话索引数量 |
| `debug_api_pages_exchange_summaries` | `/api/exchanges?limit=` 返回分页对象而不是全量数组 |

正文收尾是异步的，所以读取存储的测试先调 `Server::flush_captures()`（仅测试构建）把队列排空。

**未做的验证**：没有对真实 Cursor 安装做端到端抓包。那一步需要本机把 Cursor 指到 `127.0.0.1:9090`。

## 使用

```sh
cargo run -p cursor-capture -- --addr 127.0.0.1:9090
# 调试页：http://127.0.0.1:9090/__debuger__/
```

把 Cursor 的 API 流量指到该地址后，页面会列出 RunSSE / BidiAppend 等捕获。

## 桌面接入

桌面 app 在 Cargo feature `cursor-capture` 打开时，在 MITM 入口 [harness/proxy.rs](../src/harness/proxy.rs) 的 `CursorRelay` 按 `capture_enabled` 开关实时录制**全部 `*.cursor.sh` 解密流量**（含走本地 local loop 的 `RunInferenceSSE` / `BidiAppend`、经 `backend/proxy.rs` 转发官方的请求、以及未进白名单的 `UploadConversationBlobs` / `WarmUp` 等 RPC）。系统设置出现 Debug 分组（运行时开关 + 清空），调试 Web UI 挂在 backend 同一端口的 `/__debuger__/`。feature 关闭时：相关代码不进二进制，设置页没有 Debug 分组。**Release / 默认 `nsh` 构建关闭此 feature。**

不碰 CA、接管启停顺序、harness.json 读写路径，也不改 `harness/proxy.rs` 的只解密 `*.cursor.sh` 校验。来自本地 `backend` 的响应若经过 `backend/proxy.rs` 的 `forward_request` / `forward_buffered`（或 `Error::Http*` 上游失败），会携带内部头 `x-cursor-byok-route: upstream`；`CursorRelay::relay_response` 读取并剥离该头后将 `ExchangeSummary.route` 记为 `upstream`，其余经过本地 `backend` 应答的请求记为 `local`，未进白名单直连上游的请求记为 `upstream`。

### 与独立 CLI 的差异

原差异清单 1–32 只比较上游 Go 与本仓库的独立 Rust CLI。下面几行是 **独立 CLI 对桌面 feature** 的差异；编号接着写，避免覆盖已有行。

| # | 主题 | 独立 CLI | 桌面 feature | 原因 |
|---|---|---|---|---|
| 33 | 进程边界 | 独立进程监听自己的端口 | feature 条件编译进 desktop，与 backend 同进程，省 IPC、共享 backend 端口 | 计划原拟 14 |
| 34 | upstream 来源 | 拦截发往该进程的全部 HTTP | 在 `harness/proxy.rs` 的 `CursorRelay` 录制全部解密后的 `*.cursor.sh` 流量，并与 `backend/proxy.rs` 通过内部响应头区分 `local` / `upstream` | 覆盖 local loop 本地应答与未进白名单的 RPC，不遗漏也不重复录制 |
| 35 | 开关 | CLI 参数，进程级 | `harness.json` 的 `captureEnabled` + 设置页 Switch，`AtomicBool` 无锁热切换 | 计划原拟 16 |
| 36 | debug UI 端口 | 独立 loopback 端口上的 `/__debuger__/` | 与 backend 同端口，前缀 `/__debuger__/` | 计划原拟 17 |

`ExchangeStore` 本身是廉价 `Clone`（内部已是 `Arc`），所以公开的 `debug_router(store)` 直接接受 `ExchangeStore` 而不是 `Arc<ExchangeStore>`。需要把真实监听地址写进 status 页时用 `debug_router_with`。

### 参考表

| 项 | 值 |
|---|---|
| Feature 名 | `cursor-capture`（`apps/desktop/Cargo.toml`，`default` 为空） |
| 启用 | `cargo check/test/clippy -p nsh-app-cursor-byok-next --features cursor-capture` |
| 捕获点 | `apps/desktop/src/harness/proxy.rs`：`CursorRelay` 在 MITM 解密后为所有 `*.cursor.sh` HTTP 请求挂载 `Recorder::tee_request` |
| 归属标记 | `backend/proxy.rs` 与 `error.rs`（`Http` / `HttpStatus`）给经上游转发的响应附加内部头 `x-cursor-byok-route: upstream`，`CursorRelay` 剥离后标为 `upstream`，纯本地应答标为 `local` |
| 录制对象 | 全部经过 MITM 的 `*.cursor.sh` 流量（本地 local loop + 转发官方 + 未进白名单的 RPC） |
| 存储 | `~/.cursor-byok-next/cursor-proxy-debugger.db`（使用 `ExchangeStore::persistent_lazy` 延迟到首次抓包或访问调试页时才打开 SQLite，启动路径不做 SQLite I/O；`storage::data_dir()` 失败时退到临时目录；首次打开失败时退到内存窗口并记录状态错误） |
| 与 CLI 共用 db | 是，库文件名与路径约定相同 |
| 调试 UI | `http://127.0.0.1:{backend_port}/__debuger__/` |
| 运行时开关 | `Arc<AtomicBool>`，`Relaxed` 读写，无锁热切换。初值来自 `harness.json` 的 `captureEnabled`，在构造 `CursorProxy` 时注入同一 `Arc`，不是启动后再 `store(false)` |
| 敏感头 | 沿用 crate 的 `sorted_headers`：`authorization` / `cookie` / `set-cookie` / `proxy-authorization` / `x-api-key` 记为 `[已隐藏]`。与独立 CLI 共用同一个库，不能一侧原样录入、一侧脱敏；调用记录本身也是省略敏感头。库文件仍依赖本地目录权限 |
| 清空 | 关掉开关不删库、不清空；只通过设置页「清空捕获」按钮（或调试页 DELETE API）清空 |
| `nsh.json` | nsh 0.7.2 的 `features` 只作用于 `nsh-platform-*` 的 native 部件，**不能**打开应用 crate 自己的 Cargo feature；`nsh.json` 里写 `features` / `env` 之外的未知 key 会被忽略并告警。因此默认 `nsh check` / `nsh build` / `nsh package` / `nsh run` 都不启用此 feature。设置页用运行时探测 `Harness.captureEnabled` 等方法是否存在来决定是否渲染 Debug 分组（默认生成的 `native.d.ts` 不含这些方法）。预览 UI 与带 capture 的安装包由 `.github/scripts/package-with-capture.mjs` 生成：nsh 没有把 `--features` 传给应用 crate 的开关，脚本也不改 `apps/desktop/Cargo.toml`（改 `default` 再还原会在进程被杀时留下脏文件）。它只在 `PATH` 上放一个 `cargo` wrapper，给这次 `nsh package` 加上 `--features app_nsh_app_cursor_byok_next/cursor-capture`（生成宿主里应用 crate 的依赖名；根 workspace 则是 `nsh-app-cursor-byok-next/cursor-capture`），并断言产物二进制含 `__debuger__` / `cursor-proxy-debugger` 标记（输出在 `apps/desktop/.nsh/out-cursorcapture/`）。手改 `.nsh/rust/*/Cargo.toml` 的依赖行无效，nsh 每次生成宿主 manifest 都会重写 |

### Rust / TSX 边界

- `Harness.captureEnabled()` / `setCaptureEnabled(enabled)` / `clearCaptures()` / `debuggerUrl()` 只在 feature 打开时生成。
- `debuggerUrl()` 返回 `http://{backend_addr}/__debuger__/`，backend 尚未监听时为 `null`；打开调试页走已有的 `openUrl`。
- 「打开调试页」依赖 `nsh.json` 的 `capabilities.openUrl`：nsh 0.6 起 `capabilities` 是白名单，未声明时 `openUrl(http://…)` 被拒（`ERR_ACCESS_DENIED`），表现为点了没反应。`apps/desktop/nsh.json` 与 `test-fixtures/nsh.json` 都声明了 `"openUrl": { "schemes": ["http", "https"] }`；漏掉它按钮会静默失败。`debuggerUrl()` 为 `null`（backend 未监听）或 `openUrl` 返回 `{ opened: false }` 时，设置页显示 `settings.debug.open_debugger_unavailable` 提示而不是静默返回。
- 持久化字段是 Rust 的 `capture_enabled`，JSON 键遵循 `HarnessState` 的 `rename_all = "camelCase"`，所以是 `captureEnabled`。旧 `harness.json` 缺字段时默认为 `false`。feature 关闭时该字段不参与序列化。

### 验证

```sh
cargo check -p nsh-app-cursor-byok-next
cargo check -p nsh-app-cursor-byok-next --features cursor-capture
cargo test -p nsh-app-cursor-byok-next
cargo test -p nsh-app-cursor-byok-next --features cursor-capture
cargo test -p cursor-capture

# 带 capture 的安装包（macOS），产物在 apps/desktop/.nsh/out-cursorcapture/
node .github/scripts/package-with-capture.mjs macos
```

新增测试（一律 `tempdir`，不读真实数据目录）：state 往返、开关热切换、`forward_*` 在开/关时录/不录、清空、`debug_router` 可 merge 且 `/__debuger__/` 有响应、未传 store 的 `Backend::start` 使用 memory、无 feature 时 harness.json 不含新字段且 `/__debuger__/` 为 404。
