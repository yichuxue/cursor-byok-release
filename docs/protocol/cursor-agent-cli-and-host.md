# agent-cli / agent-host：三份 agent 运行时的发行形态与运行拓扑

本文只回答：命令行和 IDE 里那几份 agent 运行时**分别是什么、谁持有循环、进程与 socket 怎么分、和 local loop / 代理接管是什么关系**。

- loop 的取舍、拒绝条件、降级方向：见 [`cursor-agent-loop-routing.md`](cursor-agent-loop-routing.md)
- 推理链路的传输形态与帧：见 [`cursor-inference-service.md`](cursor-inference-service.md)

证据版本：

- Cursor `3.33.23`，commit `2e11a4762cfadb754c867325465bb36973a214ed`，build `2026-12-04T06:34:24Z`
  （`/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/build-info.json`）
- Grok CLI `grok 2.0.15 (f5c6f2a85b5a, public 1.0.106) [unified]`，可执行 `~/.grok/downloads/agent-host-2.0.15-macos-aarch64`
- JS 运行时 `@anysphere/agent-cli-runtime` `2026.12.10-878bda3`
  （入口 `~/Library/Application Support/Cursor/User/globalStorage/anysphere.cursor-agent-worker/agent-cli/.local/share/cursor-agent/versions/2026.12.10-878bda3/index.js`）

下文 `daemon.cjs` 指 app 内的 `.../cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs`，行号按 Cursor `3.33.23` 计；
`host-dist` 指 `~/.grok/runtime/<sha256>/host-dist/bin/xai-grok-agent-host.cjs`。

## 结论

1. **同一个 agent 内核，三种发行形态**：IDE 的进程外 daemon、JS 版 `agent-cli`、原生 `grok` CLI。
   三者共享 `~/.grok` 的登录、模型缓存、插件 / skills / memory，但**进程与 socket 分开**，会话库也分开。
2. **local loop 的宿主就是它们**：循环（turn router、工具执行、审批、checkpoint、会话 sqlite）都在 agent-host 进程里；
   本仓库的 Rust backend 只接管它发出的模型调用（`RunInferenceSSE` + `BidiAppend`）。
3. **两份 daemon 的 socket 不是同一个**：
   IDE → `~/.grok/agent-host-daemon/daemon.sock`；`grok` CLI → `~/.grok/agent-host/daemon.sock`（`grok agent-host run/status` 默认）或 `~/.grok/agent-host/daemon-<pid>.sock`（交互式 TUI 会话拉起的 per-PID daemon）。
   两者都跑 `turnRouteLoop`，都用 gate 名 `agent_host_local_loop`。
4. **CLI 与 `cursor-agent` 在这台机器上是同一个可执行文件**，不是“另一个 CLI”：
   `~/.local/bin/{agent,agent-host,cursor-agent,grok,gork}` 五个别名最终都指向 `~/.grok/downloads/agent-host-2.0.15-macos-aarch64`（`cursor-agent -> agent-host`，其余经 `~/.grok/bin/` 软链过去）。
HTTPS_PROXY=http://127.0.0.1:62458 \
HTTP_PROXY=http://127.0.0.1:62458 \
NODE_USE_ENV_PROXY=1 \
NODE_USE_SYSTEM_CA=1 \
grok -p "hi" --debug-file /tmp/grok-debug.log
## 1. 三份产物对照

| | IDE 的 agent-host daemon | JS `agent-cli` | 原生 `grok` CLI |
|---|---|---|---|
| 物理位置 | `~/.grok/agent-host-daemon/`（模块从 CDN 下发） | globalStorage 里 worker 扩展自装的 `agent-cli/` | `~/.grok/downloads/agent-host-2.0.15-macos-aarch64`（298MB Mach-O） |
| 入口 | 由 `cursor-agent-host` 扩展起，跑在 app 自带 `resources/helpers/node` | `.local/bin/cursor-agent` 包装脚本 → 自带 `node` 跑 `index.js` | `~/.grok/bin/grok` → 原生二进制，再加载 `~/.grok/runtime/<sha>/` |
| 进程形态 | 常驻 daemon（实测进程名 `grok-agents`，cwd 是 `daemon-cwd`） | 每工作区一个 `worker start`（`ps` 可同时看到多条） | TUI 会话 / `grok agent-host run` 前台 daemon |
| IPC | unix socket `daemon.sock`，承载 workbench 窗口的 turn（含 auth push） | `--worker-api-socket /var/folders/.../cursor-agent-worker-<id>.sock` | `--leader-socket`（默认 `~/.grok/leader.sock`）+ `agent-host/daemon.sock`（`run`）或 `daemon-<pid>.sock`（TUI） |
| 启动方 | IDE 窗口（可回退到进程内 `cursor-local-agent-runtime`） | 扩展 `anysphere.cursor-agent-worker` | 用户命令 / 终端 |
| 更新源 | `https://downloads.cursor.com/agent-host-harness/`（`build-info.json` 的 `agentHarnessCdnUrl`） | `cursor-agent update` / `agent-host-switch` | `grok update`（版本记在 `~/.grok/agent-host-version.json`，当前 `2.0.15`） |
| 状态共享 | `~/.grok/auth.json`、`config.toml`、`models_cache.json`、`skills/`、`bundled/`、`memory/` | 同左（JS CLI 也读 `~/.grok`） | 同左 |
| 会话库 | `~/.grok/agent-host-daemon/sessions/<uuid>/session.sqlite` | `worker-data/cursor-agent-worker-<id>/`；独立 CLI 另写 `~/.cursor/chats/<workspace_hash>/<chat_id>/` | `~/.grok/sessions`、`~/.grok/agent-host/sessions`、`~/.grok/agent-host/projects` |

三份都是同一 monorepo 的产物：`daemon.cjs` 里模块路径写的是 `../agent-host/dist/agentAdapter/routing/local-loop-turn-router.js`；
JS bundle 的构建日志路径是 `agent-cli-release-on-origin-v2`；原生 CLI 内嵌 `agent.v1` / `aiserver.v1` 的同一批 proto 名。

## 2. 加载链

```text
原生 grok（宿主壳，只做进程/终端/更新）
└── ~/.grok/runtime/<sha256>/                 355MB，SHA256SUMS 校验
    ├── node / deno                           运行时（compile cache 由 node-compile-cache 预热）
    ├── grok-host-server.node                 host addon
    ├── host-dist/bin/xai-grok-agent-host.cjs 27MB：agent 内核（路由 + 推理 + 工具 + 会话）
    └── cursor-worker/                        分块 bundle（`*.index.js`，与 worker 扩展自装目录同形）

IDE daemon（3.33）
├── app 内 daemon.cjs                         仍是可执行的兜底副本
└── ~/.grok/agent-host-daemon/
    ├── current                               文件内容 = 模块哈希（实测 725fddd6336fba00…）
    └── daemon.log                            "serving":"module" + "module_version" 前缀 = current 内容

JS agent-cli（worker 扩展）
└── globalStorage/.../agent-cli/.local/share/cursor-agent/versions/2026.12.10-878bda3/index.js
```

判据：`daemon.log` 里同时出现过 `module_version:"725fddd6336f"` 与 `module_version:"c46b8496a627"`，说明 harness 模块可以在不重启 IDE 的情况下换版本；
`current` 的内容与当时生效的 `module_version` 前缀一致。本仓库此前按 `3.30.14` 记的 `daemon.cjs` 行号属于 app 内副本。

## 3. 命令面对照

| 能力 | 原生 `grok` | JS `agent-cli`（`cursor-agent`） |
|---|---|---|
| 交互式 agent | `grok`（TUI，另有 `--minimal` / `--fullscreen`） | `agent` / `cursor-agent`（ink TUI） |
| headless | `-p` + `--output-format plain\|json\|streaming-json\|streaming-messages-json\|stream-json` | `-p` + `--output-format text\|json\|stream-json`（`--stream-partial-output`） |
| daemon | `agent-host run` / `agent-host status`（alias `ah`） | 无独立子命令：由扩展 / 模块起 |
| 会话 | `sessions`、`persist`、`-r`、`--fork-session`、`export` | `ls`、`resume`、`persist`、`create-chat` |
| 云端 | `cloud list\|get\|send\|transcript`、`worker`、`env`、`dashboard` | `cloud-list\|get\|status\|transcript`、`worker` |
| 生态 | `mcp`、`plugin`、`generate-rule`、`automations`、`memory`、`skills`（`bundled/`） | `mcp`、`plugin`、`generate-rule` |
| 账号 / 运维 | `login`、`logout`、`whoami`、`team`、`models`、`usage`、`update`、`about`、`doctor`、`trace`、`inspect`、`du` | `login`、`logout`、`status`、`team`、`models`、`update`、`about`、`bedrock` |

即：原生 CLI 是超集，JS 版是同一套命令在 node 上的子集。app 内的 `cursor` 脚本（`/Applications/Cursor.app/Contents/Resources/app/bin/cursor`）把 `cursor agent` 直接 `exec ~/.local/bin/cursor-agent "$@"`，
而后者软链到 `~/.grok/bin/agent-host` —— 所以“Cursor CLI”和“grok CLI”在这台机器上没有第二份实现。

## 4. local loop 在三种形态里的位置

`turnRouteLoop`（`daemon.cjs:16305`）把 `runtime` 翻译成 loop 名：`managed-local → "local_loop"`、`connect → "nal"`、`fail → 无 loop`。
gate 常量 `AGENT_HOST_LOCAL_LOOP_GATE = "agent_host_local_loop"`（`daemon.cjs:5951` 附近），读取点在 `daemon.cjs:5946`：
`runOptions.localLoopGateEnabled` 优先，否则 `capabilities.checkFeatureGate(...)`。埋点侧 `classifyBidiStreamLoop`（`daemon.cjs:12593`）
按服务名判定：`InferenceService/RunInference → "local_loop"`、`AgentService/Run → "nal"`。

JS 列的检索对象是 worker 扩展自装的 `.../versions/2026.12.10-878bda3/*.js`，计数按**文件**（`rg -l | wc -l`）。

| | IDE daemon | `grok` CLI（`host-dist`） | JS `agent-cli` |
|---|---|---|---|
| 路由代码 | 有（`turnRouteLoop` 等，见上） | 有：`AGENT_HOST_LOCAL_LOOP_GATE` 命中 6 行、`turnRouteLoop` 2 行、`classifyBidiStreamLoop` 4 行、`managed-local` 30 行 | **全目录无命中**：`turnRouteLoop` / `managed-local` / `AGENT_HOST_LOCAL_LOOP_GATE` 在全部 `*.js` 里均为 0 个文件 |
| 推理客户端 | `InferenceService` 在 `daemon.cjs` 内 | `InferenceService` 命中 20 行（`host-dist`） | 无 `InferenceService` / `RunInference` 字面；`BidiAppend` 2 个文件；`agent_host_local_loop` 2 个文件 |
| 是否需要在两条 loop 间选 | 需要（`nal` 是真实兜底） | 同一套 router，实测落到 `local_loop` | 未确认（见 §6） |
| 状态上报 | `daemon.json`（pid / cursorVersion / commit / buildDate） | `GetAgentHostDaemonInfoResponse`：`daemon_version`、`local_loop_enabled`、`listen_address`、`process_pid`、`running_session_count`、`build_identity`、`capabilities` | — |
| 相关 run 选项 | `local_loop_gate_enabled`、`private_inference_turned_off_model_ids` | 同名字段出现在原生二进制字符串表 | — |

CLI 侧的直接证据（本机日志，命中 `~/.grok/config.toml` 里的 `[model."gemini-3.8-flash-high"]`）：

```text
~/.grok/agent-host/daemon-logs/daemon-53094-330881c457cb2f03.log
  …client: Local loop agent events unbound by policy {"loop":"local_loop","requestId":…,"reason":"private inference: AdmitRun has no server stream for agent events; only usage is reported"}
  managed-local-mode-config: Local loop mode tool set {"loop":"local_loop","action":"userMessageAction","mode":"AGENT","modeConfigRows":5}
  …host:provider-runtime: Model call result rejected {"loop":"local_loop",…,"error":"RetriableError: Cannot connect to API: connect ECONNREFUSED 127.0.0.1:8045"}
```

（引文按行截断，省略了 JSON 里的其余字段。）

注意该次记录走的是 `config.toml` 的 **private inference 直连分支**（`http://127.0.0.1:8045/v1/models`、`route:"direct (loopback)"`），不经过官方云 `InferenceService`。
它直接证明：**终端 `grok` 会话的 turn 同样跑在 `local_loop` 上，用的还是 `managed-local` 的模式表（`modeConfigRows`）**；
与 IDE 的差别在于是否配了 `config.toml` 直连、“谁驱动”以及能否回落 `nal`。

## 5. 与代理接管 / BYOK 的关系

| 观察点 | 结论 |
|---|---|
| 端点 | 原生二进制含 `api2.cursor.sh`（命中 4 行）与 `CURSOR_API_ENDPOINT`（11 行）；JS CLI help 的 `--endpoint` 默认 `https://api2.cursor.sh` |
| 协议入口 | IDE 与 CLI 的 host 侧都有 `InferenceService`，所以白名单里的 `RunInferenceSSE` + `BidiAppend` 对两边都成立（前提是流量确实经代理） |
| 代理是否生效 | **已实测确认**：原生 Rust 壳识别 `HTTPS_PROXY`（`proxy_route: Proxied`）；拉起的 Node 子进程必须同时传入 `NODE_USE_ENV_PROXY=1` 与 `NODE_EXTRA_CA_CERTS=<ca.crt>` 才能走本地代理并信任自签 CA；还需 `GROK_HTTP_COMPATIBILITY=http1.1`（或 `config.toml` `[network] http_compatibility = "http1.1"`）才会从 HTTP/2 降级为 `http1_sse`（`RunInferenceSSE` + `BidiAppend`）。未登录 Cursor 时可通过 `CURSOR_AUTH_TOKEN` 注入本地伪 JWT；原生壳调 `AvailableModels` 与 `BootstrapStatsig` 走 Connect JSON（`Content-Type: application/json`） |
| 直连逃逸 | `~/.grok/config.toml` 含 `base_url` / `api_key` / `api_backend` / `model` / `context_window`；JS 版另有 `--base-url`、`CURSOR_LOCAL_AGENT_BASE_URL`、`CURSOR_LOCAL_AGENT_API_KEY` 与 `agent-cli-local`（`cursor-agent-local` / `agent-local`）；daemon 侧对应 `privateInference` 分支与 `private-inference-*` disposition |
| 接管边界 | 循环、工具执行、审批、checkpoint 均不在本仓库；本仓库只实现 local loop 的两条推理 RPC，`AgentService/Run*` 必须留在白名单外（见 `cursor-agent-loop-routing.md` §5） |

排查顺序建议：**先定位是哪份运行时**（socket / 日志路径）→ 再看是否配了直连（`config.toml`、`agent-cli-local`）→ 最后才抓包看 RPC。

## 6. 未确认

| 项 | 现状 | 需要什么证据 |
|---|---|---|
| 原生 `grok` 会话走官方云时是否也是 `RunInference*` | **已实测确认**：绕开 `config.toml` 直连并设 `GROK_HTTP_COMPATIBILITY=http1.1` 后，daemon 日志明确命中 `runtime:"managed-local"`、`loop:"local_loop"`、`transportMode:"http1_sse"`，完整走通本地 `RunInferenceSSE` + `BidiAppend` | 已验证 |
| `grok` 会话能否落到 `connect`（nal） | `host-dist` 里有 `connectDecision` / `alwaysConnectRouter`，实测日志只有 `local_loop` | 构造 `managed-local` 不可用或 gate 关闭的条件再观察 |
| 原生 CLI 的代理路由行为 | **已实测确认**：需同时设 `HTTPS_PROXY`、`HTTP_PROXY`、`NODE_USE_ENV_PROXY=1`、`NODE_EXTRA_CA_CERTS`、`GROK_HTTP_COMPATIBILITY=http1.1`（未真实登录时补 `CURSOR_AUTH_TOKEN`），已封装进 `apps/desktop/src/harness/grok_cli.rs` | 已验证 |
| JS `agent-cli` 的循环归属 | 全部 `*.js` 无 turn router 字面；`agent-host-switch` 会重定向 `agent` / `grok` / `cursor-agent` 三个 host 命令 | 跟一条 `cursor-agent` turn 的 socket / 日志归属 |

## 7. 验证方法

```sh
# 1) 三份运行时各自是谁（若 ~/.local/bin 不在 PATH，可直接用 ~/.local/bin/grok）
~/.local/bin/grok --version && ~/.local/bin/grok agent-host status
ls -l ~/.grok/bin ~/.local/bin | rg 'agent|grok'
cat ~/.grok/agent-host-daemon/daemon.json

# 2) 同一套路由（IDE 副本 / CLI host-dist）
A=/Applications/Cursor.app/Contents/Resources/app/extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin
rg -n 'function turnRouteLoop|AGENT_HOST_LOCAL_LOOP_GATE|classifyBidiStreamLoop' "$A/daemon.cjs"
for p in AGENT_HOST_LOCAL_LOOP_GATE turnRouteLoop classifyBidiStreamLoop managed-local InferenceService; do
  echo "$p: $(rg "$p" ~/.grok/runtime/*/host-dist/bin/xai-grok-agent-host.cjs | wc -l)"
done

# 3) 谁在跑、哪个 socket
lsof -U | rg 'agent-host(-daemon)?/daemon\.sock'
ps -Ao pid,command | rg 'grok-agents|cursor-agent .*worker start'

# 4) 终端会话是不是 local loop
rg 'local_loop' ~/.grok/agent-host/daemon-logs/*.log | head

# 5) 是否被直连绕过
rg -o '^\s*[A-Za-z0-9_.-]+\s*=' ~/.grok/config.toml | sort -u   # 只看键名，别打印值
```

## 8. 关联

- loop 的取舍与拒绝条件：[`cursor-agent-loop-routing.md`](cursor-agent-loop-routing.md)（该文行号按 `3.30.14`，3.33.23 的漂移见本文 §4）
- 推理链路形态：[`cursor-inference-service.md`](cursor-inference-service.md)
- 本仓库接管范围与不变量：`apps/desktop/docs/LOCAL_LOOP.md`、`AGENTS.md`
- 协议提取与抓包：`apps/desktop/docs/PROTOCOL_EXTRACTOR.md`、`apps/desktop/docs/CURSOR_CAPTURE.md`