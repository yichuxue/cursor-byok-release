# 移植记录：Cursor 接管页 UI 壳子

上游参照：

- `apps/desktop/src/shell/AppLayout.tsx` + `AppLayout.module.scss`：固定侧栏、右侧操作栏、接管状态；
- `apps/desktop/src/features/models/CursorSettingsPage.tsx`：接管开关与 CA 安装命令弹窗；
- `apps/desktop/src/features/models/CursorGates.tsx` + `CursorSettings.module.scss`：初始化 / 信任 CA 的居中空态。

## 目录映射

```text
Cursor-BYOK-Next/apps/desktop/src/            Cursor-BYOK-Next/apps/desktop/
├── shell/AppLayout.tsx        应用壳          ├── App.tsx                  只负责挂载应用壳
├── features/models/           模型与门禁      ├── src/screens/Cursor.tsx   应用壳、导航编排、供应商占位
│   ├── CursorSettingsPage.tsx                 ├── src/screens/Takeover.tsx 接管状态机、侧栏底卡、条件横幅、详情弹窗
│   └── CursorGates.tsx                        ├── src/ui/
├── shared/ui/Switch.tsx       开关            │   ├── Button.tsx          按钮、图标按钮
├── shared/ui/ConfirmDialog.tsx 确认弹窗       │   ├── Switch.tsx         完整轨道 / 滑块样式
└── shared/ui/Controls.module.scss             │   ├── Dialog.tsx         原生键盘 / 焦点 / Escape
                                               │   ├── Surface.tsx        卡片、状态徽章、导航项
                                               │   ├── Icon.tsx           单色线型图标（语义 size / tone）
                                               │   ├── icons.generated.ts 脚本生成的图标 data URI 与 IconName
                                               │   └── motion.ts         动效令牌
                                               ├── assets/icons/          lucide.json 清单与 custom/*.svg 源文件
                                               ├── test-fixtures/         测试清单、隔离接管与纯视觉夹具
                                               ├── theme.json             语义颜色 / 圆角（应用与视觉夹具共用）
                                               └── nsh.json               应用标识、窗口、能力、缓动令牌（指向 theme.json）
```

## 主题只有一份

`nsh.json` 不支持 `extends` 或局部覆盖，能把整块内容放到别处的键只有 `theme`。所以明暗两套语义色与圆角放在 `apps/desktop/theme.json`：应用写 `"theme": "theme.json"`，`test-fixtures/nsh.json` 写 `"theme": "../theme.json"`（路径相对各自的 `nsh.json`，可以指向上级目录）。`nsh check` 从它生成 `.nsh/types/nsh/tokens.d.ts`，Token 类型与内联时一致。

两份清单剩下的差异只有三处，各自保留：`name`（`Visual.test.tsx` 用它判断是否在真实渲染后端上运行）、`rust`（夹具在上一级）、`capabilities.host` 白名单（夹具把宿主导入列为能力）。`window` 与 `tailwind` 只有几行，留在两边。

## 本步边界

复刻桌面壳、导航分组、Cursor 当前项及状态标签、右侧接管开关和刷新、CA 门禁、安装命令弹窗。调用详细、插件配置、系统设置、数据概览已另步接入。

接管开关、CA 初始化、刷新接 `cursor-byok-next/native` 的真实 `Harness`，不是演示状态。CA 未 `ready` 时不能启用；停用先弹确认。`caInstallCommand` 只能由用户点击复制，应用不打开终端、不执行命令、不申请 sudo。TSX 的 `HarnessState` 是 Rust 真实状态的镜像，写入只走 Rust 方法。

## 视觉与交互对照

| 主题 | 上游 | nsh 版 | 原因 |
|---|---|---|---|
| 应用壳 | 浮动卡片侧栏（距窗口左/底 8px）+ 独立浮动操作条 | 侧栏贴紧窗口左缘并顶底拉满，右侧细线分隔；操作条仍浮动 | 根布局 `p-4` 把导航从左缘推开 16pt；贴边侧栏符合桌面 sidebar workspace，不再用外层 padding 冒充浮动卡片 |
| 窗口 chrome | Tauri `titleBarStyle: Overlay` + `hidden_title`，网页内容画到窗口顶边，交通灯浮在内容上 | `nsh.json` 的 `"window": { "titleBar": { "style": "hidden" } }`；macOS 侧栏顶部留 `titleBar().height` 的空白带（`windowDrag`），Linux 为右上角原生按钮保留顶部空白带；Windows 不预留整条顶部空间，右上角系统按钮覆盖区不放 UI | 与上游同一形态：系统不画标题栏，应用内容顶到窗口边缘；用启动默认值而不是挂载后再 `set`，避免首帧前闪一条系统标题栏 |
| 窗口默认尺寸 | 上游 Tauri 窗口为 `1200×800` | `nsh.json` 的 `"window"."defaultSize"` = `1100×760` | 设置页内容上限 `820pt`，加侧栏 240 与左右各 20pt 内边距正好 1100：默认窗口铺满内容、右侧不再留一条空带；最小尺寸仍为 `960×640` |
| 窗口最小尺寸 | 上游 Tauri 未设最小尺寸，可缩到只剩侧栏 | `nsh.json` 的 `"window"."minSize"` = `960×640`（不在 TSX 里 `set`）；固定高度的弹层按窗口高度的 88% 封顶 | 侧栏 240 之外仍留 720 给页面；860 宽的供应商详情刚好落在弹层的 90% 宽度上限内；640 高窗口下固定弹层上限 563pt、上下各留约 38pt，最高的配置图片生成约 582pt、上下各留约 29pt |
| 弹窗高度与滚动 | 各弹窗高度随内容撑开，超长时由浏览器裁剪 | `xl` / `sheet` 固定 720pt（`max-h-[88%]`）；`lg` + `scroll` 外框随内容收缩，只给正文 450pt 上限；页头 16pt、页脚 12pt 内边距，列间距 12pt | NSH 的弹层会把外框截到窗口上限、但子节点仍按内容高度排版，纯靠内容撑高的长表单（配置图片生成）会把保存 / 取消推出下边框；固定外框又会让短内容模式（复用已有供应商）留下一大块按钮专属空带。因此 `scroll` 只约束正文：450pt + 页头页脚仍在 640pt 最小窗口内，按钮紧跟最后一行 |
| 导航 | 数据概览 / 调用详细 / 模型配置 / Cursor / 设置分组 | 模型配置下改为 `供应商`，接管迁至侧栏底部固定区 `TakeoverDock`；调用详细、数据概览与插件配置可进页 | 主区留给供应商列表，接管作为全局通道在任意页面可见 |
| 接管状态与入口 | 独立 Cursor 页内全屏空态 + 顶栏右侧开关胶囊 | `TakeoverDock`（侧栏底卡，左区打开详情、右区独立 Switch）+ `TakeoverBanner`（供应商页顶部，仅未就绪或未启用时出现）+ `TakeoverDialog`（单层详情与确认弹窗互斥切换） | 避免接管后整页只剩占位卡，同时不阻塞先配供应商；不在单层弹窗上再叠 CA 命令弹窗 |
| 状态读取 | 全应用 `refresh()` 轮询 | 外壳 `createTakeoverController` 持有唯一一份 `HarnessState` 镜像并传入 `SystemSettings`；失败保留最后状态 | 改完端口或切换开关后全局同步，避免多份 `resource` 状态漂移 |
| 关闭接管 | 二次确认，说明会清代理设置 | 保留确认；精简说明 | 真实写入仍完全由 Rust 控制 |
| 样式 | VS Code CSS 变量与 SCSS | NSH 语义 token、Tailwind 尺度 | 统一明暗主题，不在屏幕写颜色 |
| 图标 | Iconify / Cursor SVG | `assets/icons/lucide.json` + `assets/icons/custom/*.svg` 由 `scripts/sync-icons.mjs` 编译期清洗编码为 `ui/icons.generated.ts`；`ui/Icon` 按语义 `size`/`tone` 映射主题 token 并经 `tintColor` 着色，`IconButton` 统一消费 `IconName` | 避免手写转义 SVG 字符串与文字符号（如 `↻`/`⋯`）混用；编译期预编码 `data:image/svg+xml` 既保留 `.svg` 源文件可预览与一键同步，也让正式入口与 `test-fixtures/` 共享同一套图标；`test-fixtures/tray.svg` 因 NSH 禁止跨 app 根导入（含 symlink），由 `scripts/sync-icons.mjs` 与 `assets/tray.svg` 保持字节一致并在 CI 校验 |

## 目标与设计基准

当前目标仅为桌面（macOS / Windows / Linux），鼠标与键盘优先。控件使用紧凑尺寸；不将桌面布局直接缩小为手机界面。页面内容区唯一拥有纵向滚动，侧栏不随内容移动。键盘 Tab 顺序为接管开关、刷新、CA 操作；弹窗支持 Escape，按钮有可见焦点。

视觉沿用上游的编辑器式灰色层次：中性背景、略亮侧栏、细分隔线、紧凑导航、少量蓝色主操作。绿色只表示接管有效，橙色只表示降级 / 错误。文字同时表达状态，不靠颜色区分。

## 必须保持的不变量

1. CA 非 `ready` 时开关禁用；是否写 Cursor 文件仍由 Rust 最终把关。
2. 开关镜像 `integration === "enabled"`，另显示 `degraded`，不只读 `settingsApplied`。
3. 操作串行化，同一操作完成后只接收它返回的状态；失败显示在操作附近。
4. 状态刷新失败不覆盖最后可用状态，不用假数据填空。
5. 证书命令只在弹窗里复制，绝不执行。
6. 不接触模型配置、数据库、后端地址；不扩大本步移植范围。
7. **窗口 chrome、默认尺寸与最小尺寸由启动默认值决定，不由首帧后的 `set` 决定。** `nsh.json` 的 `"window"."titleBar"` 是隐藏标题栏的唯一声明处，`"window"."defaultSize"` 是启动尺寸的唯一声明处，`"window"."minSize"` 是窗口最小尺寸的唯一声明处；macOS 侧栏顶部按 `titleBar().height` 给交通灯留位置，Linux 按 `titleBar().right` 保留原生按钮的顶部空白带，并在这些空白带里 `windowDrag`。Windows 不预留整条顶部空间，页头空白处可拖动窗口，右上角系统按钮覆盖区不得放 UI。不新增第二个开关，不在 TSX 里再 `currentWindow().set({ titleBar })` / `set({ minSize })`。

## 验证

- `nsh check`、`nsh build`、`cargo clippy --all-targets -- -D warnings` 通过。
- `nsh test`：30 项通过，1 项显式跳过（27 个 Rust harness 测试 + 3 个接管交互）；测试替身只使用临时状态，不读写真实 Cursor。
- `nsh test test-fixtures/Visual.test.tsx --target macos`：真实 AppKit 渲染明暗截图通过；弹窗可通过 Escape 关闭。此用例只作为显式真实平台验收运行，不进入默认 headless 集合。
- 原生真实 `Harness` 预览：当前 CA 为 `untrusted`；打开安装命令弹窗、复制命令、显示“命令已复制”、关闭弹窗均通过。没有执行安装命令、没有启用或停用接管、没有写 Cursor 设置。
- 动效实现与截图核对：hover / active 使用统一颜色与缩放过渡；开关滑块过渡；CA 内容初次淡入；弹窗原生 fade；状态文案不做无意义移动；`motion-reduce:` 与 `createMotion` 默认策略关闭对应动画。截图覆盖门禁与命令弹窗的明暗两态。

### 设计完成清单

- 圆角：贴边侧栏无外圆角；门禁与弹窗为大圆角，按钮与代码块为控制级圆角，状态标签为胶囊；嵌套表面边界一致。
- 字体：页面标题 / 正文 / 辅助 / 代码四类角色，等宽字体只用于代理地址和命令；状态不靠字号单独表达。
- 间距：侧栏贴紧窗口左缘，内侧仍为 6pt；主区 16pt 内边距；导航行、状态标签和刷新共享中线。隐藏标题栏后，macOS 的侧栏顶部先空出 `titleBar().height`，Linux 为右上角原生按钮保留顶部空白带；Windows 页头直接贴到内容顶边，不在右上角系统按钮覆盖区安排 UI。
- 对齐：侧栏贴窗口左/顶/底边，与主区共享顶安全区；操作栏与标题共享中线，内容区为唯一滚动所有者，虚线边界贴合主区。
- 颜色：展示代码不含原始颜色或调色板类；明暗截图中前景、辅助文本、按钮和代码块可辨识，成功 / 警告同时有文字。
- hover / pressed / focus：控件具有语义按钮或开关、原生 focus-visible ring、颜色过渡与按压反馈；禁用项无操作反馈。
- 状态：缺失、未信任、就绪、无效、降级、加载、错误、复制反馈均有可见文案。

### 未完成验证 / 已知限制

- macOS 的 Tab → Enter / Space 激活路径未通过自动化验收；换用前台运行、Space、先点击相邻按钮再 Tab 均未打开弹窗。按钮指针操作与弹窗 Escape 已通过。需进一步确认 NSH 原生按钮键盘焦点行为，不能记为键盘全流程通过。
- 尚未验证 VoiceOver、Windows / Linux、减少动态效果、大字号和窄窗口。当前只声明 macOS 桌面壳的视觉验收。
- `Visual.test.tsx` 使用纯展示夹具，仅证明布局与 Escape；真实操作行为由 `App.test.tsx` 的隔离宿主测试覆盖，不把视觉夹具当作接管成功。
- 隐藏标题栏这一轮只做了静态验证：`tsc --noEmit`（仓库内 `.nsh/tsconfig.json`）与 `cargo clippy -p nsh-app-cursor-byok-next --all-targets -- -D warnings` 通过，`cargo test -p nsh-app-cursor-byok-next --lib` 202 项通过。窗口 chrome 是原生窗口属性，`nsh test` 的 headless 引擎不建原生窗口，证明不了它。
- 本机 Homebrew 的 `nsh` 是 0.6.0，仓库锁的是 0.6.1，`nsh run` / `nsh check` 在本机卡在版本不一致（与本次改动无关）。需要用 0.6.1 的 CLI 跑一次 `nsh run`，在 macOS 上确认交通灯位置、侧栏顶部空白带与拖动区。
