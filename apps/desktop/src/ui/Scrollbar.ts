import type { ScrollbarTheme } from "nsh/base";
import { t } from "nsh/i18n";

export function scrollbar(name: string): ScrollbarTheme {
  return {
    mode: "always",
    vertical: {
      class: "absolute inset-y-0 right-0 w-3 p-1",
      thumbClass: "w-full rounded-full bg-muted-foreground/50",
      accessibilityLabel: t("nav.scrollbar", { name }),
    },
  };
}
