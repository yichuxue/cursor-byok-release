# Cursor BYOK 使用教程

基于 [Fumadocs](https://fumadocs.dev) 和 Next.js 的文档站，构建成纯静态文件，部署在介绍页下面的 `/cursor-byok/docs/`。它从原作者仓库的历史里取回，来源记在仓库根目录的 `UPSTREAM.md`。

## 目录

```text
apps/docs/
├── app/[lang]/docs/   # 文档布局和页面
├── components/        # MDX 组件
├── content/docs/      # 教程正文，每篇有中文（.mdx）和英文（.en.mdx）两版
└── lib/               # 内容源、站点地址与导航配置
```

## 本地开发

```bash
npm --prefix apps/docs ci
npm --prefix apps/docs run dev
```

浏览器打开 <http://localhost:3000/cursor-byok/docs>，会按浏览器语言进入中文或英文。

## 修改内容

- 在 `content/docs` 中维护 `.mdx`。每篇都有中文和英文两版，改了一版要同步改另一版。
- 在 `content/docs/meta.json` 和 `meta.en.json` 中维护侧边栏标题与页面顺序。
- 站内链接要带语言前缀，例如 `/zh/docs/installation`；同一篇里指向另一篇的相对链接（`./model-configuration.mdx`）不用。
- 截图由仓库根目录的 `support/screenshots.mjs` 从桌面端的演示构建生成，不要手工替换。
- 下载页和介绍页的地址写在正文里。换域名时在仓库里搜索 `agent.yichuxue.com`。

## 检查与构建

```bash
npm --prefix apps/docs run check
```

它会依次做类型检查、lint 和构建，构建产物在 `apps/docs/out/`。部署地址由 `next.config.mjs` 决定，构建前可以用 `NEXT_PUBLIC_SITE_URL`（教程）和 `NEXT_PUBLIC_PRODUCT_URL`（介绍页）改。

站点没有服务端，所以没有这些功能：站内搜索、`llms.txt`、动态生成的预览图、按浏览器语言跳转的中间件（改由 `public/index.html` 跳转）。
