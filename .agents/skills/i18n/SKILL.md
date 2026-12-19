---
name: i18n
description: Implement and review Cursor BYOK NSH desktop localization, including YAML locale catalogs, system-language selection, and language settings under apps/desktop.
---

# Desktop i18n

Localization lives in:

```text
apps/desktop/
├── nsh.json                    # Declares supported locales: zh-CN, en-US, pt-BR
├── locales/
│   ├── zh.yml                  # Simplified Chinese catalog
│   ├── en.yml                  # English catalog
│   └── pt.yml                  # Brazilian Portuguese catalog
└── src/screens/
    ├── Preferences.ts          # Bounded preference read/write wrapper over NSH Storage
    └── Settings.tsx            # Language preference selector (system, zh-CN, en-US, pt-BR)
```

## Rules

- Call `t("key")` or `t("key", { name })` from `nsh/i18n` inside reactive expressions so switching languages immediately updates rendered labels.
- Keep keys and named `%{placeholder}` variables strictly aligned across `locales/zh.yml`, `locales/en.yml`, and `locales/pt.yml`. Keep the language-only YAML filenames (`zh.yml`, `en.yml`, `pt.yml`) for regional variants.
- Use `setLocale(null)` for the system language (`"system"`) and NSH `Storage` for persisted user overrides.
- Exercise startup, language switching, and restoring the system choice in headless `.test.tsx` tests under `apps/desktop/`.

## Verification

From the repository root, run `make check-nsh` (which runs both the Rust locale parity checks in `cursor-byok-native` and the NSH UI tests).
