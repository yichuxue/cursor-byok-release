# 移植记录：Cursor 接管（`local_app` → `harness`）

上游实现：`cursor-byok/server/src/local_app/`（1149 行，含 `ca/`，含单测）。
本移植：`apps/desktop/src/harness/`（2018 行，含单测）。

范围只有一件事：**让 Cursor 愿意走本地**——把它的网络栈指向本机代理、让它信任代理签发的证书、让它以为已登录。代理之后把请求改写给谁，是下一步（local loop 的服务端）的事。

## 目录映射

```text
cursor-byok/server/src/local_app/          apps/desktop/src/harness/
├── mod.rs             235 行  CursorHarness  ├── mod.rs             1844 行
├── proxy.rs           223 行  代理与路由      ├── proxy.rs           1294 行
├── settings.rs        111 行  settings.json  ├── settings.rs         466 行
├── account.rs         175 行  state.vscdb    ├── account.rs          303 行
├── process.rs          91 行  结束 Cursor    ├── process.rs          104 行
└── ca/                                    ├── ca.rs               323 行（目录收成单文件）
    ├── mod.rs         239 行  CA 生成与信任   ├── windows.rs          554 行（Win32 ROOT 枚举 + HKCU\Environment\Path + WinINET 代理）
    └── windows.rs      75 行  Win32 ROOT 枚举 ├── state.rs            351 行（新增：意图与端口持久化）
                                               ├── upstream_proxy.rs  1222 行（新增：非 Cursor 上游代理链式转发）
                                               ├── grok_cli.rs        1135 行（新增：原生 grok CLI 包装器）
                                               ├── daemon_patch.rs     995 行（新增：Agents Window `daemon.cjs` 尾部代理钩子与本地备份）
                                               └── daemon_proxy_hook.js 187 行（新增：注入 `daemon.cjs` 的独立 CJS 钩子模板）
```

行数为 `wc -l` 实测，两侧都含 `#[cfg(test)]`。nsh 侧新增 `state.rs`、`upstream_proxy.rs`、`grok_cli.rs`、操作串行化、后端热接线、代理生命周期、结构化路由与状态降级测试。

`request_uses_local_cursor_token` 现由 `backend/` 账号与兼容 stub 消费。`is_cursor_host` / `UPSTREAM_URL_HEADER` 由转发层读取：


```40:42:apps/desktop/src/harness/mod.rs
pub use self::account::{is_local_cursor_authorization, local_token};
pub use self::process::terminate_cursor as quit_cursor;
pub use self::proxy::{is_cursor_host, Routing as ProxyRouting, UPSTREAM_URL_HEADER};
```

本地路径白名单现在只有一个所有者：`backend::PROVIDED_PATHS`（31 条），`proxy.rs` 的 `is_local_path` 直接查它。上游 32 条，这里少一条，少的正是 `/agent.v1.AgentService/RunSSE`（差异 #24）。

这个列表与 `backend/mod.rs` 的路由表原先各写一份，靠人工对齐；现在白名单就是路由表本身：加了 handler 却忘了改写，请求永远到不了本地，测试 `a_configured_backend_routes_only_allowlisted_cursor_paths` 守住边界。

## 差异清单

每一行都是**刻意**的，不是没抄完。

| # | 主题 | 上游 | nsh 版 | 原因 |
|---|---|---|---|---|
| 1 | 后端未就绪时 | 一律把命中白名单的请求改写到 `127.0.0.1:<service_port>` | `Routing.backend == None` 时**原样转发**给 Cursor | 本仓库还没有本地服务；此时改写到空端口会让 Cursor 全面报错。接管可以先开，路由随后接 |
| 2 | Tab / FileSync 路由 | `is_local_path(path) \|\| (is_tab_path(path) && tab_mode != Direct)`，含 `set_tab_settings` | 不在白名单，也没有 `TabMode` | 那是独立的 tab 中转功能（16 条 `TAB_PATHS`），不属于“让 Cursor 走本地”。加它等于同时承诺实现 tab 服务 |
| 3 | 端口记忆 | 存 SQLite `network_ports`，启动读 `proxy_port` | 存 `~/.cursor-byok-next/harness.json`，重启**复用上次实际绑定的端口** | 本仓库还没有数据库。端口变了 Cursor 的 `http.proxy` 就失效，所以实际端口必须回写并复用 |
| 4 | 端口被占 | 回退随机端口，警告 | 同样回退，但把实际端口写回 `harness.json` | 见 #3；上游重启会退回“请求的端口”，nsh 重启会退回“上次真的跑通的端口” |
| 5 | `status()` 的自愈 | `if takeover_enabled && ca ready && backend_addr.is_some() { self.enable().await? }` —— 失败即返回错误 | 拆成 `restore()` + `report()`：自愈条件不再要求 `backend`，失败只 `warn` | UI 会轮询 `status()`。错误从只读接口冒出去会把“状态页刷新”变成“应用错误态”。恢复失败应该表现为 `degraded`，不是异常 |
| 6 | 自愈触发条件 | 必须有 `backend_addr` 才自愈 | 有 CA + 有意愿就自愈 | 配合 #1：代理先跑起来接管流量，后端后接 |
| 7 | 状态结构 | `CursorHarnessStatus` 含 `configured_models` / `enabled_models` | `HarnessStatus` 去掉模型计数，加 `proxy_port` | 模型计数依赖 `Store`，本步没有。`proxy_port` 是端口回退后 UI 必须能看到的 |
| 8 | 启停入口 | HTTP `PUT /__byok-api__/api/harness/cursor/enabled` + `SetEnabled { enabled }` | `#[class] Harness` 的 `setEnabled(enabled)` / `status()` / `initializeCa()` | 这个仓库没有 axum 管理面；nsh 的类型边界是 `#[class]` |
| 9 | 回滚语义 | `start` 后写端口失败 → `stop()`；写设置失败 → `stop()` | 写设置失败会尝试清除完整托管设置；端口保存失败先清设置再停代理 | 停用不变量同样适用于失败回滚，不能把 Cursor 留在死端口 |
| 10 | 锁 | 全程持有 `proxy` 锁；`apply_cursor_configuration` 是同步函数，不需要 await | `operation` 串行化 enable/disable/restore/后端接线；`proxy` 锁只在需要时持有 | `apply()` 要 await 账号注入；仅有 `proxy` 锁无法阻止启停在释放锁后交错 |
| 11 | 账号注入的串行化 | 每次 `enable` 直接写 | `operation` 串行化；仅后端就绪时注入，显式 `.busy_timeout(5s)` | 后端未就绪时请求直通官方，不能注入会被直接转发的伪 token |
| 12 | 代理 URL 解析 | `reqwest::Url` | 自带 `loopback_host()`（约 10 行） | 只用来判断“是不是 loopback”，不值得为此引入 `reqwest`（它在本仓库会额外拉 native-tls） |
| 13 | 残留清理入口 | `clear_stale()` 单独一个方法 | `clear_proxy_settings` 一个方法同时承担停用清理与残留清理（语义都是"只在完整托管签名匹配时才删"） | 两者判定条件完全相同，只是调用时机不同；保留两个名字会让读者以为规则不同 |
| 13b | 设置状态查询 | `Result<Option<bool>>`（`None` = 没给 URL，`Some(bool)` = 是否匹配） | `Result<ManagedSettings>`（`NotConfigured` / `Missing` / `Applied`） | `Option<bool>` 在 `report()` 的匹配里要写成 `Ok(None \| Some(false))` 这种嵌套字面量，且 `is_applied` 无处安放；具名枚举让"未配置"和"未生效"显式分开 |
| 14 | `terminate_cursor` | `Result<()>` | `Result<bool>`（Cursor 是否在运行） | 调用方据此决定日志措辞；也让“没装 Cursor”不被当成失败 |
| 15 | 意图持久化 | SQLite 键 `cursor_takeover_enabled` | `harness.json` 的 `{ enabled, proxyPort }` | 同上，本仓库还没有数据库；文件损坏/缺失一律读成“关”，绝不凭读不懂的文件接管 |
| 16 | 数据目录 | `~/.cursor-byok-v3`（CA 在 `ca/`） | `~/.cursor-byok-next`（CA 在 `ca/`） | 两个客户端要能并存，证书也不能互相覆盖 |
| 17 | Linux 锚文件名 | `cursor-byok-local-ca.crt` | `cursor-byok-next-local-ca.crt` | 同上 |
| 18 | 桩数据 | 无 | 测试全部指向临时目录（`SettingsStore::at` / `AccountStore::at` / `CaManager::at` / `HarnessStateStore::at`） | 单测绝不读真实 `~/Library/Application Support/Cursor` |
| 19 | 后端热接线 | 启动时复制 `backend_addr`，之后不可变 | `Routing` 持有共享 loopback 地址；`setBackendAddr` 更新已运行代理并注入账号 | 接管可以先启动，local loop 后启动；不应靠重启代理切换路由 |
| 20 | 代理任务回收 | 停止超时后丢弃 `JoinHandle` | 超时后 `abort` 并等待；`Drop` 也取消任务 | 丢弃句柄不取消 Tokio 任务，会遗留监听端口 |
| 21 | 本地 token 判定 | 比较完整序列化 token | 验证 JWT `alg=HS256`、本地 `sub` 与 marker 段 | 不依赖 JSON 字段顺序，payload 演进仍识别旧本地账号 |
| 22 | 停用 / 残留清理 | 完整通用签名 + 任意 loopback 地址即可删除 | 只清理完整匹配本 harness 代理 URL 的 5 个键 | 不删除用户后来改回的代理，也不清理其他本地工具 |
| 23 | 路由改写失败 | URI 构造失败则静默发往上游 | 返回 502，不向上游旁路 | 命中本地白名单后必须失败关闭 |
| 24 | `AgentService/Run*` | `RunSSE` 在白名单，且有本地 handler（配 `RunEngine`） | 白名单不含 `Run` / `RunSSE` / `RunPoll`，一律直通官方 | 这三条只服务 backend loop；本仓库不做 engine，而白名单命中后没有 handler 就是 502。local loop 会拒绝一部分 turn（模式、action、harness 覆盖、tool restriction），这些 turn 必须还能打到官方。见 [`docs/protocol/cursor-agent-loop-routing.md`](../../../docs/protocol/cursor-agent-loop-routing.md) |
| 25 | native 实例所有权 | 服务端拥有长生命周期 harness | `App.tsx` 模块级单例持有 `Harness` / `Plugins` / `Calls`，不在 `mount` 回调内临时构造 | NSH 的 JS 对象被 GC 时会 drop 其 Rust 实例。临时 `new Harness()` 在 `status()` 返回后触发 `ProxyRuntime::drop`，代理被 abort，但 TSX 镜像仍显示已接管，Cursor 对已配置端口反复 `ECONNREFUSED`。应用级所有者必须与 socket 生命周期一致 |
| 26 | 代理启动返回值 | 上游返回 `{ url, port }` 对象 | `ProxyRuntime::start` 返回 `StartedProxy { url, port }` | 具名结构让调用方读字段而不是解构元组；端口只存一份，`url`/`port` 不再各自缓存 |
| 27 | 白名单与路由表 | 两份列表分别维护 | 共用 `backend::PROVIDED_PATHS` | 两份列表漂移时页面“能开”但请求直通官方，是无声错误；抽成一个 `const` 后编译器负责两边一致 |
| 28 | 阻塞调用的执行域 | `apply_cursor_configuration` 等同步函数直接在 async 入口调用 | CA 检查/加载、`settings.json` 读改写、`harness.json` 保存一律经 `harness::blocking` 走 `spawn_blocking`（无 runtime 时退化为直调） | macOS 的 CA 检查会起 `security` 子进程，配置读写是 JSONC 读改写再 rename；它们都在 `operation` 串行区内，留在 worker 上会饿死其他任务。`operation` 仍是唯一的串行点，不变量顺序不变 |
| 29 | 启停参数 | `SetEnabled { enabled }`（HTTP DTO） | native 边界仍是 `setEnabled(enabled: boolean)`，核心是 `set_takeover(TakeoverIntent)` | 前端开关就该是布尔，但核心状态机不该收裸 bool；`From<bool>` 是唯一的翻译点 |
| 30 | 首选端口的表示 | 整数端口，`0` 表示让系统分配 | `PortChoice::{Unset, OsAssigned, Fixed(NonZeroU16)}` | `Fixed(0)` 与 `OsAssigned` 原本是两个可构造但不相等的状态，落到文件后读回来会变成另一个；`NonZeroU16` 让零只可能是 `OsAssigned`。边界仍是 `Option<u16>` |
| 31 | 读不出来的意图 / 外观 | 直接回默认值 | 仍是默认值，但拒绝文件与解析失败会带路径 `warn` | 缺文件是首次运行，静默；权限、I/O、JSON 损坏是故障，静默重置会让用户无法诊断 |
| 32 | Agents Window（Glass / `grok-agents`）接管 | 无（上游只写 `settings.json`） | 新增 `daemon_patch.rs` + `daemon_proxy_hook.js`，作为**独立开关与状态**（`HarnessState.agentsWindow`，对齐 `grokk`），与主 Cursor IDE 接管（`settings.json`/代理/账号）彻底解耦，不再因目标文件不可写或未打补丁导致主接管降级。启用时校验 CA 为 `Ready` 后在 `extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs` 尾部 `void runDaemonProcess(process.argv.slice(2))` 前插入带起止标记的独立 CJS 钩子（不碰 `workbench.*.js`、不写 `turn-route` 守卫、不往 Cursor 主进程灌任何代理 env）。写入前将去掉托管块的干净内容备份到 `<data_dir>/daemon-patch/`，并记录 SHA-256 元数据。**写入策略**：先尝试直接原子替换（`write_if_unchanged`）；若命中 `PermissionDenied`，将待写入内容与带 SHA-256 复核的原子替换脚本暂存到 `<data_dir>/daemon-patch/`（POSIX `apply.sh`/`restore.sh`、Windows `apply.ps1`/`restore.ps1`）。在 **macOS** 上由于系统 TCC「App 管理」会同时拦截 `Terminal.app` 与 `sudo`，脚本遇到当前用户所有目录不可写时会直接报错提示授权（不再误弹 `sudo` 密码），UI 以「打开 App 管理设置」为主操作并配「重试应用 / 重试还原」与「复制命令」；在 **Windows / Linux** 上 UI 提供原生提权执行（UAC `RunAs` / `pkexec`）与「复制命令」。刷新检测到目标已达预期后自动更新指纹缓存并清理暂存脚本。还原时同样仅在备份哈希匹配时用备份，否则只剥离托管块，绝不覆写新版更新；即使 CA 后续失效也允许独立还原。运行时读 `harness.json`：`enabled:false` 或缺文件直接 no-op；主接管开启时注入代理 env、更新 Node 24 默认 CA 与 `globalAgent.proxyEnv`、合并写入 `AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV`（由 `keepDaemonEnvOutOfShells` 从 Agent shell 剔除）、补齐 `--http-compatibility http1.1` | 不改 `~/.grok/agent-host-daemon/versions/<gen>/agent-harness.cjs` 是因为 `HarnessLoader.loadFrom` 会校验 `manifest.sig`（Ed25519）与双层 SHA-256；不 prepend 到 `daemon.cjs` 头部是因为 detached 启动时 `applyEnvironmentFile` 会清空重建 `process.env`。macOS 13–15 下无论 `osascript` 还是未授权 `Terminal.app` 中的 `sudo` 都无法绕过 TCC App Management，因此 macOS 必须引导至系统「App 管理」授权后直写（或复制到已授权终端执行），同时 Windows/Linux 保留原生 UAC/`pkexec` 提权执行 |
| 33 | 结束 Cursor 的时机与范围 | 仅当 `settings.json` 尚未生效时 `pkill Cursor` | 与上游一致：仅在 enable 新建代理或 `settings.json` 尚未生效时结束 `Cursor`（加速重载设置）；disable 与 `status()` 不结束任何进程，也不再批量终止 `grok-agents` 后台进程（无法确认其归属实例与是否有在途任务；如需立即生效可重启 Cursor）。测试 `HarnessPaths.live_cursor_session = false`，不碰真实会话 | 避免误杀其他安装实例或正在执行的 Agent 任务；跨实例清理全过程持有 `takeover.lock` 租约，消除检查与清理之间的竞态 |
| 34 | 原生 `grok` CLI 接管（`grokk`） | 无 | 新增 `grok_cli.rs`：全平台统一在 `~/.cursor-byok-next/cli/bin/` 安装独立启动器 `grokk`（不修改/劫持原版 `grok`）。macOS/Linux 写可执行脚本 `grokk` 并在 `~/.zshrc`/`~/.bashrc` 按托管起止签名写入/移除 `PATH` 块；Windows 写 `grokk.cmd`（纯 `setlocal` + `findstr`，CMD 与 PowerShell 通用、不受 `ExecutionPolicy` 限制）及 `grokk`（Git Bash），并经 `windows.rs` 在 `HKCU\Environment\Path`（`REG_EXPAND_SZ`）注册/移除目录并广播 `WM_SETTINGCHANGE`。启动器运行时动态读取 `harness.json` 端口，仅为本次 `grok` 子进程覆写大小写 `HTTPS_PROXY`/`https_proxy`/`HTTP_PROXY`/`http_proxy` 与清洗后的 `NO_PROXY`/`no_proxy`，清除 `ALL_PROXY`/`all_proxy`，并注入 `NODE_USE_ENV_PROXY=1`/`NODE_USE_SYSTEM_CA=1`/`NODE_EXTRA_CA_CERTS`/`GROK_HTTP_COMPATIBILITY=http1.1`（未设真实凭据时补 `CURSOR_AUTH_TOKEN`）。同时 `backend/catalog.rs`（`AvailableModels`）与 `backend/analytics.rs`（`BootstrapStatsig`）按请求 `Content-Type` 兼容 Connect JSON | 原生 `grok` CLI 不读 `settings.json`、自带 Node 需显式 `NODE_USE_ENV_PROXY=1` 与 `NODE_EXTRA_CA_CERTS` 才能走代理并信任本机 CA、需 `GROK_HTTP_COMPATIBILITY=http1.1` 才会落到 `RunInferenceSSE` + `BidiAppend`，且原生 Rust 壳对 `AvailableModels`/`BootstrapStatsig` 发 Connect JSON。独立 `grokk` 命令可同时兼容 CMD / PowerShell / Git Bash / zsh / bash，且不污染全局 Node 进程与原版 `grok` |
| 35 | `http.noProxy` 保留与停用还原 | 启用时直接删除 `http.noProxy`，停用不还原 | 启用时在 `settings.rs` 保留用户的非 Cursor `http.noProxy` 条目（剔除 `*`、`*.cursor.sh`、`.sh` 等旁路项，兼容字符串与数组）并补全 `["localhost", "127.0.0.1", "::1"]`；首次写入前的原值与写入结果备份到 `harness.json`（`savedNoProxy`），停用或残留清理时仅当 `http.noProxy` 未被用户改写时原样还原，若期间被用户编辑则保留用户新值 | 直接删除 `http.noProxy` 会让回环与企业内网请求经过本地代理，且停用后永久丢失用户原配置；备份加变更比对既防止 `*.cursor.sh` 逃逸，又在停用后无损恢复 |
| 36 | 非 Cursor 流量上游代理链式转发与超时 | `hudsucker` 默认直连且无建连超时 | 新增 `upstream_proxy.rs` 并在 `proxy.rs` 的 `CursorRelay::handle_request` 接管非 `*.cursor.sh` 的 `CONNECT` 与明文 HTTP 转发：读取进程环境并回退系统代理（macOS `scutil --proxy`、Windows WinINET `Internet Settings`），自动屏蔽本应用自身回环端口防自环；按原 `NO_PROXY` / CIDR / 回环规则决定直连或链式走上游 HTTP / SOCKS5（含认证）代理，强制 15s 建连超时，失败直接返回 502/504 而非静默 200 | Cursor / `grokk` 经本地代理访问外部域名（如 GitHub、npm、`api.x.ai`）时，在用户原本依赖 Clash / 企业代理的环境下直连会超时失败；上游链式转发+超时保证外部流量行为与接管前一致 |
| 37 | 降级与停用 | 无独立的后台文件状态 | `src/screens/Takeover.tsx` 用 `proxyUrl` 判断本实例是否在监听，`integration` 表示健康度；降级或 CA 失效不阻止关闭，代理已停但仍异常时可重试清理 | 文件恢复不影响已启动的后台进程。确认框提示先完成任务，切换后重启 Cursor；如旧后台服务仍在运行，需另外重启该服务 |
| 38 | 后端接线失败 | 地址启动时固定 | `harness/mod.rs` 在运行中完成准备工作后才发布新地址；`src/lib.rs` 对正在运行但接线失败的状态返回 `degraded` | 避免失败地址被视为已接线，保留上一次成功的路由，同地址可以重试 |

### 顺带修掉的上游隐患

- **`status()` 是自愈入口，同时是轮询接口**：见 #5，nsh 把它拆开。
- **`enable()` 里的失败路径没有覆盖 `harness.json`**：`{ enabled }` 先作为用户意图持久化，修改 Cursor 后保存实际端口；任一步失败都按真实文件状态报告 `degraded`，不伪报运行成功。

## 必须保持的语义（两侧一致）

| 不变量 | 上游 | nsh 版 |
|---|---|---|
| 启用前 CA 必须 `Ready`，否则**不写任何 Cursor 文件** | `mod.rs:172-177` | `mod.rs:253-258`（有单测 `enabling_without_a_trusted_ca_fails_before_touching_cursor`） |
| 停用顺序：先清 `settings.json`，再停代理 | `mod.rs:225-229` | disable：先清 `settings.json` 并还原 `savedNoProxy`，再停代理并释放接管锁 |
| 写设置前先落意图，`enable` 幂等 | `mod.rs:155-164` | `mod.rs` 写入意图后调用 `enable`，代理已运行时幂等应用 |
| 结束 Cursor 失败不阻断接管 | `mod.rs:190-196` | `quit_cursor_if_running`：结束 Cursor 失败只 `warn` |
| 零进程 / 全局环境污染 | — | 不向系统全局会话或 Cursor 主进程注入任何代理环境变量 |
| 跨实例互斥：取得机器级 `takeover.lock` 租约且确认 `settings.json` 中没有另一存活托管代理后，才允许 `terminate_cursor()` 或改写 `settings.json`；并发实例的 `restore()` / `cleanup_stale_settings()` / `disable()` 绝不抢占或误清活跃代理 | — | `harness/mod.rs` + `harness/settings.rs`（`active_managed_proxy_url`） + `storage/lock.rs` |
| 清理残留只认“完整托管签名 + loopback + 本 harness URL”，绝不删用户/企业代理 | `settings.rs:96-111` | `settings.rs` 的 `clear_proxy_settings` |
| 已有真实登录不覆盖；只修“本来就是本地 token”的会员缓存 | `account.rs:56-65` | `account.rs:72-81` |
| 设置文件读 JSONC、写原子替换（temp + rename） | `settings.rs:36-60` | `settings.rs:111-137` |
| 只 MITM `*.cursor.sh`，其余主机纯隧道 | `proxy.rs:132-155` | `proxy.rs:159-181` |
| 改写的上游 URL 要能被下游校验（`x-server-upstream-url`） | `proxy.rs:117-120` | `proxy.rs:118-127` |
| 白名单只列有本地 handler 的路径；命中后无 handler 就失败关闭，不向上游旁路 | `is_local_path` + `fallback`（`handlers.rs:167` 是显式列出） | `is_local_path`（差异 #24 去掉了 `RunSSE`） |

## 三个前置条件与状态矩阵

```text
             proxy 未运行        proxy 运行
settings 未匹配  Disabled          Degraded   ← 跑着但 Cursor 没吃配置
settings 匹配    Degraded          Enabled    ← 残留设置 / 端口不符
```

| 条件 | 谁负责 | 缺了的表现 |
|---|---|---|
| Cursor 指向本机代理 | `settings.rs` | Cursor 直连 `api2.cursor.sh`，接管完全不可见 |
| Cursor 信任站点证书 | `ca.rs` + `proxy.rs` | 所有 `*.cursor.sh` TLS 失败，Cursor 表现为离线 |
| Cursor 认为已登录 | `account.rs` | 登录与额度 UI 失效，进不了 Agent 面板 |

`process.rs` 是加速器：改完设置不重启 Cursor 也会在下次启动生效。

### 2026-11-23：假接管与持续重连排查

真实运行中，`~/.cursor-byok-next/harness.json` 为启用且 CA 已信任，`settings.json` 指向 `127.0.0.1:53922`，但 Cursor 对该端口持续报 `ECONNREFUSED`。临时生命周期探针确认代理已完整执行 `ProxyRuntime::start`，随后 `ProxyRuntime::drop` 又将其取消。入口在 `mount` 回调内构造 `Harness`，NSH 回收对应 JS 对象时也回收 Rust 所有者；TSX 的状态镜像却不会因此失效，所以出现“已接管”的假象。模块级单例修复后，同一端口保持监听，账号、Statsig、模型目录等 Cursor RPC 已进入本地 backend。

验证边界：已验证真实 Cursor 的连接恢复和本地 RPC 路由；完整 BYOK 生成轮次仍需在 Cursor 中发送消息后验收。

## Cursor 侧文件落点（对照）

| 目标 | 上游 | nsh 版 |
|---|---|---|
| `settings.json` | `~/Library/Application Support/Cursor/User/settings.json`（同） | 同 |
| `state.vscdb` | `…/User/globalStorage/state.vscdb`（同） | 同 |
| CA 证书/私钥 | `~/.cursor-byok-v3/ca/{ca.crt,ca.key}` | `~/.cursor-byok-next/ca/{ca.crt,ca.key}` |
| 意图与端口 | SQLite `cursor_takeover_enabled` + `network_ports` | `~/.cursor-byok-next/harness.json` |

写入的 5 个托管键两侧完全一致，并对 `http.noProxy` 做清洗、补全回环排除与备份还原（见差异 #35）：

```text
http.proxy                            = http://127.0.0.1:<port>
http.proxyKerberosServicePrincipal    = 同上
http.proxySupport                     = "on"
cursor.general.disableHttp2           = true
http.experimental.systemCertificatesV2 = true
http.noProxy                          = [用户非 Cursor 排除项..., "localhost", "127.0.0.1", "::1"]
```

## 对 TSX 的边界

```ts
new Harness()                               // 读 harness.json，恢复端口与开关
await harness.status()                      // HarnessState，见下
await harness.setEnabled(enabled)           // 切主接管；CA 未信任时抛错且不动 Cursor
await harness.setAgentsWindowEnabled(en)    // 独立启停 Agents Window 钩子（权限受限时暂存脚本）
await harness.runAgentsWindowCommand()      // 调起终端/系统提权执行暂存脚本
await harness.openAppManagementSettings()   // macOS 打开「隐私与安全性 → App 管理」
await harness.initializeCa()                // 生成缺失的 CA（阻塞工作，跑在 blocking 线程）
await harness.setBackendAddr("127.0.0.1:3000") // local loop 监听后接线，可晚于启用
await harness.cleanupStaleSettings()        // 清崩溃残留，返回是否清掉了
await Harness.quitCursor()                  // 结束 Cursor，返回它是否在运行
```

```ts
type CaState = "missing" | "untrusted" | "ready" | "invalid";
type IntegrationState = "disabled" | "enabled" | "degraded";
interface HarnessState {
  platform: string;
  ca: CaState;
  integration: IntegrationState;
  settingsApplied: boolean;
  proxyUrl?: string | null;      // 仅在运行时存在
  proxyPort?: number | null;
  caInstallCommand?: string | null;  // sudo 命令，只展示不执行
}
```

类型由 Rust 生成（`.nsh/types/cursor-byok-next/native.d.ts`），Rust 侧的 `CaState` / `IntegrationState` 分别镜像 `harness::CaState` / `harness::IntegrationState`，映射在 `src/lib.rs` 的 `From` 实现里——只此一处翻译。

## 验证

```sh
cargo check --all-targets   # crate + TSX 类型检查
cargo test                  # 27 passed
cargo clippy --all-targets -- -D warnings
nsh check                   # crate + TSX 类型检查
nsh test                    # 28 passed（含 App.test.tsx）
```

覆盖到的行为（每条一个测试）：

| 测试 | 固定的是 |
|---|---|
| `generates_once_then_loads_the_same_issuer` | CA 生成幂等 |
| `a_key_that_does_not_match_the_certificate_is_invalid` | 密钥与证书不匹配 → `Invalid` |
| `writes_every_managed_key_sanitizes_no_proxy_and_restores_on_clear` | #35：5 键写全 + 保留非 Cursor `http.noProxy` 并补回环排除 + 停用原样还原 |
| `clearing_restores_absent_no_proxy_and_preserves_user_edits` | #35：原本缺失的 `http.noProxy` 停用后移除；用户期间手动修改的 `http.noProxy` 不被覆盖 |
| `parses_upstream_proxy_urls_and_rejects_self_loop` / `routes_according_to_no_proxy_cidr_and_loopback` / `parses_macos_scutil_proxy_and_windows_internet_settings` / `dials_http_connect_proxy_with_auth_and_preserves_trailing_bytes` / `dials_socks5_proxy_with_userpass_auth` / `non_cursor_connect_chains_through_upstream_http_proxy_and_reports_502_on_failure` | #36：上游代理发现（env + macOS/Windows 系统代理 + 防自环）、`NO_PROXY`/CIDR 路由、HTTP `CONNECT` / SOCKS5 认证握手与非 Cursor 隧道端到端链式转发及 502 失败回传 |
| `stale_cleanup_only_removes_a_loopback_managed_proxy` | 企业代理与残缺签名都不动 |
| `injects_the_local_account_and_repairs_its_membership` | 本地账号注入 + 会员字段自愈 |
| `leaves_a_real_signed_in_account_alone` | 真实登录不覆盖 |
| `recognises_only_the_injected_cursor_token` | token 判定边界 |
| `a_missing_file_reads_as_off` / `a_saved_state_reads_back` / `a_corrupt_file_reads_as_off` | 意图持久化与降级 |
| `every_constructible_port_choice_round_trips_through_the_file` | #30：每个可构造的端口选择经过文件往返后仍是自身 |
| `zero_is_only_ever_the_os_assigned_choice` | #30：边界 `0` 只映射到 `OsAssigned` |
| `a_boundary_switch_maps_to_an_intent` | #29：布尔开关与 `TakeoverIntent` 的双向映射 |
| `only_cursor_hosts_are_cursor_hosts` | 域名判定（含大小写与尾点） |
| `a_backendless_takeover_routes_nothing` | #1：无后端不改写 |
| `backend_loop_rpcs_stay_with_cursor_upstream` | #24：`AgentService/Run*` 不接管 |
| `the_local_loop_pair_is_routed_locally` | local loop 的读/写两条命中白名单 |
| `a_configured_backend_routes_only_allowlisted_cursor_paths` | 白名单边界 |
| `starting_twice_returns_the_same_port_and_stopping_clears_it` | 代理启停幂等 |
| `a_taken_port_falls_back_to_a_free_one` | 端口被占回退 |
| `status_reports_disabled_before_anything_is_enabled` | 初始状态矩阵 |
| `enabling_without_a_trusted_ca_fails_before_touching_cursor` | 第一道门 |
| `disable_clears_settings_and_persists_the_intent` | 停用顺序 |
| `stale_cleanup_reports_whether_it_removed_anything` | #13 |
| `a_backend_arriving_after_start_updates_the_shared_route` | 已运行代理读取新后端 |
| `a_non_loopback_backend_is_not_used` | 后端只允许 loopback |
| `dropping_releases_the_listening_port` | 代理任务回收后端口可复绑 |
| `recognises_a_local_token_with_changed_payload` | token 识别不依赖序列化 |
| `a_stale_proxy_settings_file_is_degraded` / `unreadable_settings_still_return_a_degraded_status` | 状态矩阵与只读降级 |
| `sanitizes_no_proxy_entries_preserving_user_rules_and_loopback` / `posix_no_proxy_snippet_matches_rust_sanitizer_in_sh_and_zsh` | #35：`NO_PROXY` 清洗与 `sh`/`zsh` 启动脚本执行验证 |
| `decodes_windows_registry_utf16_strings` / `adds_and_removes_windows_path_entries_case_insensitively` | #34：Windows UTF-16 注册表字符串解码与 `HKCU\Environment\Path` 增删 |
| `patches_idempotently_saves_verified_backup_and_restores_bit_for_bit` / `strip_finds_marker_even_when_large_content_was_appended_past_fast_tail` / `strip_never_overwrites_a_newer_clean_cursor_update_with_an_old_backup` / `permission_denied_stages_verified_posix_apply_and_restore_scripts` / `patched_daemon_runtime_injects_proxy_when_enabled_and_is_noop_when_disabled` | #32：`daemon.cjs` 备份+哈希校验还原、全文件扫描剥离、不覆写新版更新、权限受限暂存脚本（含并发改动中止与自动清理）及 Node 运行时实测 |
| `main_takeover_never_touches_daemon_cjs_or_degrades_on_it` / `independent_agents_window_switch_respects_ca_and_decouples_from_main_takeover` / `agents_window_permission_denied_stages_command_without_degrading_main_takeover` / `status_and_backend_attach_do_not_write_files_after_ca_becomes_invalid` / `commit_rollback_clears_settings_and_stops_proxy_when_intent_save_fails` | #32/#33：主接管与 Agents Window 彻底解耦、独立开关遵守 CA 门禁与失效后可还原、权限受限暂存脚本不降级主接管、提交失败回滚 |
| `refresh_then_strip_preserves_external_edits_outside_the_block` / `conditional_write_rejects_same_length_edits_and_deleted_targets` | #32：外部修改后刷新再恢复；同长度冲突、目标删除与临时文件清理 |
| `failed_attach_does_not_publish_the_address_or_skip_the_next_attempt` / `App.test.tsx` 的降级、CA 失效与重试清理用例 | #37/#38：接线失败不提交地址，重复调用能重试；开关及清理操作均可停用 |

**未做的验证**：没有在真机 Cursor 上跑通完整接管（需要 sudo 信任 CA、会结束 Cursor 进程）。这一步的验收是单测与类型检查，端到端留给接管页一起做。

## 后续

1. **接管页 UI**：`src/ui/` 基础层 + `src/screens/Cursor.tsx`，按 `ca → 复制安装命令 → 初始化 → 启用 → 状态回读` 的顺序；`caInstallCommand` 只复制不执行。
2. **备份与还原**：两侧目前都直接改用户的 `settings.json` 与 `state.vscdb`。要支持多机/多账号，应在首次写入前把原始键值存到 `harness.json` 同级，`disable()` 时还原而不是删除。
3. **后端接线**：`harness.setBackendAddr("127.0.0.1:<port>")` 已接入类型边界；local loop 服务端进仓库后调用它，已运行的代理会立即更新白名单路由并补齐本地账号。
4. **tab 中转**：需要时再加 `TabMode` 与 `TAB_PATHS`（差异 #2），届时要同时实现 tab 服务。