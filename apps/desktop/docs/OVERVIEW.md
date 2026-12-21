# 移植记录：数据概览

上游实现：`cursor-byok/server/src/{store/overview,control/overview,model/observability}.rs` + `apps/desktop/src/features/home/`。
本移植：`apps/desktop/src/calls/overview.rs` + `src/screens/{Overview,overviewTime}.tsx` + `Calls.overview` native 方法。

范围只有一件事：**按时间范围与模型汇总 Magpie 调用的次数、Token 与估算费用，并用图表画出来。** 不移植全局 Token 定价设置页，不引入 HTTP 控制 API。

## 目录映射

```text
cursor-byok/server/src/                         apps/desktop/src/
├── store/overview.rs             222  聚合查询    calls/overview.rs       SQLite 汇总与填桶
├── model/observability.rs        Overview 类型    calls/overview.rs       JsObject / PropEnum
└── control/overview.rs           HTTP GET         lib.rs Calls.overview   native 查询

cursor-byok/apps/desktop/src/features/home/     apps/desktop/src/screens/
├── HomePage.tsx                                Overview.tsx         时间范围、指标、图表
├── overview/OverviewTimeRangeFilter.tsx        Overview.tsx         ChoiceGroup + Popover
├── metrics/HomeMetrics.tsx                     Overview.tsx         四格指标
├── metrics/CacheHitRateChart.tsx               Overview.tsx         nsh/base/plot Arc
├── charts/DailyTokenUsageChart.tsx             Overview.tsx         nsh/base/plot Bar
├── charts/ContributionCalendarChart.tsx        Overview.tsx         nsh/base/plot Cell
└── shared/utils/parseTimeInput.ts              overviewTime.ts      自定义时间解析
```

行数为上游 `wc -l` 对照。查询仍走 `calls.db`。

## 主路径

```text
侧栏「数据概览」
  → 预设或自定义 [startMs, endMs) + 可选 modelHashes
  → Calls.overview
  → CallStore::overview
      COUNT 完成调用（running 不计）
      SUM 新鲜输入 / 缓存读 / 缓存写 / 输出
      GROUP BY 时间桶，再补零填满连续序列
  → TSX signal 镜像
  → 堆叠柱 + 四格指标 + 365 日热力日历
```

## 差异清单

| # | 主题 | 上游 | nsh 版 | 原因 |
|---|---|---|---|---|
| 1 | 查询边界 | `/__byok-api__/api/overview` | `Calls.overview` native 方法 | mixed 应用状态走 Rust 方法，不另开 HTTP |
| 2 | 图表 | ECharts + zrender 日历 | `nsh/base/plot` 的 Bar / Arc / Cell | NSH 没有 DOM 和 npm 图库；plot 在 Rust 里画，指针与动效是原生的 |
| 3 | 默认落地页 | `/` 首页就是概览 | 仍从供应商页进入，侧栏第一项可点 | 接管横幅和供应商空态仍是首次打开的主任务；概览不再禁用 |
| 4 | 时间筛选位置 | 页头 PageActions | 页面内容顶部 | 隐藏标题栏后页头只留标题；筛选与数据同一滚动区 |
| 5 | 模型筛选 | `ModelSelect` 多选下拉 | 自定义 Popover 里按供应商分组的 Chip | 沿用本应用的 Chip / GroupHeading，不新做一套下拉 |
| 6 | 价值估算价格 | 系统设置里的全局 Token 定价 | 上游默认值 `$5 / $25 / $0.5 / $6.25` 每百万 | 定价设置是另一页；概览先用同一组默认值，不假装已接入每模型价格 |
| 7 | 新鲜输入 | `request_type = 'anthropic'` 不减缓存 | 同样认 `'anthropic'`，并在 `input < cache_read + cache_write` 时视为已是独占输入 | nsh 的 `request_type` 目前一律是 `"custom"`，Anthropic 适配器写入的 input 已不含缓存 |
| 8 | 空柱占位 | 无用量日画灰色矮柱 | 不画占位柱，轴上仍有对应桶 | plot 的 stack 不需要假高度；hover 文案已能说明当天为零 |
| 9 | 读取失败 | HTTP 500 | 返回全零 Overview，store 标 `degraded` | 不变量 7：状态只读不向 UI 抛 |
| 10 | 日历实现 | zrender 自绘 5 档离散色阶（0 为中性灰，1–4 按上限分档） | `Cell` + ordinal 5 档 `colorScale`（`chart-calendar-0`..`4`），独立查询全年序列与月份轴 | 解决全零时 `sequential` 退化变绿的问题，同时不让短时间预设清空全年日历 |
| 11 | 预设排序与浮层提示 | `ten-minutes`..`month` 递增排列；原生悬浮 tooltip | 同样递增排列；`Tooltip` / `InfoTip` 与 `Plot` `tooltipContent` 浮层 | 保持时间跨度语义顺序，并把详细分项收进浮层而非挤占卡片标题 |

## 必须保持的不变量

1. 只汇总 `calls.db` 里的 Magpie 调用，官方 Upstream 不在库里。
2. 调用次数不计 `running`；Token 总量仍计入在途用量（与上游 SQL 一致）。
3. 时间范围为半开区间 `[startMs, endMs)`。
4. 未给范围时序列为按日本地 365 天，缺日补零。
5. 显式 `bucketMs` 下限 1 分钟，最多 1440 桶；否则按时长在分钟 / 小时 / 天之间选择，最多 60 桶。
6. 模型过滤为空表示不过滤；非空则 `model_hash IN json_each(...)`。
7. 读取失败返回空概览，不向 UI 抛状态查询错误。
8. 测试用临时目录，不读 `~/.cursor-byok-next`。

## 验证

```sh
cargo test -p nsh-app-cursor-byok-next --lib calls::overview
cd apps/desktop && nsh check && nsh test
nsh test test-fixtures/Visual.test.tsx --target macos
```

Rust 覆盖：无范围的 365 日空序列、running 不计次数但仍累计 Token、失败/取消算异常、OpenAI 式 input 减缓存、Anthropic 式独占 input、时间范围填空桶。TSX 覆盖自定义时间解析、概览页指标与时间预设；夹具 `calls.overview` 走 host。

### 设计完成清单（数据概览）

- 圆角：卡片 `--radius-lg`，柱与日历格 2pt，按钮 `--radius`。
- 字体：标题 / 正文 / 辅助 / 指标数字 `tabular-nums`。
- 间距：主区 12pt，卡片 16pt，图例 12pt，适配 1100×720 一屏完整展示。
- 对齐：四格指标同一行，标题与数字共享左对齐脊线，仅卡片之间画竖线；数字用表列数字。
- 颜色：系列色来自主题 `chart-*` token；日历用离散 5 档（`chart-calendar-0` 为零用量中性灰，`chart-calendar-1..4` 为绿阶）。
- hover / pressed / focus：预设 ChoiceGroup、自定义按钮、刷新；plot 十字、淡化其它柱、悬浮分项 tooltip 与 `focus-visible` 环。
- 状态：加载、读取失败、全零用量空态、自定义时间非法提示与禁用应用、模型筛选徽标与一键清除。
