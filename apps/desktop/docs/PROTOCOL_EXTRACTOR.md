# 移植记录：协议提取器（Go extractor → Rust + oxc）

上游实现：`cursor-byok/support/cursor-protocol-extractor/extractor/`（3698 行 Go，含单测）。
本移植：`crates/cursor-protocol-extractor/`（约 6100 行 Rust，含单测）。

范围只有一件事：**从已安装 Cursor 的 JS bundle 抽出 local loop 需要的 protobuf 协议**。不移植 Go 代码生成（`scripts/generate.sh` / `protoc-gen-go`），不提取 `origin.v1` / `git_forge.v1` / `anyrun.v1` 等无关包。

## 目录映射

```text
cursor-byok/support/cursor-protocol-extractor/
├── extractor/
│   ├── main.go            132 行  CLI
│   ├── types.go           273 行  领域类型 + 正则
│   ├── messages.go        344 行  makeMessageType / 类体字段
│   ├── compact.go         514 行  $() schema / enumType
│   ├── services.go        191 行  枚举与服务
│   ├── modules.go         539 行  模块边界、合并、校验
│   ├── resolver.go        446 行  符号 / 别名 / webpack 导出
│   ├── generator.go       341 行  跨包复制
│   ├── renderer.go        395 行  proto3 文本
│   └── extractor_test.go  523 行  语法与合并测试
└── scripts/extract.sh           扫描 Cursor.app，原子替换输出

crates/cursor-protocol-extractor/
├── src/
│   ├── lib.rs              82 行  模块声明与 `extract_from_files` 入口
│   ├── main.rs             85 行  CLI（无 prettier）
│   ├── error.rs            52 行  带 `#[source]` 的提取器错误
│   ├── types.rs           958 行  领域类型 + 诊断
│   ├── ast.rs             240 行  oxc 节点取值（每个辅助函数 `#[must_use]`）
│   ├── scan.rs           1118 行  oxc Visit：消息 / 枚举 / 服务 / 模块
│   ├── compact.rs         511 行  $() 字符串 schema（仍按文本解析）
│   ├── resolver.rs        497 行  符号解析
│   ├── merge.rs           351 行  合并、归一化、包裁剪
│   ├── extract.rs         602 行  流水线 + 只生成 agent/aiserver + 原子写
│   ├── renderer.rs        453 行  proto3 文本
│   ├── validate.rs        194 行  Agent / Inference 形状（按块匹配）
│   └── tests.rs           965 行  对齐上游测试 + 包裁剪 + 诊断/写入
└── scripts/extract.sh     150 行  扫描 Cursor.app，原子替换输出
```

行数为 `wc -l` 实测，两侧都含测试。

## 差异清单

每一行都是**刻意**的，不是没抄完。

| # | 主题 | 上游 | nsh 版 | 原因 |
|---|---|---|---|---|
| 1 | 语言 | Go + 大量正则扫 bundle 文本 | Rust + oxc AST（`CallExpression` / `Class` / `ObjectExpression`） | 用户要求 Rust；AST 对工厂调用、类、赋值比正则稳 |
| 2 | compact schema | 正则找 `static $(){return[`，再切字符串 | 仍按字符串解析 `$()` 数组（`compact.rs`） | schema 本身是 `"Type\|1 name 9\|..."` 文本，不是 JS 对象；oxc 只能定位数组，字段编码还是上游规则 |
| 3 | 输出包 | 扫到的每个 `*.vN` 都写一份 proto | **只渲染 `agent.v1` 与 `aiserver.v1`**；其他包的声明留在合并索引里当复制来源 | local loop 编译的是 `agent_v1.proto` + `run_inference.proto`；但 `aiserver.v1` 会引用 `anyrun.v1` / `internapi.v1` 的类型，先裁掉就没法复制，只能留下未解析引用 |
| 4 | prettier | 默认把 Cursor bundle 拷到临时文件再 format | 不 format | 本仓库不改 Cursor 安装目录；oxc 直接吃压缩 JS；格式化不是提取正确性门槛 |
| 5 | proto 语法校验 | `jhump/protoreflect` 解析全部生成文件 | 不跑完整 proto parser；校验生成输出上的 Agent / Inference 必要形状 + 占位字段 | 本步没有 vendored protoc；形状检查按 message/service 花括号块匹配，避免跨声明误中 |
| 6 | Go 代码生成 | `scripts/generate.sh` → `protoc-gen-go` | 不做 | nsh 后续用 prost，不需要 Go 包 |
| 7 | 跨包复制 | 所有外部类型复制进当前包 | 只有 `agent.v1` / `aiserver.v1` 会渲染；渲染时把这两个文件引用到的其他包声明复制进来，Google well-known 走 import | 不渲染无关包，但引用仍然存在；保留复制来源才能让 `aiserver.v1` 不出现未解析类型 |
| 8 | webpack 碎片输入 | 正则匹配 `1:(e,t,n)=>{...}` | 解析失败且看起来像模块表时包一层 `({ ... })` 再 parse；包装后声明变少或错误变多则回退 | oxc 不能把 `1:(e,t,n)=>{}` 当合法 Program；包装成对象字面量后数字键仍能当模块边界 |
| 9 | 后置包前缀 | 正则全局扫 `X="aiserver.v1."`，按距离回填 | 先暂存短名枚举，扫完再用最近前缀补全 | compact 测试里 `__protoPackage117="aiserver.v1."` 写在 `enumType(...)` 之后 |
| 10 | 工作区 | 独立 Go module | 仓库根 `[workspace]`：`apps/desktop` + 本 crate | extractor 不进 nsh 运行时；桌面 crate 不再自带 workspace |
| 11 | oxc 解析错误 | 无（正则扫文本） | 记入 `diagnostics.parse_errors`；`--strict` 时失败 | 部分解析不能伪装成成功 |
| 12 | `--no-strict` | 形状校验失败也进诊断，仅 strict 时退出 | 形状错误记诊断，不直接 abort；`--no-strict` 仍写出文件 | 对齐上游 `strictExtractionValidation` |
| 13 | 写盘 | 直接覆盖输出目录 | `write_protos` 先写临时目录再 rename 替换，并清掉旧文件 | CLI 与 `extract.sh` 都要原子替换，避免半成品 proto |
| 14 | 读取与写出的路径类型 | 字符串路径 + 内部 `string` 拼接 | `&[PathBuf]` 输入、`&Path` 输出、`PathBuf` 字段 | `&[impl AsRef<Path>]` 让每个调用点都可能传不同类型，函数体又立刻 `as_ref()`；单一具体类型让签名与 `write` 的归属对齐，也避免泛型单态化 |
| 15 | 命名 | `Field::t` / `EnumValue::no` / `TypeToken::completeness` / `FieldKind::parse` | `Field::type_token` / `EnumValue::number` / `completeness`（`#[must_use]`）/ `from_bundle_kind` | 单字母缩写与“parse 但不会失败”的名字会误导调用方；`parse` 必须在失败时返回 `Result`，因此改名为 `from_*` |
| 16 | 诊断样本截断 | `String::truncate` 直接在字节下标处截断 | `truncate(trimmed.floor_char_boundary(SAMPLE_PREVIEW_CHARS))` | 原写法在多字节 UTF-8 边界会 panic；诊断本身是错误路径，不能在那里崩 |
| 17 | 诊断输出 | `map[key]` 索引 + 硬编码 `20` | `iter().collect()` 排序 + `take(DIAGNOSTIC_SAMPLE_LIMIT)` | 索引在缺键时 panic；魔法数字没有名字，两个输出点会漂移 |
| 18 | 模块内重复 | `build_module_imports` 与 `scan` 各自线性查模块起点 | `resolver::module_start_by_id` 一处二分/预表 | 两份逻辑对同一 bundle 偏移量的答案可能不同，二次映射会改坏已解析的 offset |
| 19 | 合并覆盖率 | 逐名 `clone` 后排序再比较 | `HashSet<&str>` + `difference`，`sort_unstable` | 覆盖率只是集合差，不需要一份拥有所有权的副本 |
| 20 | 扫描状态所有权 | `Scanner` 与 `BundleScan` 各有一份 `module_starts` | 只保留 `BundleScan` 的那一份 | 同一状态两个所有者，写入路径不一致时会导致偏移量错位 |
| 21 | 字段号校验 | `Field.No` 是裸 `int`；解析只要求能转 `int` | `FieldNumber::try_from(i32)` 校验 `1..=536870911` 且排除 `19000..=19999`；`Field::number` 只能由它构造 | 非法字段号（0、负数、保留段）以前会变成 `no = 0;` 这样的产物；把不变量推进类型后，解析器与渲染器都拿不到无效编号 |
| 22 | 浮点转整数 | Go `int(...)` 直接截断小数 | `f64_to_i32` / `f64_to_u32` 同时检查 finite、整数性、范围 | `1.5` 以前静默变 `1`，会悄悄改 schema 语义；现在落成 skipped-field 诊断 |
| 23 | Strict 完整性 | `validateRequiredAgentShapes` 只在“声明存在”时校验字段 | `validate_required_shapes` 按包要求声明必须存在，再校验成员 | 以前完全无 protobuf 的合法 JS 会写出两个空 package 并退出 0；现在 Strict 明确失败，Lenient 仍写文件但保留 `shape_errors` |
| 24 | 未知输入 | 未知 `kind` 回退 scalar / unary，无记录 | `parse_bundle_kind` 返回 `Option`；解析点记入 `diagnostics.unrecognized_inputs` | Strict 因上游格式漂移失败，Lenient 仍沿用旧 fallback，但漂移不再不可见 |
| 25 | 服务方法丢失 | 缺 `I`/`O` 时 `continue` | 有 `name` 但缺 `I`/`O` 的候选方法记入 `unrecognized_inputs` | 没有 `name` 的属性仍视为普通字段（有意跳过）；真正像方法的坏声明以前会静默消失 |
| 26 | 字段类型的读取形态 | Go 的 `Field` 只有 `Kind` + 各自可选字段，读者自行兜底 | `Field::field_type() -> FieldType::{Scalar{width}, Named{kind,name}, Map{key,value}}`，`MapValue::{Scalar,Named}` | 原始扫描态允许任意组合（scalar 带 map key 等）；渲染器与导入收集只读投影，类型数据与其形状绑定，`Optional` 的 width/name 不再由调用点各自猜 |
| 27 | 目录发布的契约 | `os.Rename` 两次，注释当作原子发布 | 文档明确为 **staged replace with rollback**；两次 rename 之间目标不存在，崩溃时旧内容留在 backup 目录 | 跨平台的普通 rename 无法原子替换非空目录；把契约说小才不会让读者以为有原子性 |
| 28 | 发布失败的错误 | 回滚失败会覆盖最初的发布错误 | `ExtractError::Publish` 同时保留 `source`（发布失败）、`rollback`（回滚失败）与 `backup`（旧内容所在目录）；清理失败作为附加 note，绝不替换原因 | 错误链必须保留“为什么没发布成功”，否则日志只剩“回滚也失败了” |
| 29 | 临时目录与旧 backup 清理 | `defer os.RemoveAll` 与 `let _ =` 静默 | 发布成功后的清理失败作为 `ExtractResult::write_warnings` 返回（CLI 打印），发布失败时的清理失败附加到 `Publish` 错误 | 清理失败说明临时盘已满或权限不足，静默会让下次运行更奇怪 |
| 30 | 未识别输入的诊断出口 | 无 | `Diagnostics::unrecognized_inputs`，Strict 计入 `has_failure()`，Lenient 只展示 | 上游格式漂移对 Strict 是失败，对 Lenient 是可见但不阻断 |
| 31 | JS 源码类型 | 正则扫文本，没有语法模式 | 先按 CJS 解析；出现解析错误时再按 ESM 解析，取错误少（同错取声明多）的一份 | Cursor 3.32 在 CJS bundle 里内嵌 ESM chunk：按 CJS 读，`import` 全变解析错误，该 chunk 的声明直接丢失 |
| 32 | `newFieldList` 的作用域 | 只在类里读字段 | 先确认当前类已声明消息类型，再解析字段数组；类外调用不解析 | protobuf 运行时自己也调 `newFieldList([s]).list()[0]`，那是运行时字段对象，不是 schema；以前会记成 skipped field 让 Strict 失败 |
| 33 | compact map 值 | 只接受标量 token，否则报错 | 命名 token 当作消息/枚举引用，与普通字段一样按 `#n` 展开；只有 `#n` 索引越界才记 unrecognized | proto3 的 map 值本来就可以是消息/枚举；新 bundle 的 compact schema 开始用 `#n` 指向同一个 `$()` 数组里的类型 |
| 34 | compact 枚举值 | 用正则从数组原文取名字 | 取名字前去掉 JS 行续接（`\` + 换行）；枚举前缀按缩写边界生成（`AgentHostCCPluginSourceType` → `AGENT_HOST_CC_PLUGIN_SOURCE_TYPE_`） | 长名字在 bundle 里会跨行，续接符留在名字里就不是合法枚举常量；每遇大写插下划线会把 `CC` 拆成 `C_C`，再和已有前缀叠成双份 |
| 35 | 占位字段判定 | 字段名匹配 `field_\d+` / `unknown` 就算占位 | 名字匹配后还要求该类型在本文件没有声明 | oneof case 可以合法叫 `unknown`，类型是同文件里嵌套的 `Unknown`；只看名字会把合法字段判成占位 |
| 36 | 输出目录替换 | 整个目录换掉 | 换目录前把手工维护的 `run_inference.proto` 带进新目录 | 提取器只写 agent/aiserver；`run_inference.proto` 是 local loop 手写的子集，换目录会把它删掉 |

## 必须保持的语义（两侧一致）

| 不变量 | 上游 | nsh 版 |
|---|---|---|
| 字段 `T` 简写（`{kind:"message",T}`）解析为引用 `T` | `parseFieldObject` | `parse_field_object` |
| webpack `n.d(t,{KS:()=>T})` 导出别名可解析服务 I/O | `buildWebpackExportAliasIndex` | `handle_webpack_export` + `TypeResolver` |
| 类型解析：期望 kind 优先于当前包 | `pickBestDefinition` | 同 |
| `r.Empty` / `r.Value` → `google.protobuf.*` | `wellKnownTypeName` | 同 |
| 赋值别名 `ua=Timestamp` 可解析 | `buildAliasIndex` | 同 |
| 声明覆盖率忽略 `google.protobuf` | `declarationCoverage` | 同，且只统计 local-loop 包 |
| 匿名 `{typeName, methods}` 服务对象可提取 | `anonymousServiceRe` | `visit_object_expression` |
| 同名消息合并：字段更完整、全限定引用优先 | `mergeMessagesByTypeName` | 同 |
| compact `$()` 抽出 `agent_mode_configs=46`、`ask_question_config=48` | `TestCompactFactoryExtractsRunInferenceModeConfig` | 同名测试 |
| `InferenceService` 必须有 bidi `RunInference` 与 `RunInferenceSSE` | `validateRequiredAgentShapes` | 同，按 service 块匹配 |

## 输出契约

生成文件名与上游相同：`agent_v1.proto`、`aiserver_v1.proto`。
每个文件仍是 `syntax = "proto3"` + `package agent.v1` / `aiserver.v1`。
`option go_package` 保留上游路径，只为文本对照，nsh 运行时不消费它。

local loop 下一步（prost / ConnectRPC）只应依赖：

- `aiserver.v1.InferenceService/RunInference` + `RunInferenceSSE`
- `aiserver.v1.BidiService/BidiAppend` 的请求形状（由生成文件 + 后续手写子集校验）
- `agent.v1.AgentClientMessage` / `AgentServerMessage` 只在做 backend loop（`AgentService/Run*`）时才需要，本仓库不接管，见 `docs/protocol/cursor-agent-loop-routing.md`

## 验证

```sh
cargo test -p cursor-protocol-extractor
cargo clippy -p cursor-protocol-extractor --all-targets -- -D warnings
```

覆盖到的行为（每条一个测试，对齐上游 `extractor_test.go`，另加包裁剪）：

| 测试 | 固定的是 |
|---|---|
| `parse_field_object_supports_shorthand_type` | `{T}` 简写 |
| `webpack_export_alias_resolves_service_message_type` | `r.KS` → 消息 |
| `resolver_prefers_expected_kind_over_current_package` | kind 优先于当前包 |
| `modern_factory_syntax_extracts_in_app_ad_service_types` | `makeMessageType` / `makeEnum` / 服务对象 |
| `resolver_maps_dotted_google_well_known_types` | `r.Empty` / `r.Value` |
| `assignment_alias_resolves_standard_protobuf_type` | 赋值别名 |
| `declaration_coverage_reports_unparsed_types_and_ignores_google_types` | 覆盖率忽略 Google 类型 |
| `extract_services_supports_anonymous_descriptors` | 匿名服务 |
| `merge_messages_prefers_*` | 合并策略 |
| `compact_factory_extracts_run_inference_mode_config` | compact `$()` / `enumType` / `QT` |
| `validate_required_shapes_accepts_run_inference_mode_config` | Inference 形状 |
| `validate_required_shapes_stays_inside_message_block` | 形状检查不跨 message 泄漏 |
| `validate_required_shapes_rejects_a_missing_message` / `..._a_missing_service` / `..._agent_package_without_stream_shapes` | 必需声明整体缺失即失败 |
| `strict_extract_rejects_a_bundle_with_no_declarations` / `lenient_extract_keeps_files_for_a_bundle_with_no_declarations` | 空提取：Strict 失败，Lenient 仍写文件 |
| `strict_extract_rejects_invalid_field_numbers` / `field_number_rejects_zero_missing_and_reserved_tags` | 0 / 负数 / 保留段 / 最大值边界 |
| `strict_extract_rejects_unknown_bundle_kind` | `kind` 未知不回退成功 |
| `strict_extract_rejects_a_method_missing_its_output` | 缺 `O` 的候选方法有诊断 |
| `local_loop_extract_drops_unrelated_packages` | 无关包不渲染文件（但仍留在复制索引里） |
| `scan_records_oxc_parse_errors` | oxc 语法错误进入诊断 |
| `no_strict_extract_keeps_files_when_required_shapes_are_missing` | `--no-strict` 仍写出文件 |
| `write_protos_replaces_directory_atomically` | 临时目录替换，清掉旧 proto |
| `module_syntax_inside_a_bundle_keeps_its_declarations` | CJS bundle 里的 ESM chunk 用 module 语法解析，不再记解析错误 |
| `new_field_list_outside_a_message_class_is_not_a_schema` | 类外的 `newFieldList([s])` 不算消息字段，不记 skipped |
| `compact_map_values_may_reference_another_declaration` | compact map 值可以是 `#n` 声明的引用，且能展开成全名 |
| `compact_refs_without_a_schema_entry_are_reported` | 越界的 `#n` 记 unrecognized |
| `compact_enum_value_names_are_decoded_before_prefixing` | 枚举值名字去掉 JS 行续接；`CC` 缩写不被拆开、不重复前缀 |
| `real_unknown_prefixed_field_names_are_not_placeholders` | 合法 oneof case `unknown`（有嵌套 `Unknown` 声明）不算占位 |

**端到端验证（Cursor 3.32.25）**：`scripts/extract.sh` 对 25 个 bundle 严格提取通过（`fields 241291/241291`、`declarations 8837/8837`、`skipped=0`、`unresolved=0`、`parse_errors=0`、`unrecognized=0`、`placeholders=0`），产出 9160 个消息、1063 个枚举、46 个服务。生成文件再用两处真实 parser 校验：`protoc 31.1`（vendored）对 `aiserver_v1.proto` 出 descriptor 无报错（它不参与 `apps/desktop/build.rs` 全量编译）；`agent_v1.proto` + `run_inference.proto` 由 `apps/desktop/build.rs` 的 prost 编译通过。`agent_v1.proto` 里的 `Type_Nested` 形式由 build.rs 的 `sanitize` 改写为嵌套引用，不在提取器输出里展开。
