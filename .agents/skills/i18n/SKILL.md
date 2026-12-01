---
name: i18n
description: Implement and review Cursor BYOK GPUI desktop localization, including t()/tf() usage, locale catalogs, system-language selection, and language settings under apps/desktop.
---

# Desktop i18n

Localization lives in:

```text
apps/desktop/
├── locales/
│   ├── zh-CN.json
│   ├── en-US.json
│   └── pt-BR.json
└── src/i18n.rs
```

## Authoring Messages

- Call `crate::i18n::t("保存")` for static strings and `crate::i18n::tf("发现新版本 {version}", &[("version", &ver)])` for named placeholders.
- `src/i18n.rs` embeds `locales/{zh-CN,en-US,pt-BR}.json` at compile time and maps Simplified Chinese source text to `en-US` and `pt-BR` translations via their shared key IDs.
- Keep `t(...)` / `tf(...)` inside GPUI `render` paths so switching `LocalePreference` immediately updates rendered labels on `cx.notify()`.
- Persist user locale and theme choices in `<managed_data_dir>/ui-preferences.json`.
