import Image from 'next/image';
// 静态导入的图片由构建处理路径前缀；直接写 "/images/…" 的未优化图片不会带上前缀。
import logo from '../public/images/logo.png';
import { zhCN } from '@fumadocs/language/zh-cn';
import type { BaseLayoutProps } from 'fumadocs-ui/layouts/shared';
import { uiTranslations } from 'fumadocs-ui/i18n';
import { i18n, type Language } from './i18n';
import { appName, downloadUrl, productUrl } from './shared';

export const translations = i18n.translations().extend(uiTranslations()).preset('zh', zhCN());

const navLabels: Record<Language, { home: string; download: string }> = {
  zh: { home: '介绍页', download: '下载' },
  en: { home: 'Home', download: 'Download' },
};

export function baseOptions(lang: Language): BaseLayoutProps {
  const labels = navLabels[lang];

  return {
    nav: {
      title: (
        <>
          <Image src={logo} alt="" width={20} height={20} className="rounded-[5px]" />
          {appName}
        </>
      ),
      url: productUrl,
    },
    links: [
      {
        text: labels.home,
        url: productUrl,
        external: true,
      },
      {
        text: labels.download,
        url: downloadUrl,
        external: true,
      },
    ],
    // 站点是静态导出，没有搜索接口。
    searchToggle: { enabled: false },
  };
}
