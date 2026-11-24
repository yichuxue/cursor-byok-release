import { RootProvider } from 'fumadocs-ui/provider/next';
import { i18nProvider } from 'fumadocs-ui/i18n';
import { notFound } from 'next/navigation';
import type { Metadata } from 'next';
import { htmlLang, i18n, isLanguage } from '@/lib/i18n';
import { translations } from '@/lib/layout.shared';
import { appDescription, appName, siteUrl } from '@/lib/shared';
import '../global.css';

const docsTitle = { zh: '使用教程', en: 'Docs' } as const;
const description = {
  zh: '安装、模型配置与常见问题指南。',
  en: 'Installation, model configuration, and frequently asked questions.',
} as const;

export async function generateMetadata(props: LayoutProps<'/[lang]'>): Promise<Metadata> {
  const { lang } = await props.params;
  const language = lang === 'en' ? 'en' : 'zh';

  return {
    metadataBase: new URL(siteUrl),
    title: {
      default: `${appName} ${docsTitle[language]}`,
      template: `%s | ${appName}`,
    },
    description: description[language],
    openGraph: {
      images: [new URL('images/og.jpg', siteUrl).href],
    },
  };
}

export function generateStaticParams() {
  return i18n.languages.map((lang) => ({ lang }));
}

export default async function Layout({ params, children }: LayoutProps<'/[lang]'>) {
  const { lang } = await params;
  if (!isLanguage(lang)) notFound();

  return (
    <html lang={htmlLang[lang]} suppressHydrationWarning>
      <body className="flex min-h-screen flex-col">
        <RootProvider i18n={i18nProvider(translations, lang)}>{children}</RootProvider>
      </body>
    </html>
  );
}
