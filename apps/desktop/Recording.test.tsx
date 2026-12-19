import { expect, open, test, type App } from "nsh/test";

function desktop(storage: Record<string, string> = {}, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, clock: {}, locale, storage });
}

async function settings(app: App) {
  await app.press("nav-settings");
  const offset = app.layout("recording-panel")!.y - app.layout("settings-scroll")!.y;
  if (offset > 1) await app.scroll("settings-scroll", offset);
}

function check(app: App, reads: number, writes: number) {
  expect(Number(app.storage()["fixture.recordingReads"] ?? 0)).toBe(reads);
  expect(Number(app.storage()["fixture.recordingWrites"] ?? 0)).toBe(writes);
  for (const key of ["cleanupRequests", "storageQuery", "tests", "exportQuery", "diagnosticDialog", "cursorWrites"]) {
    expect(app.storage()[`fixture.${key}`]).toBeUndefined();
  }
  expect(app.requests()).toHaveLength(0);
  expect(app.openedUrls()).toHaveLength(0);
  expect(app.dialogs()).toHaveLength(0);
  expect(app.texts().join(" ")).not.toContain("PRIVATE_");
  expect(JSON.stringify(app.accessibility())).not.toContain("PRIVATE_");
}

test("detailed logging defaults to off and checks only on settings entry or explicit refresh", async () => {
  const app = await desktop();
  check(app, 0, 0);
  await settings(app);
  expect(app.accessibility("recording-status")?.name).toContain("Detailed logging is off.");
  expect(app.accessibility("recording-status")?.name).toContain("status and known usage for local model calls");
  expect(app.accessibility("recording-status")?.name).toContain("no new official Cursor traces");
  expect(app.shows("recording-disable")).toBe(false);
  expect(app.shows("recording-confirm")).toBe(false);
  expect(app.texts().join(" ")).toContain("Existing records may contain request and response bodies.");
  await app.press("refresh");
  await app.wait(1200);
  check(app, 1, 0);
  await app.press("recording-refresh");
  check(app, 2, 0);
});

test("turning logging off requires confirmation and leaves the history preview separate", async () => {
  const app = await desktop({ "fixture.detailedLogging": "yes" });
  await settings(app);
  expect(app.accessibility("recording-status")?.name).toContain("Detailed logging is on.");
  expect(app.accessibility("recording-status")?.name).toContain("trace requests to Cursor’s official service");
  await app.press("recording-disable");
  expect(app.texts().join(" ")).toContain("stop saving request and response bodies for new calls and creating official Cursor traces");
  expect(app.texts().join(" ")).toContain("status and known usage for local model calls");
  expect(app.texts().join(" ")).toContain("Calls in progress keep their original setting. Existing records stay intact.");
  await app.keyboard.press("escape");
  expect(app.shows("recording-dialog")).toBe(false);
  await app.press("recording-disable");
  await app.press("recording-cancel");
  check(app, 1, 0);
  expect(app.storage()["fixture.detailedLogging"]).toBe("yes");
  await app.press("recording-disable");
  await app.press("recording-confirm");
  expect(app.shows("recording-dialog")).toBe(false);
  expect(app.shows("recording-disable")).toBe(false);
  expect(app.accessibility("recording-status")?.name).toContain("Detailed logging is off.");
  expect(app.storage()["fixture.detailedLogging"]).toBe("no");
  await app.press("recording-refresh");
  check(app, 2, 1);
});

test("a failed read never implies that logging is off and offers only a read retry", async () => {
  const app = await desktop({ "fixture.detailedLogging": "yes", "fixture.recordingReadFailure": "yes" });
  await settings(app);
  expect(app.accessibility("recording-status")?.role).toBe("alert");
  expect(app.accessibility("recording-refresh")?.name).toBe("Retry");
  expect(app.shows("recording-disable")).toBe(false);
  await app.wait(1000);
  check(app, 1, 0);
  await app.press("recording-refresh");
  expect(app.enabled("recording-disable")).toBe(true);
  expect(app.accessibility("recording-refresh")?.name).toBe("Refresh");
  check(app, 2, 0);
});

test("a failed write hides the outdated setting and retry reads without repeating the change", async () => {
  const app = await desktop({ "fixture.detailedLogging": "yes", "fixture.recordingWriteFailure": "yes" });
  await settings(app);
  await app.press("recording-disable");
  await app.press("recording-confirm");
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.accessibility("recording-status")?.role).toBe("alert");
  expect(app.texts().join(" ")).toContain("Retry only checks the current setting.");
  expect(app.shows("recording-disable")).toBe(false);
  expect(app.accessibility("recording-refresh")?.name).toBe("Retry");
  await app.wait(1200);
  check(app, 1, 1);
  await app.press("recording-refresh");
  expect(app.enabled("recording-disable")).toBe(true);
  check(app, 2, 1);
  await app.press("recording-disable");
  await app.press("recording-confirm");
  expect(app.accessibility("recording-status")?.name).toContain("Detailed logging is off.");
  check(app, 2, 2);
});

test("one pending change blocks repeated confirmation and a reopened window waits for the result", async () => {
  const app = await desktop({ "fixture.detailedLogging": "yes", "fixture.slowRecording": "hold" });
  await settings(app);
  await app.press("recording-disable");
  await app.press("recording-confirm");
  expect(app.enabled("recording-confirm")).toBe(false);
  expect(app.enabled("recording-cancel")).toBe(false);
  await app.keyboard.press("escape");
  await app.press("recording-backdrop", { position: { x: 8, y: 8 } });
  expect(app.shows("recording-saving")).toBe(true);
  await app.window("main").pressClose();
  await app.reopen();
  await settings(app);
  expect(app.storage()["fixture.detailedLogging"]).toBe("yes");
  expect(app.shows("recording-confirm")).toBe(false);
  expect(app.enabled("recording-refresh")).toBe(false);
  check(app, 1, 1);
  await app.host.send("releaseRecording");
  expect(app.storage()["fixture.detailedLogging"]).toBe("no");
  expect(app.enabled("recording-refresh")).toBe(true);
  expect(app.accessibility("recording-status")?.name).toContain("Detailed logging is off.");
  check(app, 2, 1);
});

test("closing before confirmation discards consent and a background write failure stays visible", async () => {
  const app = await desktop({ "fixture.detailedLogging": "yes", "fixture.slowRecording": "yes", "fixture.recordingWriteFailure": "yes" });
  await settings(app);
  await app.press("recording-disable");
  await app.window("main").pressClose();
  await app.reopen();
  await settings(app);
  expect(app.shows("recording-dialog")).toBe(false);
  check(app, 2, 0);
  await app.press("recording-disable");
  await app.press("recording-confirm");
  await app.window("main").pressClose();
  await app.wait(800);
  await app.reopen();
  expect(app.shows("desktop-error")).toBe(true);
  await settings(app);
  expect(app.enabled("recording-disable")).toBe(true);
  check(app, 3, 1);
});

test("all three languages explain the historical risk and the scope at minimum size", async () => {
  for (const [locale, disable, preview, confirm, service, usage, privacy] of [
    ["zh-CN", "关闭详细记录", "预览影响", "确认关闭", "Cursor 官方", "状态和已知用量",
      "调用明细可显示接收方、调用 ID 和会话 ID 等元数据，不展示请求正文或密钥。"],
    ["en-US", "Turn off detailed logging", "Preview impact", "Turn off", "Cursor", "status and known usage",
      "The request log can show metadata including the destination, call ID and session ID. It hides request bodies and API keys."],
    ["pt-BR", "Desativar registro detalhado", "Ver impacto", "Desativar", "serviço oficial do Cursor", "status e o uso conhecido",
      "O registro de solicitações pode exibir metadados como o destino e os IDs da chamada e da sessão. Não exibe o corpo das solicitações nem as chaves de API."],
  ]) {
    const app = await desktop({ "fixture.detailedLogging": "yes" }, locale);
    await settings(app);
    expect(app.accessibility("recording-disable")?.name).toBe(disable);
    expect(app.accessibility("recording-status")?.name).toContain(service);
    expect(app.accessibility("recording-history")?.name).toContain(preview);
    for (const selector of ["recording-title", "recording-status", "recording-refresh", "recording-disable", "recording-history"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    await app.press("recording-disable");
    expect(app.accessibility("recording-confirm")?.name).toBe(confirm);
    expect(app.texts().join(" ")).toContain(service);
    expect(app.texts().join(" ")).toContain(usage);
    for (const selector of ["recording-impact", "recording-confirm", "recording-cancel"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.texts().join(" ")).not.toContain("%{");
    expect(app.texts().join(" ")).not.toContain("recording.");
    await app.press("recording-cancel");
    await app.scroll("settings-scroll", 2000);
    expect(app.layout(`text:${privacy}`)).toMatchObject({ hidden: false, clipped: false });
    check(app, 1, 0);
  }
});
