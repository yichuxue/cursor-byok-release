import { createMDX } from 'fumadocs-mdx/next';

const withMDX = createMDX();

// 文档站是纯静态导出，部署在介绍页下面的 /cursor-byok/docs/。
// 换地址时在构建前设置 NEXT_PUBLIC_SITE_URL 和 NEXT_PUBLIC_PRODUCT_URL。
function withTrailingSlash(value) {
  const url = new URL(value);
  url.pathname = `${url.pathname.replace(/\/$/, '')}/`;
  return url;
}

const siteUrl = withTrailingSlash(
  process.env.NEXT_PUBLIC_SITE_URL ?? 'https://agent.yichuxue.com/cursor-byok/docs',
);
const productUrl = withTrailingSlash(
  process.env.NEXT_PUBLIC_PRODUCT_URL ?? 'https://agent.yichuxue.com/cursor-byok',
);

/** @type {import('next').NextConfig} */
const config = {
  reactStrictMode: true,
  output: 'export',
  trailingSlash: true,
  basePath: siteUrl.pathname.slice(0, -1),
  images: {
    // 站内图片都是按展示尺寸截好的静态文件，静态导出没有图片优化服务。
    unoptimized: true,
  },
  env: {
    // 页面代码里用到的两个地址，构建时写进产物。
    NEXT_PUBLIC_SITE_URL: siteUrl.href,
    NEXT_PUBLIC_PRODUCT_URL: productUrl.href,
  },
};

export default withMDX(config);
