import { expect, test } from "nsh/test";
import { preference } from "./src/screens/Preferences";

function memoryStorage(values: Record<string, string>) {
  return {
    async getItem(key: string) { return values[key] ?? null; },
    async setItem(key: string, value: string) { values[key] = value; },
  };
}

test("an unknown language applies system without rewriting storage until an explicit update", async () => {
  const saved = { "settings.language": "zh-cn" };
  const applied: string[] = [];
  const languages = ["system", "zh-CN", "en-US"].map(value => ({ value, label: () => value }));
  const language = preference("language", languages, value => applied.push(value), memoryStorage(saved));

  await language.update();
  expect(language.current()).toBe("system");
  expect(language.failure()).toBeUndefined();
  expect(applied).toEqual(["system"]);
  expect(saved).toEqual({ "settings.language": "zh-cn" });

  const switching = language.update("zh-CN");
  expect(language.current()).toBe("zh-CN");
  expect(applied).toEqual(["system", "zh-CN"]);
  await switching;
  expect(saved).toEqual({ "settings.language": "zh-CN" });

  await language.update("zh-cn");
  expect(language.current()).toBe("system");
  expect(language.failure()).toBeUndefined();
  expect(applied).toEqual(["system", "zh-CN", "system"]);
  expect(saved).toEqual({ "settings.language": "system" });
});

test("startup restores background and falls back to window for a value from another preference", async () => {
  const saved: Record<string, string> = { "settings.theme": "dark" };
  const storage = memoryStorage(saved);
  const choices = ["window", "background"].map(value => ({ value, label: () => value }));
  const startup = preference("startup", choices, undefined, storage);

  await startup.update();
  expect(startup.current()).toBe("window");
  expect(saved).toEqual({ "settings.theme": "dark" });

  await startup.update("background");
  expect(startup.current()).toBe("background");
  expect(saved).toEqual({ "settings.theme": "dark", "settings.startup": "background" });

  const restored = preference("startup", choices, undefined, storage);
  await restored.update();
  expect(restored.current()).toBe("background");

  saved["settings.startup"] = "system";
  await restored.update();
  expect(restored.current()).toBe("window");
  expect(restored.failure()).toBeUndefined();
  expect(saved).toEqual({ "settings.theme": "dark", "settings.startup": "system" });
});
