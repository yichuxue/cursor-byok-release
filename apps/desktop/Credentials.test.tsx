import { expect, open, test, type App } from "nsh/test";

const unavailable = "credentials unavailable";
const locales = [
  ["zh-CN", "解锁", "访问权限", "不会改用明文"],
  ["en-US", "Unlock", "access permissions", "not be saved in plain text"],
  ["pt-BR", "Desbloqueie", "permissões de acesso", "não serão salvas em texto simples"],
];

function desktop(storage: Record<string, string>, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale, clock: {}, storage });
}

function checkAlert(app: App, selector: string, fragments: string[]) {
  const alert = app.accessibility(selector);
  expect(alert?.role).toBe("alert");
  for (const fragment of fragments) expect(alert?.name).toContain(fragment);
  expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
  for (const raw of [unavailable, "PRIVATE_DETAIL"]) expect(app.texts().join(" ")).not.toContain(raw);
}

test("blocked startup explains system access and never retries on reopen", async () => {
  for (const [locale, ...access] of locales) {
    const app = await desktop({ "fixture.startError": unavailable }, locale);
    checkAlert(app, "desktop-error", access);
    expect(app.shows("cursor-toggle")).toBe(false);
    await app.window("main").pressClose();
    await app.reopen();
    await app.wait(1500);
    checkAlert(app, "desktop-error", access);
    expect(app.storage()["fixture.starts"]).toBe("1");
    expect(app.storage()["fixture.reads"]).toBeUndefined();
    expect(app.storage()["fixture.channelWrites"]).toBeUndefined();
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    await app.press("refresh");
    expect(app.shows("desktop-error")).toBe(false);
    expect(app.storage()["fixture.starts"]).toBe("2");
    expect(app.storage()["fixture.reads"]).toBe("1");
  }
});

test("channel discovery and saving keep drafts and require explicit retries in every language", async () => {
  for (const [locale, ...access] of locales) {
    const app = await desktop({ "fixture.discoverError": unavailable, "fixture.saveError": unavailable }, locale);
    await app.press("nav-models");
    await app.press("channels-edit-south");
    await app.press("channels-fetch");
    checkAlert(app, "channels-fetch-error", access);
    expect(app.accessibility("channels-model-beta-2")?.checked).toBe("true");
    expect(app.storage()["fixture.channelWrites"]).toBeUndefined();
    await app.press("channels-fetch");
    expect(app.shows("channels-fetch-error")).toBe(false);
    await app.press("channels-model-gamma-3");
    await app.press("models-save");
    checkAlert(app, "channels-save-error", access);
    expect(app.shows("desktop-error")).toBe(false);
    expect(app.accessibility("channels-model-gamma-3")?.checked).toBe("true");
    expect(app.enabled("models-save")).toBe(true);
    expect(JSON.parse(app.storage()["fixture.channelWrites"])).toEqual(["south"]);
    await app.press("models-save");
    expect(app.shows("models-row-south-gamma-3")).toBe(true);
    expect(JSON.parse(app.storage()["fixture.channelWrites"])).toEqual(["south", "south"]);
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
});

test("a credential failure after closing the channel editor keeps safe guidance, not the draft or a retry", async () => {
  const app = await desktop({ "fixture.slowChannelWrite": "yes", "fixture.saveError": unavailable });
  await app.press("nav-models");
  await app.press("channels-edit-south");
  await app.press("models-save");
  await app.window("main").pressClose();
  await app.wait(1000);
  await app.reopen();
  checkAlert(app, "desktop-error", ["Unlock", "access permissions"]);
  expect(app.shows("role:dialog")).toBe(false);
  await app.press("refresh");
  expect(app.shows("desktop-error")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.channelWrites"])).toEqual(["south"]);
});

test("model tests explain system access, keep first use accurate and require a fresh confirmation", async () => {
  for (const [locale, ...access] of locales) {
    const app = await desktop({ "fixture.history": "0", "fixture.testError": unavailable }, locale);
    await app.press("overview-setup-action");
    await app.press("models-send");
    checkAlert(app, "test-credential-error", access);
    expect(app.shows("setup-next")).toBe(false);
    await app.press("nav-overview");
    expect(app.accessibility("setup-next")?.name).toContain(access[0]);
    await app.press("nav-settings");
    checkAlert(app, "test-credential-error", access);
    await app.press("settings-test");
    expect(app.shows("test-credential-error")).toBe(false);
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
    await app.press("settings-send");
    expect(app.shows("test-credential-error")).toBe(false);
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha", "alpha"]);
    expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
  }
});

test("unrecognized errors neither surface private details nor match credential guidance by substring", async () => {
  const unknown = `PRIVATE_DETAIL: ${unavailable}`;
  const startup = await desktop({ "fixture.startError": unknown });
  checkAlert(startup, "desktop-error", ["Could not read or upgrade"]);
  const app = await desktop({
    "fixture.discoverError": unknown, "fixture.saveError": `${unavailable}: PRIVATE_DETAIL`, "fixture.testError": unknown,
  });
  await app.press("nav-models");
  await app.press("channels-edit-south");
  await app.press("channels-fetch");
  checkAlert(app, "channels-fetch-error", ["Could not fetch models"]);
  await app.press("models-save");
  checkAlert(app, "channels-save-error", ["Could not save the channel"]);
  expect(app.shows("channels-fetch-error")).toBe(false);
  await app.press("models-cancel");
  await app.press("models-test-beta");
  await app.press("models-send");
  expect(app.storage()["fixture.tests"]).toBe(JSON.stringify(["beta"]));
  expect(app.texts()).toContain("Test failed");
  expect(app.shows("test-credential-error")).toBe(false);
  expect(app.texts().join(" ")).not.toContain("PRIVATE_DETAIL");
});
