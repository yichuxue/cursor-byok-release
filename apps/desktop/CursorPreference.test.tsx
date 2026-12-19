import { expect, open, test } from "nsh/test";

function desktop(storage: Record<string, string>, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale, clock: {}, storage });
}

test("an unsaved off preference stays retryable after a stopped gateway reports off", async () => {
  const app = await desktop({ "fixture.observed": "editor", "fixture.disableFailure": "off", "fixture.slowDisable": "yes" });
  await app.press("cursor-toggle");
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Off");
  expect(app.accessibility("desktop-error")?.role).toBe("alert");
  expect(app.texts().join(" ")).not.toContain("PRIVATE_CURSOR_DISABLE_ERROR");
  await app.press("refresh");
  await app.press("nav-models");
  await app.press("models-set-default-beta");
  await app.window("main").pressClose();
  await app.reopen();
  expect(app.shows("cursor-retry-disable")).toBe(true);
  expect(JSON.parse(app.storage()["fixture.cursorWrites"])).toEqual([false]);
  await app.press("cursor-retry-disable");
  expect(app.enabled("cursor-retry-disable")).toBe(false);
  expect(app.enabled("cursor-toggle")).toBe(false);
  await app.wait(800);
  expect(JSON.parse(app.storage()["fixture.cursorWrites"])).toEqual([false, false]);
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.shows("cursor-retry-disable")).toBe(false);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  expect(app.storage()["fixture.starts"]).toBe("1");
});

test("a failed disable keeps the reported state and warning visible in all three minimum windows", async () => {
  for (const [locale, warning, retry] of [
    ["zh-CN", "未能保存关闭设置，重启后本地推理可能重新开启。", "重试关闭"],
    ["en-US", "Could not save the off setting. Local inference may be enabled again after a restart.", "Retry turning off"],
    ["pt-BR", "Não foi possível salvar a desativação. A inferência local pode voltar a ser ativada após reiniciar.", "Tentar desativar novamente"],
  ]) {
    const app = await desktop({ "fixture.observed": "editor", "fixture.disableFailure": "on" }, locale);
    await app.press("cursor-toggle");
    expect(app.accessibility("cursor-toggle")?.checked).toBe("true");
    expect(app.texts()).toContain(warning);
    expect(app.accessibility("cursor-retry-disable")?.name).toBe(retry);
    for (const selector of ["cursor-retry-disable", "desktop-error", "cursor-toggle"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    await app.press("cursor-retry-disable");
    expect(app.shows("desktop-error")).toBe(false);
    expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
    expect(JSON.parse(app.storage()["fixture.cursorWrites"])).toEqual([false, false]);
  }
});

test("a successful retry keeps the stale on switch locked until the off snapshot arrives", async () => {
  const app = await desktop({ "fixture.live": "yes", "fixture.disableFailure": "on", "fixture.slowSnapshot": "3" });
  await app.press("cursor-toggle");
  await app.press("cursor-retry-disable");
  expect(app.storage()["fixture.reads"]).toBe("3");
  expect(app.shows("cursor-retry-disable")).toBe(false);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("true");
  expect(app.enabled("cursor-toggle")).toBe(false);
  await app.wait(700);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  expect(app.enabled("cursor-toggle")).toBe(true);
  expect(JSON.parse(app.storage()["fixture.cursorWrites"])).toEqual([false, false]);
});

test("a failed enable is not an unsaved disable and never retries on its own", async () => {
  const app = await desktop({ "fixture.cursorFailure": "yes" });
  await app.press("cursor-toggle");
  await app.wait(1100);
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.shows("cursor-retry-disable")).toBe(false);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("false");
  await app.press("refresh");
  await app.window("main").pressClose();
  await app.reopen();
  expect(JSON.parse(app.storage()["fixture.cursorWrites"])).toEqual([true]);
});

test("a new explicit enable supersedes an unsaved disable without replaying it", async () => {
  const app = await desktop({ "fixture.observed": "editor", "fixture.disableFailure": "off" });
  await app.press("cursor-toggle");
  expect(app.shows("cursor-retry-disable")).toBe(true);
  await app.press("cursor-toggle");
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.accessibility("cursor-toggle")?.checked).toBe("true");
  expect(JSON.parse(app.storage()["fixture.cursorWrites"])).toEqual([false, true]);
});
