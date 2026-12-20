import { expect, open, test } from "nsh/test";
import { preference } from "./src/screens/Preferences";

function deferred<Value>() {
  let resolve!: (value: Value) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<Value>((complete, fail) => {
    resolve = complete;
    reject = fail;
  });
  return { promise, resolve, reject };
}

const themes = ["system", "dark", "light"].map(value => ({ value, label: () => value }));

function controlledTheme() {
  const started = deferred<void>();
  const first = deferred<void>();
  const applied: string[] = [];
  const writes: string[] = [];
  const reads: string[] = [];
  let saved = "system";
  const theme = preference("theme", themes, value => applied.push(value), {
    async getItem(key) {
      reads.push(key);
      return saved;
    },
    async setItem(key, value) {
      writes.push(`${key}=${value}`);
      if (writes.length === 1) {
        started.resolve();
        await first.promise;
      }
      saved = value;
    },
  });
  return { theme, started: started.promise, first, applied, writes, reads, saved: () => saved };
}

test("rapid appearance changes apply immediately and persist only the latest pending choice", async () => {
  const { theme, started, first, applied, writes, saved } = controlledTheme();
  const dark = theme.update("dark");
  await started;
  const system = theme.update("system");
  const light = theme.update("light");
  expect(theme.current()).toBe("light");
  expect(applied).toEqual(["dark", "system", "light"]);
  expect(writes).toEqual(["settings.theme=dark"]);
  first.resolve();
  await Promise.all([dark, system, light]);
  expect(writes).toEqual(["settings.theme=dark", "settings.theme=light"]);
  expect(saved()).toBe("light");
  expect(theme.failure()).toBeUndefined();
});

test("a failed older write cannot block a later preference or leave a stale warning", async () => {
  const { theme, started, first, saved } = controlledTheme();
  const dark = theme.update("dark");
  await started;
  const light = theme.update("light");
  first.reject(new Error("storage unavailable"));
  await Promise.all([dark, light]);
  expect(saved()).toBe("light");
  expect(theme.current()).toBe("light");
  expect(theme.failure()).toBeUndefined();
});

test("a failed latest write keeps the visible choice and reports failure until a successful retry", async () => {
  const { theme, started, first, saved, reads, writes, applied } = controlledTheme();
  const dark = theme.update("dark");
  await started;
  first.reject(new Error("storage unavailable"));
  await dark;
  expect(saved()).toBe("system");
  expect(theme.current()).toBe("dark");
  expect(theme.failure()).toBe("write");
  await theme.retry();
  expect(saved()).toBe("dark");
  expect(applied).toEqual(["dark"]);
  expect(writes).toEqual(["settings.theme=dark", "settings.theme=dark"]);
  expect(reads).toEqual([]);
  expect(theme.failure()).toBeUndefined();
});

test("restoring during a save waits for the latest persisted value without writing it back", async () => {
  const { theme, started, first, reads, writes } = controlledTheme();
  const dark = theme.update("dark");
  await started;
  const light = theme.update("light");
  const restored = theme.update();
  expect(reads).toEqual([]);
  first.resolve();
  await Promise.all([dark, light, restored]);
  expect(reads).toEqual(["settings.theme"]);
  expect(writes).toEqual(["settings.theme=dark", "settings.theme=light"]);
  expect(theme.current()).toBe("light");
});

test("a late startup read cannot override the user's language or show an obsolete error", async () => {
  for (const failing of [false, true]) {
    const reading = deferred<string | null>();
    const applied: string[] = [];
    const writes: string[] = [];
    const languages = ["system", "zh-CN", "en-US"].map(value => ({ value, label: () => value }));
    const language = preference("language", languages, value => applied.push(value), {
      getItem: () => reading.promise,
      async setItem(key, value) { writes.push(`${key}=${value}`); },
    });
    const restoring = language.update();
    await language.update("en-US");
    if (failing) reading.reject(new Error("read unavailable"));
    else reading.resolve("zh-CN");
    await restoring;
    expect(applied).toEqual(["en-US"]);
    expect(writes).toEqual(["settings.language=en-US"]);
    expect(language.current()).toBe("en-US");
    expect(language.failure()).toBeUndefined();
  }
});

test("a save failure while a restore is waiting remains a write failure", async () => {
  const { theme, started, first, saved, reads } = controlledTheme();
  const changing = theme.update("dark");
  await started;
  const restoring = theme.update();
  first.reject(new Error("storage unavailable"));
  await Promise.all([changing, restoring]);
  expect(theme.failure()).toBe("write");
  await theme.retry();
  expect(saved()).toBe("dark");
  expect(reads).toEqual([]);
});

test("a repeated retry cannot overwrite a newer user choice when a delayed read returns", async () => {
  const delayed = deferred<string | null>();
  let reads = 0;
  const writes: string[] = [];
  const theme = preference("theme", themes, () => {}, {
    async getItem() {
      if (++reads === 1) throw new Error("read unavailable");
      return delayed.promise;
    },
    async setItem(key, value) { writes.push(`${key}=${value}`); },
  });
  await theme.update();
  expect(theme.failure()).toBe("read");
  const restoring = theme.retry();
  expect(theme.busy()).toBe(true);
  theme.retry();
  await theme.update("light");
  delayed.resolve("dark");
  await restoring;
  expect(reads).toBe(2);
  expect(writes).toEqual(["settings.theme=light"]);
  expect(theme.current()).toBe("light");
  expect(theme.failure()).toBeUndefined();
  expect(theme.busy()).toBe(false);
});

test("a read error offers a dedicated retry and restores the stored language without writing it", async () => {
  let reads = 0;
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US",
    modules: { nsh: {
      "Storage.getItem": (key: string) => {
        if (key !== "settings.language") return null;
        if (++reads === 1) throw new Error("PRIVATE_READ_FAILURE");
        return "en-US";
      },
    } },
  });
  await app.waitFor("nav-settings");
  await app.press("nav-settings");
  expect(app.accessibility("settings-language-error")).toMatchObject({ role: "alert", name: "Could not load this preference." });
  expect(app.texts().join(" ")).not.toContain("PRIVATE_READ_FAILURE");
  expect(app.layout("settings-language-retry")).toMatchObject({ hidden: false, clipped: false });
  expect(app.accessibility("settings-language-retry")?.name).toBe("Retry");
  await app.press("settings-language-retry");
  await app.waitUntil(() => !app.shows("settings-language-retry"));
  expect(app.accessibility("settings-language-en-US")?.checked).toBe("true");
  expect(reads).toBe(2);
  expect(app.storage()["settings.language"]).toBeUndefined();
});

test("the settings page retries saving an already selected radio without another change", async () => {
  const writes: string[] = [];
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US",
    modules: { nsh: {
      "Storage.setItem": (key: string, value: string) => {
        if (key === "settings.theme" && writes.push(value) === 1) throw new Error("PRIVATE_WRITE_FAILURE");
        return null;
      },
    } },
  });
  await app.waitFor("nav-settings");
  await app.press("nav-settings");
  await app.press("settings-theme-dark");
  await app.waitFor("settings-theme-retry");
  expect(app.accessibility("settings-theme-dark")?.checked).toBe("true");
  expect(app.accessibility("settings-theme-error")).toMatchObject({
    role: "alert", name: "This change applies for now, but could not be saved.",
  });
  expect(app.texts().join(" ")).not.toContain("PRIVATE_WRITE_FAILURE");
  expect(app.layout("settings-theme-retry")).toMatchObject({ hidden: false, clipped: false });
  await app.press("settings-theme-retry");
  await app.waitUntil(() => !app.shows("settings-theme-retry"));
  expect(app.accessibility("settings-theme-dark")?.checked).toBe("true");
  expect(writes).toEqual(["dark", "dark"]);
});

test("closing does not stop a preference write and quitting waits for the last choice", async () => {
  const writes: string[] = [];
  const first = deferred<void>();
  const started = deferred<void>();
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    modules: { nsh: {
      "Storage.setItem": async (key: string, value: string) => {
        if (key === "settings.theme") {
          if (!writes.length) {
            started.resolve();
            await first.promise;
          }
          writes.push(value);
        }
        return null;
      },
    } },
  });
  await app.waitFor("nav-settings");
  await app.press("nav-settings");
  const dark = app.press("settings-theme-dark");
  await started.promise;
  await app.press("settings-theme-light");
  await app.window("main").pressClose();
  expect(app.quit()).toBe(false);
  expect(writes).toEqual([]);
  await app.quitRequest();
  expect(app.quit()).toBe(false);
  first.resolve();
  await dark;
  await app.wait(50);
  expect(writes).toEqual(["dark", "light"]);
  expect(app.quit()).toBe(true);
}, 3000);

test("a rejected language write never retries or skips the pending theme during shutdown", async () => {
  const language = deferred<void>();
  const theme = deferred<void>();
  const languageStarted = deferred<void>();
  const themeStarted = deferred<void>();
  const attempts: string[] = [];
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    modules: { nsh: {
      "Storage.setItem": async (key: string) => {
        if (key === "settings.language" || key === "settings.theme" || key === "fixture.shutdown") attempts.push(key);
        if (key === "settings.language") {
          languageStarted.resolve();
          await language.promise;
        }
        if (key === "settings.theme") {
          themeStarted.resolve();
          await theme.promise;
        }
        return null;
      },
    } },
  });
  await app.waitFor("nav-settings");
  await app.press("nav-settings");
  const first = app.press("settings-language-en-US");
  await languageStarted.promise;
  const second = app.press("settings-theme-dark");
  await themeStarted.promise;
  await app.quitRequest();
  expect(attempts).toEqual(["settings.language", "settings.theme", "fixture.shutdown"]);
  language.reject(new Error("PRIVATE_WRITE_FAILURE"));
  await app.wait(50);
  expect(app.quit()).toBe(false);
  expect(app.accessibility("settings-language-error")?.role).toBe("alert");
  expect(app.texts().join(" ")).not.toContain("PRIVATE_WRITE_FAILURE");
  theme.resolve();
  await Promise.all([first, second]);
  await app.wait(50);
  expect(app.quit()).toBe(true);
  expect(attempts).toEqual(["settings.language", "settings.theme", "fixture.shutdown"]);
}, 3000);

test("a stalled preference cannot delay quitting for more than a second or stop gateway shutdown", async () => {
  const stalled = deferred<void>();
  const started = deferred<void>();
  let shutdowns = 0;
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {},
    modules: { nsh: {
      "Storage.setItem": async (key: string) => {
        if (key === "settings.theme") {
          started.resolve();
          await stalled.promise;
        }
        if (key === "fixture.shutdown") shutdowns++;
        return null;
      },
    } },
  });
  await app.waitFor("nav-settings");
  const toggle = app.press("status-theme");
  await started.promise;
  await app.quitRequest();
  expect(shutdowns).toBe(1);
  await app.wait(900);
  expect(app.quit()).toBe(false);
  await app.wait(150);
  expect(app.quit()).toBe(true);
  expect(shutdowns).toBe(1);
  stalled.resolve();
  await toggle;
}, 3000);
