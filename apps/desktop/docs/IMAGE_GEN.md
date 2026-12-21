# 移植与适配记录：图片生成（`RunGenerateImage`）

参照实现：
- 本机 Cursor `daemon.cjs`：`createManagedLocalGenerateImageService`、`createGenerateImageTool`
- 本仓库 `apps/desktop/docs/WEB_TOOLS.md`（本地工具拦截、配置持久化与 UI 对话框形态）

本实现位于：
- 后端：`apps/desktop/src/backend/image_gen/{mod,config,openai,gemini,tests}.rs`
- 路由与边界：`apps/desktop/src/backend/mod.rs`、`apps/desktop/src/lib.rs`（`ImageGen` class）
- 供应商与记录：`apps/desktop/src/providers/{mod,local_magpie,store/mod}.rs`、`apps/desktop/src/calls/mod.rs`
- 设置界面与文案：`apps/desktop/src/screens/{ImageGenSettings,SystemSettings,Cursor}.tsx`、`apps/desktop/App.tsx`、`apps/desktop/locales/{zh-CN,en-US}.yml`

## 目录与职责映射

```text
Cursor daemon.cjs (Local Loop)                 cursor-byok-next (MITM + Backend)
─────────────────────────────────────────      ──────────────────────────────────────────────
createGenerateImageTool                        Cursor 原生负责（读参考图、落盘、权限/Ask 模式）
  └── createManagedLocalGenerateImageService   backend/image_gen/mod.rs::run_generate_image
        └── /aiserver.v1.AiService/RunGenerateImage
              ├── mode == Upstream             proxy::forward_request（透明转发官方）
              └── mode == Local                ├─ openai.rs (/images/generations & /images/edits)
                                               └─ gemini.rs (:generateContent IMAGE 模态)
config (~/.cursor-byok-next/image-gen.json)    config.rs (ImageGenSettings + ImageGenState)
SystemSettings UI                              screens/ImageGenSettings.tsx
```

## 关键差异与原因

| # | 主题 | 上游 / 官方 | cursor-byok-next | 原因 |
|---|---|---|---|---|
| 1 | 默认模式 | 无开关 | 默认 `ImageGenMode::Upstream` | 保持首次启用接管时与官方行为完全一致；需要接管生图时在系统设置切换为「本地执行」 |
| 2 | 凭证来源 | Cursor 云端统一路由 | 支持「复用已有供应商」（含 `Local Magpie` 与多密钥轮询）或「自定义端点与密钥」；当 `Local Magpie` 启用且存在已同步的图像模型时，设置行提供「Magpie 图像模型」下拉快捷选择，配置弹窗内提供快捷填充标签（并支持带前缀的 `*/grok-*` 模型按 `aspect_ratio` 参数路由） | 复用 `ProviderStore` 已有 Base URL 与密钥轮询，也允许为图片生成单独配置官方/三方端点，并让 Magpie 图像模型无需手填前缀 ID |
| 3 | 上游协议支持 | 内部闭源路由 | 支持 OpenAI Images（`/images/generations` 与 multipart `/images/edits`）及 Gemini 原生（`:generateContent` `TEXT+IMAGE`） | 分别适配 `gpt-image-*` / `dall-e-*` / `grok-imagine-image` 与 `gemini-*-image` / Nano Banana，且对 `gpt-image-*` 不发 `response_format`、对 Google 官方域名仅发 `x-goog-api-key` |
| 4 | 调用记录 | 无本地 SQLite 记录 | 仅在 `Local` 模式将请求/状态/用量写入 `calls.db`，并剔除 `x-goog-api-key` 等敏感头及内联 base64 | 便于在「调用记录」与「概览」统计生图耗时、状态与 token 用量，同时防止 base64 大图膨胀数据库 |

## 必须保持的不变量

1. **`upstream` 模式透明转发**：`mode == ImageGenMode::Upstream` 时原样调用 `proxy::forward_request`，不消费或改写请求体，也不写入 `calls.db`。
2. **协议分支隔离**：不向 `gpt-image-*` / `chatgpt-image-*` 发送 `response_format`，不向 `generativelanguage.googleapis.com` 发送 `Authorization: Bearer`。
3. **敏感信息与大二进制脱敏**：TSX 只读取 `hasApiKey` / `maskedApiKey`；更新配置时传 `None` 保留已有密钥，传 `Some("")` 显式清空；`CallStore` 落库前过滤 `authorization` / `x-api-key` / `x-goog-api-key`，并只记录图片尺寸与 MIME 摘要而不写原始 base64。
4. **配置文件原子写**：`image-gen.json` 经 `crate::storage::write` 原子落盘，损坏或缺失时安全退回默认值。
5. **所有可见文案走 `locales/`**，TSX 只调 `t()`。
6. **Magpie 图像模型隔离**：`localMagpie.imageModels` 仅用于图片生成快捷选择与弹窗填充，绝不进入聊天模型目录、`Auto-Review` 或 `WebTools`。

