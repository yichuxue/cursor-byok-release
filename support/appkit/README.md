# AppKit 后台窗口验收

在有图形会话的 macOS 上，从仓库根目录运行。指定与桌面扩展 `nsh-core` 同版本的本地 NSH CLI。每条命令单独创建临时目录和窗口，控制台打印报告目录。

```sh
node support/appkit/run.mjs /path/to/nsh
node support/appkit/run.mjs /path/to/nsh --dark
node support/appkit/run.mjs /path/to/nsh --timeline
node support/appkit/run.mjs /path/to/nsh --benchmark
```

这四条命令在临时目录创建独立应用 ID 和空用户目录。临时入口只导入 [内存夹具](../../apps/desktop/src/fixtures/Desktop.tsx)，复用正式壳和四页视图。Rust 扩展、正式 `App.tsx` 和用户数据库均不参与。测试网络未配置任何响应，macOS 沙箱限制写入临时目录，允许测试驱动使用回环通信。`nsh test --target macos` 在后台显示窗口，输入直达测试宿主。

## 原生空库验收

`--preflight` 单独检查隔离条件。`native.mjs` 包含这项预检，还会编译原生宿主并加载正式 [App.tsx](../../apps/desktop/App.tsx)。需要已完成 `make check-nsh` 的工作区、本地 NSH CLI、Apple Command Line Tools、含 `bin/cargo` 和 `bin/rustc` 的工具链根目录，以及本机已缓存的公开 Cargo 包和稀疏索引。原生测试每轮新建私有构建目录，脚本保留构建目录和报告供查验。

```sh
node support/appkit/run.mjs /path/to/nsh --preflight
node support/appkit/native.mjs /path/to/nsh /path/to/rust-toolchain
```

| 顺序 | 测试与报告 | 检查范围 |
| --- | --- | --- |
| 1 | 空白入口 `appkit.xml` | 错误应用 ID、错误目录均拦截，合法空目录允许加载 |
| 2 | 原生宿主 `apps/desktop/host.xml` | 在编译好的 macOS 开发宿主内再跑三项隔离预检 |
| 3 | 正式入口 `apps/desktop/native.xml` | [原生空库用例](Native.test.tsx)从概览和设置分别打开添加渠道表单，检查四页空状态、清理预览、备份清单和关闭主窗 |
| 4 | 正式入口 `apps/desktop/cancel.xml` | 从独立空库添加模型并取消测试，核对零调用和零推理发送 |
| 5 | 正式入口 `apps/desktop/model.xml` | [模型测试用例](NativeModel.test.tsx)从另一份空库添加模型，取消首次确认，再确认发送一次，核对接管保持关闭和调用明细 |

脚本从当前源码和 `apps/desktop/.nsh/rust` 复制构建输入。依照两个 Cargo 锁文件核对本地公开包的 SHA-256，构建使用独立 `CARGO_HOME` 和离线模式。`sandbox-exec` 限制子进程向临时工程外写入，并限制读取原用户目录，仅为指定工具链、CLI 和 NSH 运行时保留读取权限。构建时禁止出站 IP 连接，窗口测试时放行回环。缺少依赖或检查失败时停止。

每次窗口测试使用随机应用 ID、独立空 `HOME` 和 `TMPDIR`。[隔离检查](Isolation.tsx)在导入入口前核对开发模式、应用 ID 和 `process.dataDir`。测试数据目录必须是新建临时目录的直接子目录，且不存在或为空。临时应用清单将默认窗口改为最小尺寸，增加对测试数据目录的只读权限。[数据库检查](Database.ts)仅查看 `gateway` 的目录类型、`0700` 权限以及 `cursor-byok.db` 的文件类型和大小。NSH 在测试结束时回收本轮应用数据目录。

三项用例均在 820×558 点的英文 AppKit 后台窗口中运行，加载正式 `App.tsx`、Rust `cursor-server` 库和 SQLite 迁移。[构建脚本](native-build.mjs)只在原生扩展的临时副本中切换凭据后端。空库检查禁用凭据后端，后两项用独立的 `0700` 临时挂载存放合成测试值。全部用例均不访问系统钥匙串，不使用真实供应商授权。脚本在执行前用 `cargo tree --locked --offline` 检查依赖，由 NSH 按需构建宿主，结束后逐字节核对锁文件。

**取消和发送分两次运行，每次新开空库与模拟供应商。** [测试脚本](native.mjs)启动只监听 `127.0.0.1` 随机端口的[模拟供应商](supplier.mjs)，由 Rust 网关发送 HTTP 请求。

1. 从概览添加渠道，明确点击「获取模型」后查询 `GET /v1/models`。勾选并保存 `local-chat`，保留默认模型未设置的状态。
2. 从概览打开文本测试确认框，核对接收方和固定提示词说明。第一次取消，重新打开后确认发送。供应商收到一次 `POST /v1/chat/completions`，核对模型和固定提示词后以 SSE 返回 `ok` 和用量。
3. 打开「调用明细」，确认只有一条已完成的调用，接收方与模拟供应商一致。切换到用量页，核对输入 18 个 Token，其中缓存读取 4 个，输出 5 个，总计 23 个。关闭详情和主窗。

## 外观与导航

用开头的前两条命令分别复现浅色和深色检查。`nsh` 已在 `PATH` 中时，浅色也可运行 `make check-appkit`。每个主题的[窗口用例](Desktop.test.tsx)分别用简体中文、英语和巴西葡萄牙语运行。每种语言依次运行历史单价与四页主流程两组用例，各自使用独立的内存夹具，初始窗口为 820×558 点。每个主题的 `appkit.xml` 应有 **6 组用例**，无失败、错误或跳过。`--timeline` 单独运行十轮调用详情对话框检查，`--benchmark` 只测导航时延。

四页主流程通过设置页选择语言和主题，逐页核对主窗尺寸、页签名称和选中状态、页眉与状态栏布局及背景色、关键控件的可见性。四页都检查底栏书本按钮的本地化名称、可用状态及位置，确保按钮在底栏内且不与外观按钮重叠。

**截图清单**按语言和主题核对。文件名为 `<语言>-<视图>.png`，深色在扩展名前加 `-dark`。语言为 `zh-CN`、`en-US`、`pt-BR`。每个主题下，每种语言保存 9 张（`overview`、`calls`、`guide`、`models`、`model-limits`、`settings`、`global-pricing`、`model-test`、`attempt-limit`），每个主题 **27 张 PNG**，两种主题共 **54 张**。

用例检查 PNG 文件头，[运行脚本](run.mjs)核对目录中的完整 PNG 文件名清单及 `Calls.tsx` 的 `APPKIT_CALL_DIALOG` 打开与 `Esc` 关闭事件配对（浅色、深色各 6 对，`--timeline` 10 对）。

### 概览指标跳转与使用教程

1. 在概览页确认 Token 用量、缓存命中率和费用三张指标卡以及调用次数入口均可用且未被裁剪。点击费用卡进入调用明细，切换计入与未计入范围，清除指标与时间范围后返回概览。
2. 在调用明细页点击底栏书本按钮，核对教程标题、滚动区、第一步和关闭按钮均在窗口内且未被裁剪，保存 `guide` 截图后按 `Esc` 关闭教程。

### 模型上限、全局单价、启动与外部 API 卡片

1. 在模型页打开 `alpha` 的「上限」弹窗，输入 `131072` 和 `8192` 后保存 `model-limits` 截图并按 `Esc` 关闭。
2. 在系统设置页按需滚动检查「详细记录」、打开并取消「全局单价」弹窗（保存 `global-pricing` 截图）、只读核对「启动」单选项与说明，以及核对持久化 `/byok/v1/*` 外部 API 卡片状态可见。
3. 在模型页执行一次 `alpha` 合成连接测试，打开「详情」弹窗核对耗时、吞吐与尝试记录并保存 `model-test` 截图。
4. 在调用明细页检查精确调用 ID / 会话 ID 搜索提示字宽、用量明细、第二次尝试的输出上限（保存 `attempt-limit` 截图）和时间线展开与收起。

## 导航时延

`--benchmark` 使用一个 820×558 点的英文浅色窗口。等待首次概览加载，循环执行「调用明细 → 模型 → 设置 → 概览」。前两轮热身，后 20 轮采样，四页各 20 个样本。`navigation.json` 保存 CLI、应用版本、显示比例、原始样本和按页统计的 P50、P95、最大值。
