export const appName = 'Cursor BYOK';
export const appDescription = '在 Cursor 中使用你自己的模型 API';
export const docsRoute = '/docs';

/** 文档站的公开地址，构建时由 next.config.mjs 注入。 */
export const siteUrl = process.env.NEXT_PUBLIC_SITE_URL!;
/** 介绍页，里面有软件介绍和下载。 */
export const productUrl = process.env.NEXT_PUBLIC_PRODUCT_URL!;
export const downloadUrl = `${productUrl}#download`;
