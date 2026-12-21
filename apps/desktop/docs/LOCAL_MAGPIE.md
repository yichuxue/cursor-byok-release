# Local Magpie 特殊供应商

`local-magpie` 是供应商列表中的内置只读同步项，默认关闭，无需手动添加，也不能删除。关闭时停止文件监听与网关回退，不自动同步；列表保留上次快照（从未启用则为空），不会把模型提供给 Cursor。启用后才监控本机 [Magpie](https://github.com/yetone/magpie) 的模型与网关存储文件变更，将其转换为内存中的 BYOK 模型（不落盘、不允许在客户端内修改导入的模型）。详情页的「立即同步」始终是一次性拉取，关闭状态下也不会重新打开监听。

## 模块与文件映射

| 层面 | 模块 / 文件 | 职责 |
|---|---|---|
| Magpie 配置与缓存源 | `~/.config/magpie/`（`providers.json`、`settings.json`、`plugin-providers.json`、`plugins.json`、`logins.json`、`gateway.json`）与 `~/.cache/magpie/`（`providers-state.json`、`models/*.json`） | Magpie 原子写出的模型解析快照与网关端口信息（支持 `$XDG_CONFIG_HOME` / `$XDG_CACHE_HOME` 与目录覆盖） |
| 持久化与只读守卫 | [`src/providers/store.rs`](../src/providers/store.rs) | `ProviderKind::LocalMagpie`、`providers.json` 仅存开关/名称/目录覆盖；拦截 `add_models` / `update_models` / `set_model_enabled` / `remove_model` / 密钥 CRUD 等修改操作 |
| 文件监控与转换 | [`src/providers/local_magpie/mod.rs`](../src/providers/local_magpie/mod.rs) | `notify` 目录监听（250ms 防抖）、新鲜度判定（优先解析 `providers-state.json`，缺失或滞后时回退 `GET /v1/models`）、网关地址发现、内存聊天/决策/图像模型转换 |
| HTTP 兜底拉取 | [`src/providers/fetch.rs`](../src/providers/fetch.rs) | `fetch_magpie_models` 请求本地网关 `/v1/models`（携带 `X-Magpie-Prices: 1` 与 `X-Magpie-Drawers: 1`），解析 `magpie_prefers`、`magpie_price`，并分离聊天、`SystemOne` 决策与图像生成模型 |
| 门面与流式调用 | [`src/providers/mod.rs`](../src/providers/mod.rs)、[`src/providers/client.rs`](../src/providers/client.rs) | `ProviderStore` 叠加内存模型到 `snapshot()` / `configured_models()` / `model()` / `price()`，以本地环回令牌 `"magpie"` 路由 `stream_model` 与 `test_model` |
| 原生桥与 UI | [`src/providers/bridge.rs`](../src/providers/bridge.rs)、[`src/screens/Providers.tsx`](../src/screens/Providers.tsx)、[`src/screens/ProviderDetail.tsx`](../src/screens/ProviderDetail.tsx)、[`src/desktop.rs`](../src/desktop.rs) | `updateLocalMagpie` / `syncLocalMagpie`、仅在启用时列表页 2s 轻量刷新、详情页只读视图；配置/缓存目录浏览走 NSH `pick_paths`（Windows `IFileOpenDialog`、macOS `NSOpenPanel`、Linux `GtkFileDialog`），挂在应用窗口上 |

## 内置列表项与手动添加的差异

- `store.rs`：打开托管供应商存储时提供固定 ID 的默认关闭项；已保存的开关和目录设置继续由同一条记录保存，不重复创建。
- `bridge.rs` / `ProviderAddDialog.tsx`：删除手动创建入口及其类型选择；添加表单只处理自定义供应商。Local Magpie 的目录覆盖仍在详情页修改。
- `ProviderDetail.tsx` / `store.rs`：界面不显示内置项的删除按钮，存储层也拒绝删除；列表开关同时控制是否向 Cursor 提供模型、以及是否自动监听/同步。

## 同步与回退策略

1. **目录解析**：遵循 Magpie `internal/appdir/appdir.go`（`$XDG_CONFIG_HOME/magpie` → `~/.config/magpie`；`$XDG_CACHE_HOME/magpie` → `~/.cache/magpie`；配置目录覆盖下支持便携 `<dir>/cache`）。
2. **仅启用时监听**：关闭时 `stop_watch()`，不注册 `notify`、不跑防抖回退；启动时若开关为关，只记住目录覆盖，不读文件、不拉网关。
3. **监听原子写**：Magpie 通过临时文件 + `rename` 写盘，因此启用后 `notify::RecommendedWatcher` 监听父目录（`config_dir`、`cache_dir`、`cache_dir/models`）而非单文件 inode，并按目标文件名过滤事件。
4. **主/备数据源**：
   - 当 `providers-state.json` 存在且修改时间不早于 `providers.json` / `settings.json` / `plugin-providers.json` / `plugins.json` / `logins.json` 时，**直接解析 `providers-state.json`**（零网络请求，Magpie 未启动也能预览模型）。其中同时提取活跃供应商的图像模型（`drawIds` / `drawNames` 排除 `hiddenDrawers`，以及 `kind: "image"` 且已启用的模型，不排除 `unlisted` / `noModels` 仅用于绘图或路由分组的供应商）到 `localMagpie.imageModels`。
   - 当 `providers-state.json` 缺失或早于配置文件时，请求本机 Magpie 网关 `GET http://127.0.0.1:<port>/v1/models`（携带 `X-Magpie-Prices: 1` 与 `X-Magpie-Drawers: 1`；端口优先取 `gateway.json` → `settings.json` → `providers-state.json` → `3425`），并将 `providers-state.json` 中已解析的 `SystemOne` 决策模型及回退图像模型合并进内存目录（`configured_models()`、`model()` 与 `auto_review_model()` 始终隔离图像模型）。若网关未启动且旧 `providers-state.json` 存在，回退使用旧文件；若读取失败，保留上一次成功快照并记录 `error` 状态而不抛错。

## 必须保持的不变量

1. **内存态零落盘**：`providers.json` 中 `LocalMagpie` 的 `models` 与 `keys` 恒为空（加载与保存双重清理），所有同步模型仅存在于内存 `RwLock<LocalMagpieState>`。
2. **严格只读**：Rust `Store` 对 `LocalMagpie` 拒绝所有模型与密钥修改接口；TSX 详情页隐藏密钥卡、拉取/手动添加按钮、模型设置与移除操作，芯片点击不触发启停。空目录用 `providers.localMagpie.empty`，不提示从 `/models` 拉取或手动添加模型 ID。
3. **单实例与隔离**：仅允许添加 1 个 `local-magpie` 实例，模型 ID 为 `custom:local-magpie/<magpie_model_id>`；测试均指向临时目录，不读取用户真实 `~/.config/magpie`。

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
