import { expect, open, test, type App } from "nsh/test";

async function settings(storage: Record<string, string> = {}, locale = "en-US") {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, clock: {}, storage, network: {},
  });
  await app.press("nav-settings");
  return app;
}

function noRequests(app: App) {
  for (const name of ["tests", "discoveries", "cursorWrites", "caInits"]) {
    expect(app.storage()[`fixture.${name}`]).toBeUndefined();
  }
  expect(app.requests()).toEqual([]);
}

test("the default check uses the current snapshot without polling, testing or verifying the editor", async () => {
  for (const [locale, protocol, credential, pending] of [
    ["zh-CN", "网关支持用此协议处理 Agent 请求", "已配置 API Key · 未验证", "待验证"],
    ["en-US", "Gateway supports this protocol for Agent requests", "API key saved · not verified", "Pending"],
    ["pt-BR", "O gateway aceita este protocolo para solicitações do Agent", "Chave de API salva · não verificada", "Aguardando"],
  ]) {
    const app = await settings({ "fixture.observed": "none", "fixture.cursorAppState": "running" }, locale);
    expect(app.accessibility("preflight-protocol")?.name).toBe(protocol);
    expect(app.accessibility("preflight-grant")?.name).toBe(credential);
    expect(app.accessibility("preflight-scope")?.name).toContain("Cursor Agent");
    for (const selector of ["preflight-scope", "preflight-protocol", "preflight-grant", "settings-test"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    await app.wait(10_000);
    expect(app.storage()["fixture.reads"]).toBe("1");
    expect(app.shows("preflight-edit-channel")).toBe(false);
    expect(app.accessibility("cursor-editor-status")?.name).toBe(pending);
    expect(app.texts().join(" ")).not.toContain("%{");
    noRequests(app);
  }
});

test("a single remaining model is not an implicit default for preflight", async () => {
  const app = await settings({ "fixture.noDefault": "yes", "fixture.testChanged": "removed" });
  for (const step of ["initial", "single", "reopened"]) {
    if (step === "single") await app.wait(600);
    if (step === "reopened") {
      await app.window("main").pressClose();
      await app.reopen();
      await app.press("nav-settings");
    }
    expect(app.shows("preflight-unset")).toBe(true);
    for (const selector of ["preflight-protocol", "preflight-grant", "preflight-edit-channel", "settings-test"]) {
      expect(app.shows(selector)).toBe(false);
    }
  }
  await app.press("settings-models");
  expect(app.shows("models-set-default-beta")).toBe(true);
  expect(app.shows("models-row-alpha")).toBe(false);
  noRequests(app);
});

test("empty settings open channel creation directly, while disabled models lead to existing channels", async () => {
  for (const [locale, add, disabled, manage] of [
    ["zh-CN", "添加渠道", "暂无启用的模型", "管理渠道"],
    ["en-US", "Add channel", "No enabled models", "Manage channels"],
    ["pt-BR", "Adicionar canal", "Nenhum modelo ativo", "Gerenciar canais"],
  ]) {
    const empty = await settings({ "fixture.empty": "yes" }, locale);
    expect(empty.accessibility("settings-models")?.name).toBe(add);
    await empty.press("settings-models");
    expect(empty.shows("channels-name")).toBe(true);
    expect(empty.storage()["fixture.channelWrites"]).toBeUndefined();
    noRequests(empty);

    const app = await settings({ "fixture.noDefault": "yes" }, locale);
    await app.press("settings-models");
    await app.press("models-batch");
    await app.press("batch-select");
    await app.press("batch-save");
    await app.type("models-search", "hidden");
    await app.press("nav-settings");
    expect(app.accessibility("preflight-unset")?.name).toBe(disabled);
    expect(app.accessibility("settings-models")?.name).toBe(manage);
    await app.press("settings-models");
    expect(app.shows("channels-name")).toBe(false);
    expect(app.shows("channels-edit-north")).toBe(true);
    expect(app.shows("channels-edit-south")).toBe(true);
    expect(app.shows("channels-grants-north")).toBe(false);
    expect(app.shows("channels-grants-south")).toBe(false);
    noRequests(app);
  }
});

test("first use and settings open the only blocked channel editor directly without choosing a default", async () => {
  for (const [locale, title, editChannel] of [
    ["zh-CN", "填写渠道 API Key", "编辑渠道"],
    ["en-US", "Add channel API key", "Edit channel"],
    ["pt-BR", "Informar chave de API do canal", "Editar canal"],
  ]) {
    const app = await settings({
      "fixture.history": "0", "fixture.noDefault": "yes", "fixture.testChanged": "removed", "fixture.missingKey": "south",
    }, locale);
    await app.wait(600);
    expect(app.accessibility("settings-models")?.name).toBe(editChannel);
    expect(app.layout("settings-models")).toMatchObject({ hidden: false, clipped: false });
    await app.press("settings-models");
    expect(app.value("models-url")).toBe("https://south.invalid");
    expect(app.value("channels-name")).toBe("South");
    await app.press("models-cancel");
    expect(app.shows("models-no-default")).toBe(true);
    await app.press("nav-overview");
    expect(app.texts()).toContain(title);
    expect(app.layout("overview-setup-action")).toMatchObject({ hidden: false, clipped: false });
    await app.press("overview-setup-action");
    expect(app.value("models-url")).toBe("https://south.invalid");
    await app.press("models-cancel");
    expect(app.shows("models-send")).toBe(false);
    expect(app.enabled("channels-edit-south")).toBe(true);
    expect(app.shows("channels-grants-south")).toBe(false);
    expect(app.shows("models-no-default")).toBe(true);
    expect(app.storage()["fixture.channelWrites"]).toBeUndefined();
    noRequests(app);
  }
});

test("first use respects a blocked default and asks which channel to repair when there is no default", async () => {
  const app = await settings({ "fixture.history": "0", "fixture.missingKey": "north,south" });
  await app.press("nav-overview");
  await app.press("overview-setup-action");
  expect(app.value("models-url")).toBe("https://north.invalid");
  expect(app.value("channels-name")).toBe("North");
  await app.press("models-cancel");
  expect(app.shows("models-default-alpha")).toBe(true);
  await app.press("models-clear-default-alpha");
  await app.press("nav-overview");
  expect(app.texts()).toContain("Manage channels");
  await app.press("overview-setup-action");
  expect(app.shows("models-url")).toBe(false);
  expect(app.shows("models-send")).toBe(false);
  expect(app.shows("models-no-default")).toBe(true);
  expect(app.accessibility("setup-choose")?.name).toContain("Edit the model’s channel");
  expect(app.enabled("channels-edit-north")).toBe(true);
  expect(app.enabled("channels-edit-south")).toBe(true);
  expect(app.shows("channels-grants-north")).toBe(false);
  expect(app.shows("channels-grants-south")).toBe(false);
  await app.press("models-test-beta");
  expect(app.accessibility("test-no-grant")?.name).toBe("No API key is configured for this channel. Edit the channel to add one.");
  expect(app.enabled("models-send")).toBe(false);
  noRequests(app);
});

test("a changed default immediately targets the blocked channel editor and saving a key unblocks testing", async () => {
  const app = await settings({ "fixture.testChanged": "default", "fixture.missingKey": "south" });
  expect(app.enabled("settings-test")).toBe(true);
  await app.press("settings-test");
  await app.wait(600);
  expect(app.shows("settings-send")).toBe(false);
  expect(app.enabled("settings-test")).toBe(false);
  expect(app.accessibility("preflight-grant")?.name).toBe("No API key configured for this channel");
  expect(app.layout("preflight-edit-channel")).toMatchObject({ hidden: false, clipped: false });
  expect(app.accessibility("preflight-edit-channel")?.name).toBe("Edit South");
  await app.press("preflight-edit-channel");
  expect(app.value("models-url")).toBe("https://south.invalid");
  expect(app.value("channels-name")).toBe("South");
  expect(app.value("models-api-key")).toBe("");
  await app.press("models-save");
  expect(app.shows("models-error")).toBe(true);
  expect(app.storage()["fixture.channelWrites"]).toBeUndefined();
  await app.press("models-cancel");
  await app.press("models-reorder");
  await app.press("order-up-beta");
  await app.press("order-save");
  await app.press("nav-settings");
  expect(app.enabled("settings-test")).toBe(false);
  expect(app.accessibility("preflight-edit-channel")?.name).toBe("Edit South");
  await app.press("preflight-edit-channel");
  await app.type("models-api-key", "fixture-restored");
  await app.press("models-save");
  await app.press("nav-settings");
  expect(app.accessibility("preflight-grant")?.name).toBe("API key saved · not verified");
  expect(app.shows("preflight-edit-channel")).toBe(false);
  expect(app.enabled("settings-test")).toBe(true);
  noRequests(app);
});

test("an unassigned default reports an unknown API key status instead of borrowing a matching channel's status", async () => {
  const app = await settings({ "fixture.unassigned": "yes" });
  await app.press("nav-models");
  await app.press("models-set-default-legacy");
  await app.press("nav-settings");
  expect(app.accessibility("preflight-grant")?.name).toBe("Channel API key status unknown");
  expect(app.shows("preflight-edit-channel")).toBe(false);
  expect(app.enabled("settings-test")).toBe(true);
  await app.press("settings-test");
  expect(app.accessibility("test-stable-id")?.name).toBe("Model ID: legacy");
  noRequests(app);
});

test("a protocol change updates Agent support and single-key notes without disabling the separate Gemini text test", async () => {
  const app = await settings();
  await app.press("nav-models");
  await app.press("channels-edit-north");
  expect(app.accessibility("channels-key-note")?.name).toBe("Leave blank to keep the current API key, or enter a new one to replace it.");
  await app.press("models-protocol-gemini");
  expect(app.accessibility("channels-key-note")?.name).toBe("The address or protocol changed. Enter the API key for this destination.");
  await app.type("models-api-key", "fixture-only");
  await app.press("models-save");
  await app.press("nav-settings");
  expect(app.accessibility("preflight-protocol")?.name).toBe("Gateway does not support this protocol for Agent requests");
  expect(app.accessibility("preflight-grant")?.name).toBe("API key saved · not verified");
  await app.press("settings-test");
  expect(app.enabled("settings-send")).toBe(true);
  expect(app.shows("test-confirmation")).toBe(true);
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Off");
  noRequests(app);
});
