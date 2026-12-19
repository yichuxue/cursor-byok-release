import { expect, open, test, type App } from "nsh/test";

const fixtureKey = "By0k-_42".repeat(4);

async function settings(app: App) {
  await app.press("nav-settings");
  await app.scroll("settings-scroll", 10_000);
}

async function desktop(options: {
  locale?: string;
  storage?: Record<string, string>;
  slowExternalStart?: boolean;
  slowExternalStop?: boolean;
  holdExternalStop?: boolean;
} = {}) {
  const { locale = "en-US", storage, ...params } = options;
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, clock: {}, clipboard: "unchanged", storage, host: { params },
  });
  await settings(app);
  return app;
}

function checkPrivate(app: App) {
  const rendered = JSON.stringify([app.texts(), app.accessibility()]);
  expect(rendered).not.toContain(fixtureKey);
  expect(rendered).not.toContain("PRIVATE_EXTERNAL");
  expect(JSON.stringify(app.storage())).not.toContain(fixtureKey);
  expect(app.clipboard()).toBe("unchanged");
  for (const key of ["tests", "discoveries", "channelWrites", "caInits"]) {
    expect(app.storage()[`fixture.${key}`]).toBeUndefined();
  }
  expect(app.requests()).toHaveLength(0);
  expect(app.openedUrls()).toHaveLength(0);
}

function checkLayout(app: App, selectors: string[]) {
  for (const selector of selectors) expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
  expect(app.texts().join(" ")).not.toContain("%{");
  expect(app.texts().join(" ")).not.toContain("external.");
}

async function edit(app: App, port = "") {
  await app.press("external-open");
  expect(app.value("external-key")).toBe("");
  expect(app.value("external-port")).toBe("");
  expect(app.enabled("external-start")).toBe(false);
  if (port) await app.type("external-port", port);
  await app.paste("external-key", { text: fixtureKey });
  expect(app.enabled("external-start")).toBe(true);
  checkPrivate(app);
}

test("external API requires a valid independent key when none is saved and validates nonprivileged decimal ports", async () => {
  const app = await desktop();
  await app.press("external-open");
  for (const text of [fixtureKey.slice(1), fixtureKey.repeat(4) + "z", fixtureKey + " ", fixtureKey + "+", fixtureKey + "中"]) {
    await app.paste("external-key", { text });
    expect(app.enabled("external-start")).toBe(false);
    await app.clear("external-key");
  }
  await app.paste("external-key", { text: fixtureKey.repeat(4) });
  expect(app.enabled("external-start")).toBe(true);
  for (const text of ["0", "1023", "65536", "-1024", "1e4", "1024.0", "８０８０"]) {
    await app.paste("external-port", { text });
    expect(app.enabled("external-start")).toBe(false);
    await app.clear("external-port");
  }
  for (const port of ["1024", "65535"]) {
    await app.type("external-port", port);
    expect(app.enabled("external-start")).toBe(true);
    await app.clear("external-port");
  }
  await app.press("external-cancel");
  expect(app.storage()["fixture.externalConfigs"]).toBeUndefined();
  checkPrivate(app);
});

test("reconfiguring or re-enabling pre-fills saved port and retains saved system-credential key when left blank", async () => {
  const app = await desktop();
  await edit(app, "12345");
  await app.press("external-start");
  if (app.layout("external-card")?.clipped) await app.scroll("settings-scroll", 10_000);
  expect(app.accessibility("external-address")?.name).toBe("http://127.0.0.1:12345/byok/v1");
  expect(app.shows("external-configure")).toBe(true);
  expect(app.shows("external-stop")).toBe(true);

  // Reconfigure port while keeping saved key (blank key input)
  await app.press("external-configure");
  expect(app.value("external-port")).toBe("12345");
  expect(app.value("external-key")).toBe("");
  expect(app.enabled("external-start")).toBe(true);
  await app.clear("external-port");
  await app.type("external-port", "23456");
  await app.press("external-start");
  expect(app.accessibility("external-address")?.name).toBe("http://127.0.0.1:23456/byok/v1");

  // Stop keeps saved port and key so re-enabling requires no new key
  await app.press("external-stop");
  expect(app.accessibility("external-state")?.name).toBe("Off");
  expect(app.shows("external-address")).toBe(false);
  expect(app.shows("external-open")).toBe(true);

  await app.press("external-open");
  expect(app.value("external-port")).toBe("23456");
  expect(app.value("external-key")).toBe("");
  expect(app.enabled("external-start")).toBe(true);
  await app.press("external-start");
  expect(app.accessibility("external-address")?.name).toBe("http://127.0.0.1:23456/byok/v1");
  expect(JSON.parse(app.storage()["fixture.externalConfigs"])).toEqual([
    { enabled: true, port: 12345, hasKey: true },
    { enabled: true, port: 23456, hasKey: false },
    { enabled: false, port: 23456, hasKey: false },
    { enabled: true, port: 23456, hasKey: false },
  ]);
  checkPrivate(app);
});

test("auto-start failure displays a localized error alert right on the card and allows changing port or stopping", async () => {
  const app = await desktop({
    storage: {
      "fixture.externalApi": JSON.stringify({
        enabled: true,
        running: false,
        stopping: false,
        configuredPort: 54321,
        listeningPort: null,
        hasApiKey: true,
        error: "external port unavailable",
      }),
    },
  });
  expect(app.accessibility("external-state")?.name).toBe("Error");
  expect(app.accessibility("external-card-error")?.role).toBe("alert");
  expect(app.accessibility("external-card-error")?.name).toBe("This port is unavailable. Choose a different port or leave it blank.");
  expect(app.shows("external-configure")).toBe(true);
  expect(app.shows("external-stop")).toBe(true);

  await app.press("external-configure");
  expect(app.value("external-port")).toBe("54321");
  expect(app.enabled("external-start")).toBe(true);
  await app.clear("external-port");
  await app.press("external-start");
  expect(app.shows("external-card-error")).toBe(false);
  expect(app.accessibility("external-state")?.name).toBe("Running");
  expect(app.accessibility("external-address")?.name).toBe("http://127.0.0.1:49221/byok/v1");
  checkPrivate(app);
});

test("an unrelated event preserves the draft but closing the dialog or window discards it", async () => {
  const app = await desktop();
  await edit(app, "12345");
  const reads = Number(app.storage()["fixture.reads"]);
  await app.host.send("changeChannel", { id: "south" });
  expect(Number(app.storage()["fixture.reads"])).toBeGreaterThan(reads);
  expect(app.value("external-port")).toBe("12345");
  expect(app.enabled("external-start")).toBe(true);
  await app.keyboard.press("escape");
  expect(app.shows("external-dialog")).toBe(false);
  await edit(app, "54321");
  await app.window("main").pressClose();
  await app.reopen();
  await settings(app);
  await edit(app);
  await app.press("external-cancel");
  expect(app.storage()["fixture.externalConfigs"]).toBeUndefined();
  expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
  checkPrivate(app);
});

test("a bind failure clears only the key and requires a fresh confirmation", async () => {
  const app = await desktop({ storage: { "fixture.externalStartError": "external port unavailable" } });
  await edit(app, "12345");
  await app.press("external-start");
  expect(app.accessibility("external-error")?.name).toBe("This port is unavailable. Choose a different port or leave it blank.");
  expect(app.value("external-port")).toBe("12345");
  expect(app.value("external-key")).toBe("");
  expect(app.enabled("external-start")).toBe(false);
  checkPrivate(app);
  await app.clear("external-port");
  await app.paste("external-key", { text: fixtureKey });
  expect(JSON.parse(app.storage()["fixture.externalConfigs"])).toEqual([{ enabled: true, port: 12345, hasKey: true }]);
  await app.press("external-start");
  expect(JSON.parse(app.storage()["fixture.externalConfigs"])).toEqual([
    { enabled: true, port: 12345, hasKey: true },
    { enabled: true, port: 0, hasKey: true },
  ]);
  expect(app.shows("external-error")).toBe(false);
  expect(app.shows("external-key")).toBe(false);
  expect(app.accessibility("external-address")?.name).toBe("http://127.0.0.1:49221/byok/v1");
  checkPrivate(app);
});

test("starting and stopping are independent of Cursor and survive closing the management window", async () => {
  const app = await desktop({ storage: { "fixture.observed": "editor" } });
  await edit(app, "65535");
  await app.press("external-start");
  expect(app.accessibility("cursor-toggle")?.checked).toBe("true");
  expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
  await app.press("cursor-toggle");
  await app.window("main").pressClose();
  await app.reopen();
  await settings(app);
  expect(app.accessibility("external-address")?.name).toBe("http://127.0.0.1:65535/byok/v1");
  expect(app.clipboard()).toBe("unchanged");
  await app.press("external-copy");
  expect(app.accessibility("external-copy")?.selected).toBe(true);
  expect(app.accessibility("external-copy-hint")?.name).toContain("⌘C");
  expect(app.clipboard()).toBe("unchanged");
  await app.press("external-stop");
  expect(JSON.parse(app.storage()["fixture.externalConfigs"])).toEqual([
    { enabled: true, port: 65535, hasKey: true },
    { enabled: false, port: 65535, hasKey: false },
  ]);
  expect(JSON.parse(app.storage()["fixture.cursorWrites"])).toEqual([false]);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  expect(app.shows("external-address")).toBe(false);
  checkPrivate(app);
});

test("a listener appearing while editing clears and invalidates the start draft", async () => {
  const app = await desktop();
  await edit(app, "12345");
  await app.host.send("replaceExternalApi", { port: 43210 });
  expect(app.value("external-key")).toBe("");
  expect(app.enabled("external-key")).toBe(false);
  expect(app.enabled("external-start")).toBe(false);
  expect(app.accessibility("external-error")?.role).toBe("alert");
  await app.press("external-cancel");
  expect(app.accessibility("external-address")?.name).toBe("http://127.0.0.1:43210/byok/v1");
  expect(app.storage()["fixture.externalConfigs"]).toBeUndefined();
  checkPrivate(app);
});

test("a reopened window blocks conflicting commands while a stop drains", async () => {
  const app = await desktop({ holdExternalStop: true });
  await edit(app);
  await app.press("external-start");
  await app.press("external-stop");
  await app.window("main").pressClose();
  await app.reopen();
  await settings(app);
  expect(app.accessibility("external-state")?.name).toBe("Stopping…");
  expect(app.enabled("external-stop")).toBe(false);
  expect(app.enabled("external-configure")).toBe(false);
  expect(app.shows("external-open")).toBe(false);
  await app.host.send("releaseExternalStop");
  expect(app.accessibility("external-state")?.name).toBe("Off");
  expect(app.enabled("external-open")).toBe(true);
  checkPrivate(app);
});

test("unexpected native start and stop errors reveal no private detail and never retry automatically", async () => {
  const app = await desktop({ storage: {
    "fixture.externalStartError": "PRIVATE_EXTERNAL_START", "fixture.externalStopError": "PRIVATE_EXTERNAL_STOP",
  } });
  await edit(app);
  await app.press("external-start");
  await app.wait(1000);
  expect(app.accessibility("external-error")?.role).toBe("alert");
  expect(app.value("external-key")).toBe("");
  checkPrivate(app);
  await app.paste("external-key", { text: fixtureKey });
  await app.press("external-start");
  if (app.layout("external-card")?.clipped) await app.scroll("settings-scroll", 10_000);
  await app.press("external-stop");
  await app.wait(1000);
  expect(app.accessibility("external-card-error")?.role).toBe("alert");
  expect(JSON.parse(app.storage()["fixture.externalConfigs"])).toEqual([
    { enabled: true, port: 0, hasKey: true },
    { enabled: true, port: 0, hasKey: true },
    { enabled: false, port: 0, hasKey: false },
  ]);
  checkPrivate(app);
});

test("API state, disclosure, address, configure and stop fit all three minimum windows", async () => {
  for (const [locale, off, running, start, configure, stop] of [
    ["zh-CN", "已关闭", "运行中", "确认启动", "设置", "停止"],
    ["en-US", "Off", "Running", "Start API", "Configure", "Stop"],
    ["pt-BR", "Desativada", "Em execução", "Iniciar API", "Configurar", "Parar"],
  ]) {
    const app = await desktop({ locale });
    expect(app.accessibility("external-state")?.name).toBe(off);
    checkLayout(app, ["external-state", "external-open"]);
    await edit(app);
    expect(app.accessibility("external-start")?.name).toBe(start);
    expect(app.accessibility("external-disclosure")?.name?.toLowerCase()).not.toContain("plugin");
    expect(app.accessibility("external-disclosure")?.name).not.toContain("插件");
    checkLayout(app, ["external-port", "external-key", "external-start", "external-cancel", "external-disclosure", "external-lifetime"]);
    await app.press("external-start");
    if (app.layout("external-card")?.clipped) await app.scroll("settings-scroll", 10_000);
    expect(app.accessibility("external-state")?.name).toBe(running);
    expect(app.accessibility("external-configure")?.name).toBe(configure);
    expect(app.accessibility("external-stop")?.name).toBe(stop);
    checkLayout(app, ["external-state", "external-address", "external-copy", "external-configure", "external-stop", "external-routes"]);
    await app.press("external-stop");
    expect(app.accessibility("external-state")?.name).toBe(off);
    checkPrivate(app);
  }
});

test("reconfiguring into a bind failure keeps the port error editable and never shows Off while enabled", async () => {
  const app = await desktop({
    storage: {
      "fixture.externalApi": JSON.stringify({
        enabled: true, running: true, stopping: false, configuredPort: 12345, listeningPort: 12345, hasApiKey: true, error: null,
      }),
      "fixture.externalStopOnFail": "yes",
      "fixture.externalStartError": "external port unavailable",
    },
  });
  await app.press("external-copy");
  await app.hover("external-copy");
  expect(app.accessibility("external-copy")?.selected).toBe(true);
  expect(app.viewStyle("external-copy")?.backgroundColor).toBe("#e6f5efff");

  await app.press("external-configure");
  await app.clear("external-port");
  await app.type("external-port", "54321");
  await app.press("external-start");
  expect(app.accessibility("external-error")?.name).toBe("This port is unavailable. Choose a different port or leave it blank.");
  expect(app.enabled("external-port")).toBe(true);
  expect(app.enabled("external-key")).toBe(true);
  expect(app.value("external-port")).toBe("54321");

  // Even if closed right now (enabled && !running && !stopping && error === null), header reports Error rather than Off.
  await app.press("external-cancel");
  expect(app.accessibility("external-state")?.name).toBe("Error");
  expect(app.shows("external-configure")).toBe(true);
  expect(app.shows("external-stop")).toBe(true);

  await app.press("external-configure");
  await app.clear("external-port");
  expect(app.enabled("external-start")).toBe(true);
  await app.press("external-start");
  expect(app.accessibility("external-state")?.name).toBe("Running");
  expect(app.accessibility("external-address")?.name).toBe("http://127.0.0.1:49221/byok/v1");
  checkPrivate(app);
});

test("a stop failure clears once the API becomes inactive, and a running model test disables configure while allowing stop", async () => {
  const app = await desktop({
    storage: {
      "fixture.slow": "yes",
      "fixture.externalApi": JSON.stringify({
        enabled: true, running: true, stopping: false, configuredPort: 12345, listeningPort: 12345, hasApiKey: true, error: null,
      }),
      "fixture.externalStopError": "PRIVATE_EXTERNAL_STOP",
    },
  });
  await app.press("external-stop");
  expect(app.accessibility("external-card-error")?.role).toBe("alert");
  await app.host.send("replaceExternalApi", { enabled: false, running: false, stopping: false, listeningPort: null });
  expect(app.accessibility("external-state")?.name).toBe("Off");
  expect(app.shows("external-card-error")).toBe(false);

  // Restore running API and start a slow model test: configure must be disabled, stop must stay enabled.
  const tall = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 1120, height: 1800, locale: "en-US", clock: {}, clipboard: "unchanged",
    storage: {
      "fixture.slow": "yes",
      "fixture.externalApi": JSON.stringify({
        enabled: true, running: true, stopping: false, configuredPort: 12345, listeningPort: 12345, hasApiKey: true, error: null,
      }),
    },
  });
  await tall.press("nav-settings");
  await tall.press("settings-test");
  await tall.press("settings-send");
  expect(tall.shows("settings-stop")).toBe(true);
  expect(tall.enabled("external-configure")).toBe(false);
  expect(tall.enabled("external-stop")).toBe(true);
  await tall.press("external-stop");
  expect(tall.accessibility("external-state")?.name).toBe("Off");
  await tall.wait(2100);
  expect(tall.enabled("external-open")).toBe(true);
});
