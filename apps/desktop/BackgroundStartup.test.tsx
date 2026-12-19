import { expect, open, test, type App, type OpenOptions } from "nsh/test";

const background = { "settings.startup": "background" };
const starting = { ...background, "fixture.slowStart": "yes" };

function desktop(storage: Record<string, string>, options: OpenOptions = {}) {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {}, network: {}, storage, ...options,
  });
}

function noWindow(app: App) {
  expect(app.windowIds()).toEqual([]);
  expect(app.window("main").state()).toBe(null);
  expect(app.quit()).toBe(false);
}

function noReads(app: App) {
  const storage = app.storage();
  for (const key of ["listeners", "reads", "overviewReads", "callReads", "tests", "cursorWrites"]) {
    expect(storage[`fixture.${key}`]).toBeUndefined();
  }
  expect(app.requests()).toEqual([]);
}

function mainWindow(app: App) {
  expect(app.windowIds()).toEqual(["main"]);
  expect(app.window("main").state()?.visible).toBe(true);
}

async function startupSettings(app: App) {
  await app.press("nav-settings");
  const offset = app.layout("settings-startup-window")!.y - app.layout("settings-scroll")!.y;
  if (offset > 1) await app.scroll("settings-scroll", offset);
}

function checkChoice(app: App, selected: "window" | "background") {
  for (const value of ["window", "background"]) {
    const id = `settings-startup-${value}`;
    expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
    expect(app.accessibility(id)).toMatchObject({ role: "radio", checked: String(value === selected) });
  }
}

test("background launch starts one gateway on every desktop and reads the latest state only on wake", async () => {
  for (const platform of ["macos", "windows", "linux"] as const) {
    const app = await desktop({ ...background, "fixture.live": "yes" }, { platform });
    noWindow(app);
    expect(app.storage()["fixture.starts"]).toBe("1");
    await app.wait(1200);
    noWindow(app);
    noReads(app);
    await app.reopen();
    mainWindow(app);
    expect(app.accessibility("cursor-editor-status")?.name).toBe("Connected");
    expect(app.accessibility("cursor-editor-status")?.description).toContain("verified through the local proxy");
    expect(app.storage()).toMatchObject({ "fixture.reads": "1", "fixture.listeners": "1" });
    await app.reopen();
    mainWindow(app);
    expect(app.storage()).toMatchObject({ "fixture.reads": "1", "fixture.listeners": "1" });
    await app.window("main").pressClose();
    noWindow(app);
    expect(app.storage()["fixture.listeners"]).toBe("0");
    expect(app.storage()["fixture.shutdown"]).toBeUndefined();
    await app.reopen();
    await app.wait(650);
    mainWindow(app);
    expect(app.storage()).toMatchObject({ ...background, "fixture.starts": "1", "fixture.reads": "2", "fixture.listeners": "1" });
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
});

test("a wake during startup shares the pending start and can close before the first snapshot", async () => {
  for (const close of [false, true]) {
    const app = await desktop(starting);
    noWindow(app);
    await app.reopen();
    mainWindow(app);
    expect(app.texts()).toContain("Starting gateway…");
    expect(app.enabled("refresh")).toBe(false);
    noReads(app);
    if (close) await app.window("main").pressClose();
    await app.wait(800);
    if (close) {
      noWindow(app);
      noReads(app);
      await app.reopen();
    }
    mainWindow(app);
    expect(app.shows("overview-metrics")).toBe(true);
    expect(app.storage()).toMatchObject({ "fixture.starts": "1", "fixture.listeners": "1", "fixture.reads": "1" });
  }
});

test("an unattended startup failure opens a sanitized error once and requires explicit retry", async () => {
  for (const slow of [false, true]) {
    const app = await desktop({ ...background, "fixture.slowStart": slow ? "yes" : "", "fixture.startupFailed": "yes" });
    if (slow) {
      noWindow(app);
      await app.wait(800);
    }
    mainWindow(app);
    noReads(app);
    expect(app.accessibility("desktop-error")?.role).toBe("alert");
    expect(app.texts().join(" ")).not.toContain("internal database details");
    await app.window("main").pressClose();
    await app.wait(800);
    noWindow(app);
    await app.reopen();
    expect(app.storage()["fixture.starts"]).toBe("1");
    expect(app.accessibility("refresh")?.name).toBe("Retry");
    await app.press("refresh");
    if (slow) {
      expect(app.enabled("refresh")).toBe(false);
      noReads(app);
      await app.wait(800);
    }
    expect(app.shows("desktop-error")).toBe(false);
    expect(app.storage()).toMatchObject({ ...background, "fixture.starts": "2", "fixture.listeners": "1", "fixture.reads": "1" });
  }
});

test("a failed start respects a window the user already opened and closed", async () => {
  const app = await desktop({ ...starting, "fixture.startupFailed": "yes" });
  noWindow(app);
  await app.reopen();
  expect(app.texts()).toContain("Starting gateway…");
  await app.window("main").pressClose();
  await app.wait(1000);
  noWindow(app);
  noReads(app);
  await app.reopen();
  expect(app.accessibility("refresh")?.name).toBe("Retry");
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.storage()["fixture.starts"]).toBe("1");
  noReads(app);
});

test("quit takes priority over wake and late success or failure during background launch", async () => {
  for (const failure of ["", "yes"]) {
    const app = await desktop({ ...starting, "fixture.slowShutdown": "yes", "fixture.startupFailed": failure });
    noWindow(app);
    await app.quitRequest();
    await app.reopen();
    await app.wait(800);
    noWindow(app);
    noReads(app);
    await app.wait(300);
    expect(app.quit()).toBe(true);
    expect(app.storage()).toMatchObject({ ...background, "fixture.starts": "1", "fixture.shutdown": "done" });
    noReads(app);
  }
});

test("missing and unrecognized settings open the window without silently changing the saved value", async () => {
  for (const value of [undefined, "window", "unknown", " background", "Background"]) {
    const app = await desktop(value === undefined ? {} : { "settings.startup": value });
    mainWindow(app);
    await startupSettings(app);
    checkChoice(app, "window");
    expect(app.storage()["settings.startup"]).toBe(value);
    expect(app.storage()["fixture.starts"]).toBe("1");
  }
});

test("both startup choices fit the minimum window in three languages and apply only to the next launch", async () => {
  const labels = new Set<string>();
  for (const locale of ["zh-CN", "en-US", "pt-BR"]) {
    const app = await desktop({}, { locale });
    await startupSettings(app);
    checkChoice(app, "window");
    for (const value of ["window", "background"]) {
      const name = app.accessibility(`settings-startup-${value}`)?.name ?? "";
      expect(name.trim().length).toBeGreaterThan(0);
      expect(name).not.toContain("%{");
      expect(name).not.toContain("settings.");
      labels.add(name);
    }
    expect(app.shows("login-toggle")).toBe(false);
    await app.press("settings-startup-background");
    mainWindow(app);
    checkChoice(app, "background");
    expect(app.storage()["settings.startup"]).toBe("background");
    expect(app.storage()["settings.language"]).toBeUndefined();
    expect(app.storage()["settings.theme"]).toBeUndefined();
    await app.quitRequest();
    expect(app.quit()).toBe(true);
    const restored = await desktop({ "settings.startup": app.storage()["settings.startup"] }, { locale });
    noWindow(restored);
    noReads(restored);
    await restored.reopen();
    await startupSettings(restored);
    checkChoice(restored, "background");
    await restored.press("settings-startup-window");
    checkChoice(restored, "window");
    expect(restored.storage()["settings.startup"]).toBe("window");
    expect(restored.storage()["fixture.starts"]).toBe("1");
    const visible = await desktop({ "settings.startup": restored.storage()["settings.startup"] }, { locale });
    mainWindow(visible);
  }
  expect(labels.size).toBe(6);
});

test("a language or appearance error opens the window without overwriting background startup", async () => {
  for (const option of ["language", "theme"]) {
    let reads = 0;
    const app = await desktop(background, { modules: { nsh: {
      "Storage.getItem": (key: string) => {
        if (key === "settings.startup") return "background";
        if (key === `settings.${option}` && ++reads === 1) throw new Error("PRIVATE_PREF_FAILURE");
        return null;
      },
    } } });
    await app.waitFor("overview-metrics");
    mainWindow(app);
    await app.press("nav-settings");
    expect(app.accessibility(`settings-${option}-error`)?.role).toBe("alert");
    expect(app.texts().join(" ")).not.toContain("PRIVATE_PREF_FAILURE");
    await app.press(`settings-${option}-retry`);
    await app.waitUntil(() => !app.shows(`settings-${option}-retry`));
    expect(reads).toBe(2);
    mainWindow(app);
    expect(app.storage()).toMatchObject({ ...background, "fixture.starts": "1", "fixture.listeners": "1" });
  }
});

test("a failed startup preference read leaves the window open even after retry recovers background mode", async () => {
  let reads = 0;
  const app = await desktop({}, { modules: { nsh: {
    "Storage.getItem": (key: string) => {
      if (key !== "settings.startup") return null;
      if (++reads === 1) throw new Error("PRIVATE_STARTUP_READ_FAILURE");
      return "background";
    },
  } } });
  await app.waitFor("nav-settings");
  await startupSettings(app);
  checkChoice(app, "window");
  expect(app.accessibility("settings-startup-error")?.role).toBe("alert");
  expect(app.texts().join(" ")).not.toContain("PRIVATE_STARTUP_READ_FAILURE");
  await app.press("settings-startup-retry");
  await app.waitUntil(() => !app.shows("settings-startup-retry"));
  mainWindow(app);
  checkChoice(app, "background");
  expect(reads).toBe(2);
  expect(app.storage()["settings.startup"]).toBeUndefined();
});

test("a failed background choice remains retryable without hiding the active window", async () => {
  const writes: string[] = [];
  const app = await desktop({}, { modules: { nsh: {
    "Storage.setItem": (key: string, value: string) => {
      if (key === "settings.startup" && writes.push(value) === 1) throw new Error("PRIVATE_STARTUP_WRITE_FAILURE");
      return null;
    },
  } } });
  await app.waitFor("nav-settings");
  await startupSettings(app);
  await app.press("settings-startup-background");
  await app.waitFor("settings-startup-retry");
  checkChoice(app, "background");
  expect(app.accessibility("settings-startup-error")).toMatchObject({
    role: "alert", name: "Could not save startup behavior. Try again.",
  });
  expect(app.texts().join(" ")).not.toContain("PRIVATE_STARTUP_WRITE_FAILURE");
  await app.press("settings-startup-retry");
  await app.waitUntil(() => !app.shows("settings-startup-retry"));
  mainWindow(app);
  checkChoice(app, "background");
  expect(writes).toEqual(["background", "background"]);
});

test("quitting after closing the window waits for the pending startup choice while the gateway shuts down", async () => {
  let writing!: () => void;
  const started = new Promise<void>(resolve => { writing = resolve; });
  let save!: () => void;
  const pending = new Promise<void>(resolve => { save = resolve; });
  const writes: string[] = [];
  const app = await desktop({}, { modules: { nsh: {
    "Storage.setItem": async (key: string, value: string) => {
      if (key === "settings.startup") {
        writes.push(value);
        writing();
        await pending;
      }
      if (key === "fixture.shutdown") writes.push(key);
      return null;
    },
  } } });
  await app.waitFor("nav-settings");
  await startupSettings(app);
  const press = app.press("settings-startup-background");
  await started;
  await app.window("main").pressClose();
  await app.quitRequest();
  expect(writes).toEqual(["background", "fixture.shutdown"]);
  noWindow(app);
  save();
  await press;
  await app.wait(50);
  expect(app.quit()).toBe(true);
  expect(writes).toEqual(["background", "fixture.shutdown"]);
}, 3000);
