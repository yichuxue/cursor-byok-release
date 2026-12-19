import { expect, open, test, type App } from "nsh/test";
import manifest from "./nsh.json";
import { isInstalledBuild } from "./src/shell/Build";

function installed(params: Record<string, number | boolean> = {}, locale = "en-US") {
  return open("./src/fixtures/LaunchAtLogin.tsx", {
    platform: "macos", width: 820, height: 558, clock: {}, locale, host: { params },
  });
}

function check(app: App, enabled: boolean, reads: number, writes: boolean[]) {
  expect(app.accessibility("login-toggle")?.checked).toBe(String(enabled));
  expect(app.storage().reads).toBe(String(reads));
  expect(JSON.parse(app.storage().writes ?? "[]")).toEqual(writes);
  expect(app.requests()).toHaveLength(0);
  expect(app.openedUrls()).toHaveLength(0);
}

function pending(app: App, reads: number) {
  check(app, false, reads, [true]);
  expect(app.enabled("login-toggle")).toBe(false);
  expect(app.enabled("login-refresh")).toBe(true);
  expect(app.accessibility("login-dismiss")?.name).toBe("Stop waiting");
  expect(app.texts()).toContain("Check Login Items in System Settings, then refresh. Stopping the wait won’t withdraw your request.");
}

test("only the installed release can manage login items and use the installed database label", () => {
  expect(isInstalledBuild({ id: manifest.id, development: false })).toBe(true);
  expect(isInstalledBuild({ id: manifest.id, development: true })).toBe(false);
  for (const id of ["dev.cursorbyok.desktop.preview", "other", null]) {
    expect(isInstalledBuild({ id, development: false })).toBe(false);
  }
});

test("development settings explain why login items cannot be changed", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale: "en-US", clock: {} });
  await app.press("nav-settings");
  const offset = app.layout("login-panel")!.y - app.layout("settings-scroll")!.y;
  if (offset > 1) await app.scroll("settings-scroll", offset);
  expect(app.texts()).toContain("Use the installed app to manage login items.");
  expect(app.shows("login-toggle")).toBe(false);
  expect(app.shows("login-refresh")).toBe(false);
  expect(app.shows("login-dismiss")).toBe(false);
});

test("the setting reads only on entry or explicit refresh and verifies each requested change", async () => {
  const app = await installed();
  check(app, false, 1, []);
  await app.host.send("system", true);
  await app.wait(3000);
  check(app, false, 1, []);
  await app.press("login-refresh");
  check(app, true, 2, []);
  await app.press("login-toggle");
  check(app, false, 3, [false]);
  await app.press("login-toggle");
  check(app, true, 4, [false, true]);
  await app.window("main").pressClose();
  await app.host.send("system", false);
  await app.reopen();
  check(app, false, 5, [false, true]);
});

test("pending approval survives refresh, navigation and reopen without retrying the write", async () => {
  const app = await installed({ ignoreWrite: 1 });
  await app.press("login-toggle");
  pending(app, 2);
  await app.press("login-refresh");
  pending(app, 3);
  await app.host.send("showSettings", false);
  expect(app.shows("login-panel")).toBe(false);
  await app.host.send("showSettings", true);
  pending(app, 4);
  await app.window("main").pressClose();
  await app.reopen();
  pending(app, 5);
  await app.host.send("system", true);
  await app.wait(2000);
  pending(app, 5);
  await app.press("login-refresh");
  check(app, true, 6, [true]);
  expect(app.shows("login-status")).toBe(false);
  expect(app.shows("login-dismiss")).toBe(false);
  await app.host.send("system", false);
  await app.press("login-refresh");
  check(app, false, 7, [true]);
  expect(app.enabled("login-toggle")).toBe(true);
});

test("a failed readback preserves approval tracking until dismissed without system changes", async () => {
  const app = await installed({ ignoreWrite: 1, failRead: 2 });
  await app.press("login-toggle");
  expect(app.shows("login-toggle")).toBe(false);
  expect(app.shows("login-dismiss")).toBe(false);
  expect(app.accessibility("login-refresh")?.name).toBe("Retry");
  await app.press("login-refresh");
  pending(app, 3);
  await app.press("login-dismiss");
  check(app, false, 3, [true]);
  expect(app.enabled("login-toggle")).toBe(true);
  expect(app.shows("login-status")).toBe(false);
  expect(app.shows("login-dismiss")).toBe(false);
  await app.window("main").pressClose();
  await app.reopen();
  check(app, false, 4, [true]);
  expect(app.enabled("login-toggle")).toBe(true);
  await app.press("login-toggle");
  check(app, true, 5, [true, true]);
});

test("pending approval follows an in-flight enable into a reopened window", async () => {
  const app = await installed({ slowWrite: 1, ignoreWrite: 1 });
  await app.press("login-toggle");
  await app.window("main").pressClose();
  await app.reopen();
  expect(app.enabled("login-refresh")).toBe(false);
  await app.wait(1200);
  pending(app, 2);
});

test("a stale positive read cannot clear a newer pending request", async () => {
  const app = await installed({ enabled: true, slowRead: 1, ignoreWrite: 1 });
  await app.window("main").pressClose();
  await app.host.send("system", false);
  await app.reopen();
  check(app, false, 2, []);
  await app.press("login-toggle");
  pending(app, 3);
  await app.wait(1200);
  await app.press("login-refresh");
  pending(app, 4);
});

test("a rejected enable request never starts approval tracking", async () => {
  const app = await installed({ failWrite: 1 });
  await app.press("login-toggle");
  check(app, false, 2, [true]);
  expect(app.accessibility("login-status")?.role).toBe("alert");
  await app.press("login-refresh");
  check(app, false, 3, [true]);
  expect(app.shows("login-dismiss")).toBe(false);
  expect(app.enabled("login-toggle")).toBe(true);
});

test("rejected writes and ineffective disables preserve the actual value and never expose system errors", async () => {
  for (const mode of ["failWrite", "ignoreWrite"]) {
    const app = await installed({ enabled: true, [mode]: 1 });
    await app.press("login-toggle");
    check(app, true, 2, [false]);
    expect(app.accessibility("login-status")?.role).toBe("alert");
    expect(app.accessibility("login-refresh")?.name).toBe("Retry");
    expect(app.texts().join(" ")).not.toContain("PRIVATE_LOGIN_WRITE");
    await app.press("login-refresh");
    check(app, true, 3, [false]);
    await app.press("login-toggle");
    check(app, false, 4, [false, false]);
    expect(app.shows("login-status")).toBe(false);
  }
});

test("failed reads including post-write verification hide unknown values and never repeat the write", async () => {
  for (const failRead of [1, 2]) {
    const app = await installed({ failRead });
    if (failRead === 2) await app.press("login-toggle");
    expect(app.shows("login-toggle")).toBe(false);
    expect(app.accessibility("login-status")?.role).toBe("alert");
    expect(app.texts().join(" ")).not.toContain("PRIVATE_LOGIN_READ");
    await app.press("login-refresh");
    check(app, failRead === 2, failRead + 1, failRead === 2 ? [true] : []);
  }
});

test("rapid switches are blocked through the write and its readback, including across window recreation", async () => {
  for (const mode of ["slowWrite", "slowRead"]) {
    const app = await installed({ [mode]: mode === "slowWrite" ? 1 : 2 });
    await app.press("login-toggle");
    expect(app.enabled("login-toggle")).toBe(false);
    expect(app.enabled("login-refresh")).toBe(false);
    expect(app.texts()).toContain("Updating login setting…");
    await app.window("main").pressClose();
    await app.reopen();
    expect(app.shows("login-toggle")).toBe(false);
    expect(app.enabled("login-refresh")).toBe(false);
    await app.wait(1200);
    check(app, true, 2, [true]);
    expect(app.enabled("login-toggle")).toBe(true);
  }
});

test("a stale first read cannot override a new window's system state", async () => {
  const app = await installed({ slowRead: 1 });
  expect(app.shows("login-toggle")).toBe(false);
  expect(app.texts()).toContain("Checking login setting…");
  await app.window("main").pressClose();
  await app.host.send("system", true);
  await app.reopen();
  check(app, true, 2, []);
  await app.wait(1100);
  check(app, true, 2, []);
});

test("login controls and feedback use all three languages at minimum size", async () => {
  for (const [locale, title] of [["en-US", "Launch at login"], ["zh-CN", "登录时启动"], ["pt-BR", "Iniciar ao fazer login"]]) {
    const app = await installed({ ignoreWrite: 1 }, locale);
    expect(app.accessibility("login-toggle")?.name).toBe(title);
    await app.press("login-toggle");
    for (const selector of ["login-title", "login-toggle", "login-refresh", "login-status", "login-dismiss"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.texts().join(" ")).not.toContain("settings.login");
    expect(app.texts().join(" ")).not.toContain("%{");
  }
});
