import { defineI18n } from 'fumadocs-core/i18n';

export const i18n = defineI18n({
  defaultLanguage: 'zh',
  languages: ['zh', 'en'],
  // 所有语言都带前缀；不带前缀的访问由 public/index.html 按浏览器语言跳转
  hideLocale: 'never',
});

export type Language = (typeof i18n)['languages'][number];

export function isLanguage(value: string): value is Language {
  return i18n.languages.some((lang) => lang === value);
}

/** HTML `lang` attribute values. */
export const htmlLang: Record<Language, string> = {
  zh: 'zh-CN',
  en: 'en',
};
