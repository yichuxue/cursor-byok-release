# 移植与适配记录：联网工具（`WebSearch` / `WebFetch`）

参照实现：
- `CCursor/Cursor++/src/server/handlers/agent/web.ts`、`toolRuntime.ts`、`config/searchConfigStore.ts`、`ui/components/search-section.tsx`
- 本机 Cursor `3.33.23`（`daemon.cjs`：`createWebSearchTool` / `createWebFetchTool` / `createProviderWebSearchService`）

本实现位于：
- 后端：`apps/desktop/src/backend/web_tools/{mod,config,search,grok,fetch,html,model_search,tests}.rs`
- 模型与协议适配：`apps/desktop/src/model/inference.rs`（`NativeWebSearch`）、`apps/desktop/src/provider.rs`（`ModelEvent::Citation`）、`apps/desktop/src/providers/adapters/{responses,anthropic,chat}.rs`
- 路由与边界：`apps/desktop/src/backend/mod.rs`、`apps/desktop/src/lib.rs`（`WebTools` class）
- 设置界面与文案：`apps/desktop/src/screens/{WebToolsSettings,SystemSettings,Cursor}.tsx`、`apps/desktop/App.tsx`、`apps/desktop/locales/{zh-CN,en-US}.yml`

## 目录与职责映射

```text
CCursor (AgentService/RunSSE 自跑循环)       cursor-byok-next (Local Loop + MITM)
─────────────────────────────────────────     ─────────────────────────────────────
web.ts::performWebSearch                      backend/web_tools/search.rs::execute_search
  ├── duckduckgo / exa / tavily / brave         ├── duckduckgo / andi / exa / tavily / brave / jina / firecrawl
  └── parallel + host/path 去重                 ├── grok（grok.rs：xAI Responses web_search/x_search + 兼容 Chat）
                                                ├── byok-model（model_search.rs，路径 1）
                                                └── parallel + host/path 去重 + DDG 自动兜底
web.ts::performWebFetch                       backend/web_tools/fetch.rs::execute_fetch
  ├── isValidUrl（禁 localhost/RFC1918）        ├── validate_public_url（初访与每跳 3xx 校验）
  ├── fetchBuiltin（supermarkdown）             ├── fetch_builtin（纯 Rust html_to_markdown，无原生二进制依赖）
  ├── fetchJina / fetchFirecrawl                ├── fetch_andi / fetch_jina / fetch_firecrawl
  └── 5 分钟内存缓存                             └── 5 分钟有界 TTL 缓存（最多 128 项）
searchConfigStore.ts (~/.ccursor/web-tools.json)  config.rs (~/.cursor-byok-next/web-tools.json)
ui/components/search-section.tsx              screens/WebToolsSettings.tsx
```

## 关键差异与原因

| # | 主题 | CCursor | cursor-byok-next | 原因 |
|---|---|---|---|---|
| 1 | 拦截入口 | 在自己实现的 `AgentService/RunSSE` 工具循环里执行并下发 `interactionQuery` | 拦截 `/aiserver.v1.AiService/RunWebSearch` 与 `/aiserver.v1.AiService/RunWebFetch` | 本仓库走 Cursor 本机 `LocalLoopAgentClient`（`RunInferenceSSE`），审批、Hook 与大结果落盘由 Cursor `daemon.cjs` 原生负责 |
| 2 | BYOK 模型原生搜索 | 无 | 新增 `ByokModel` 搜索后端（跟随当前对话模型或固定指定模型），借助 `NativeWebSearch::Enabled` 与 `ModelEvent::Citation` 调用 OpenAI Responses / Anthropic / 兼容端搜索 | 满足“将带 search 工具的 BYOK 模型接入 Cursor”并复用官方 Private Inference 的 `createProviderWebSearchService` 思路 |
| 3 | HTML → Markdown | `@vakra-dev/supermarkdown` 原生 `.node` 模块（Windows 需 VC++ 运行库） | 纯 Rust `html.rs` 转换器，跳过 `nav` / `header` / `footer` / `aside` / `script` / `style` / 广告容器 | 无平台原生二进制兼容问题，无新增外部 crate 风险 |
| 4 | 模式切换 | 由 `web-tools.json` 配置直接决定本地执行 | `searchMode` / `fetchMode` 支持 `local`（默认）与 `upstream`（原样转发 Cursor 官方） | 与 `Auto-Review` 一致，需要对比官方结果时可一键切回透传 |
| 5 | 重定向 SSRF 防护 | `fetch(..., { redirect: 'follow' })` | `redirect::Policy::none()` + 最多 5 跳手动跟随，每跳重定向目标都过 `validate_public_url` | 防止公网页面返回 `302 -> http://127.0.0.1` 绕过本地校验 |
| 6 | Andi Search / Fetch 接入 | 无 | 搜索接 `api.andiai.com/api/v1/search`（`x-api-key` + `extracts=true`）；抓取接 `/api/v1/fetch?format=context`，均支持自定义 Base URL | 原生集成 Andi Search（`andisearch.com`）的语义搜索与 LLM-ready Markdown 抓取能力 |
| 7 | Grok 搜索接入 | 无 | 新增 `grok.rs`：支持 xAI Responses（`web_search` 与可选 `x_search`）以及兼容 Chat Completions（适配 `grok2api` 等反代，不发已废弃的 `search_parameters`），支持 JSON 与 SSE 响应解析 | 兼顾官方 `api.x.ai` 与自建 Grok 兼容代理，避免在旧版 Chat 端点使用已下线的 `search_parameters` |

## 必须保持的不变量

1. **普通推理零侵入**：`PromptSpec.web_search` 默认为 `NativeWebSearch::Disabled`；`ResponseEncoder` 忽略 `ModelEvent::Citation`，`RunInference` 主对话流与旧版本完全一致。
2. **`upstream` 模式透明转发**：`searchMode == Upstream` 或 `fetchMode == Upstream` 时原样调用 `proxy::forward_request`，不消费或改写请求体。
3. **内置抓取禁止访问本机与私网地址**：`validate_public_url` 拒绝 `localhost`、`*.localhost`、回环 IP、RFC1918 私网、链路本地与 ULA 地址，并在重定向每一跳重新校验。
4. **密钥脱敏**：TSX 只读取 `hasApiKey` / `maskedApiKey`；更新配置时传 `None` 保留已有密钥，传 `Some("")` 显式清空。
5. **配置文件原子写**：`web-tools.json` 经 `crate::storage::write` 原子落盘，损坏或缺失时安全退回默认值。
6. **所有可见文案走 `locales/`**，TSX 只调 `t()`。
