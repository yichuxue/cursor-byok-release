import { expect, open, test, type App } from "nsh/test";

const pages = ["models", "settings"] as const;
type Page = (typeof pages)[number];

function desktop(storage: Record<string, string> = {}, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, clock: {}, network: {}, clipboard: "unchanged", storage,
  });
}

function kind(app: App, selected: "text" | "tool") {
  for (const option of ["text", "tool"]) {
    expect(app.accessibility(`test-kind-${option}`)?.checked).toBe(String(selected === option));
  }
}

async function preview(app: App, page: Page) {
  await app.press(page === "models" ? "models-test-alpha" : "settings-test");
  kind(app, "text");
  expect(app.accessibility("test-recipient")?.name).toContain("https://north.invalid");
  expect(app.accessibility("test-confirmation")?.name).not.toContain("byok_probe");
  expect(app.enabled(`${page}-send`)).toBe(true);
}

async function selectTool(app: App) {
  await app.press("test-kind-tool");
  kind(app, "tool");
  expect(app.accessibility("test-confirmation")?.name).toContain("byok_probe({value:42})");
}

function noSend(app: App) {
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  expect(app.storage()["fixture.testKinds"]).toBeUndefined();
  expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
  expect(app.requests()).toEqual([]);
  expect(app.clipboard()).toBe("unchanged");
}

test("switching test kinds and cancelling never sends; reopening starts with text", async () => {
  for (const page of pages) {
    const app = await desktop();
    await app.press(`nav-${page}`);
    await preview(app, page);
    const textNotice = app.accessibility("test-confirmation")?.name;
    await selectTool(app);
    await app.press("test-kind-text");
    kind(app, "text");
    expect(app.accessibility("test-confirmation")?.name).toBe(textNotice);
    await selectTool(app);
    await app.press(page === "models" ? "models-cancel-test" : "settings-cancel");
    expect(app.shows(`${page}-send`)).toBe(false);
    await preview(app, page);
    await selectTool(app);
    await app.window("main").pressClose();
    await app.reopen();
    await app.press(`nav-${page}`);
    expect(app.shows(`${page}-send`)).toBe(false);
    await preview(app, page);
    noSend(app);
  }
});

test("a confirmed tool probe leaves the next test in text mode and keeps its own receipt", async () => {
  for (const page of pages) {
    const app = await desktop();
    await app.press(`nav-${page}`);
    await preview(app, page);
    await selectTool(app);
    noSend(app);
    await app.press(`${page}-send`);
    expect(app.texts()).toContain("Tool test passed");
    await preview(app, page);
    await app.press(page === "models" ? "models-cancel-test" : "settings-cancel");
    await app.press(`${page}-test-details-alpha`);
    expect(app.accessibility("model-test-id")?.name).toBe("model-test-tool-1");
    expect(app.accessibility("model-test-status")?.name).toBe("Tool test passed");
    await app.press("model-test-close");
    await preview(app, page);
    await app.press(`${page}-send`);
    expect(app.texts()).toContain("Test passed");
    expect(app.texts()).not.toContain("Tool test passed");
    await app.press(`${page}-test-details-alpha`);
    expect(app.accessibility("model-test-id")?.name).toBe("test-2");
    expect(app.accessibility("test-metrics-hint")?.name).toContain("Only a text reply was verified");
    expect(JSON.parse(app.storage()["fixture.attemptReads"])).toEqual(["model-test-tool-1", "test-2"]);
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha", "alpha"]);
    expect(JSON.parse(app.storage()["fixture.testKinds"])).toEqual(["tool", "text"]);
    expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
    expect(app.requests()).toEqual([]);
  }
});

test("a tool probe for a non-default model never borrows the default or changes its settings", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.press("models-test-beta");
  kind(app, "text");
  await selectTool(app);
  expect(app.accessibility("test-stable-id")?.name).toBe("Model ID: beta");
  expect(app.accessibility("test-recipient")?.name).toBe("https://south.invalid · South");
  noSend(app);
  await app.press("models-send");
  expect(app.enabled("models-test-details-beta")).toBe(true);
  await app.press("nav-settings");
  expect(app.shows("settings-test-details-alpha")).toBe(false);
  await preview(app, "settings");
  expect(app.accessibility("test-stable-id")?.name).toBe("Model ID: alpha");
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["beta"]);
  expect(JSON.parse(app.storage()["fixture.testKinds"])).toEqual(["tool"]);
  expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
});

test("tool disclosures and results fit the minimum window in three languages without verifying Cursor", async () => {
  for (const [locale, status, title, editor, warning] of [
    ["zh-CN", "工具测试成功", "工具调用测试详情", "待验证", "不执行工具，不验证 Cursor Agent，可能产生费用。"],
    ["en-US", "Tool test passed", "Tool call test details", "Pending", "The tool will not run. This does not verify Cursor Agent. You may be charged."],
    ["pt-BR", "Teste de ferramenta bem-sucedido", "Detalhes do teste de chamada de ferramenta", "Aguardando", "O teste não executa a ferramenta nem verifica o Cursor Agent. Pode haver cobrança."],
  ]) {
    for (const page of pages) {
      const app = await desktop({ "fixture.observed": "none" }, locale);
      const description = app.accessibility("cursor-editor-status")?.description;
      expect(app.accessibility("cursor-editor-status")?.name).toBe(editor);
      expect(app.accessibility("cursor-toggle")?.checked).toBe("true");
      await app.press(`nav-${page}`);
      await preview(app, page);
      await selectTool(app);
      expect(app.accessibility("test-confirmation")?.name).toContain(warning);
      for (const id of ["test-kind-text", "test-kind-tool", "test-recipient", "test-confirmation", `${page}-send`]) {
        expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
      }
      noSend(app);
      await app.press(`${page}-send`);
      expect(app.accessibility("test-status")?.name).toBe(status);
      expect(app.accessibility("cursor-editor-status")).toMatchObject({ name: editor, description });
      await app.press(`${page}-test-details-alpha`);
      expect(app.accessibility("model-test-dialog")?.name).toBe(title);
      expect(app.accessibility("model-test-status")?.name).toBe(status);
      expect(app.accessibility("test-metrics-hint")?.name).toContain("byok_probe({value:42})");
      expect(app.accessibility("test-metrics-hint")?.name).toContain("Cursor Agent");
      for (const id of ["model-test-title", "model-test-status", "test-metrics-hint", "model-test-close"]) {
        expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
      }
      expect(app.texts().join(" ")).not.toContain("%{");
      expect(JSON.parse(app.storage()["fixture.testKinds"])).toEqual(["tool"]);
      expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
      expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
    }
  }
});

test("failure and cancellation preserve distinct tool outcomes without retrying or showing success metrics", async () => {
  for (const page of pages) {
    for (const [flag, result, status] of [["failed", "Tool test failed", "Failed"], ["slow", "Tool test canceled", "Canceled"]]) {
      const app = await desktop({ [`fixture.${flag}`]: "yes" });
      await app.press(`nav-${page}`);
      await preview(app, page);
      await selectTool(app);
      await app.press(`${page}-send`);
      if (flag === "slow") {
        expect(app.texts()).toContain("Testing tool call…");
        expect(app.shows(`${page}-test-details-alpha`)).toBe(false);
        await app.press(`${page}-stop`);
      }
      expect(app.texts()).toContain(result);
      await app.press(`${page}-test-details-alpha`);
      expect(app.accessibility("model-test-id")?.name).toBe("model-test-tool-1");
      expect(app.accessibility("model-test-status")?.name).toBe(result);
      expect(app.shows("model-test-cancelled")).toBe(flag === "slow");
      for (const id of ["test-first-event", "test-output", "test-throughput", "test-metrics-hint"]) expect(app.shows(id)).toBe(false);
      await app.press("model-test-close");
      await app.press(`${page}-test-history-alpha`);
      expect(JSON.parse(app.storage()["fixture.callQuery"])).toMatchObject({ source: "model_test", scope: { modelIds: ["alpha"] } });
      expect(app.accessibility("call-status-model-test-tool-1")?.name).toContain(status);
      await app.press("call-status-model-test-tool-1");
      expect(app.accessibility("call-selection-reason")?.name).toBe("Model specified for the tool call test");
      expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
      expect(JSON.parse(app.storage()["fixture.testKinds"])).toEqual(["tool"]);
      expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
      expect(app.requests()).toEqual([]);
    }
  }
});

test("only changes to the chosen channel expire a pending tool confirmation", async () => {
  for (const page of pages) {
    const app = await desktop();
    await app.press(`nav-${page}`);
    await preview(app, page);
    await selectTool(app);
    await app.host.send("changeChannel", { id: "south" });
    kind(app, "tool");
    expect(app.enabled(`${page}-send`)).toBe(true);
    await app.host.send("changeChannel", { id: "north" });
    expect(app.shows(`${page}-send`)).toBe(false);
    await preview(app, page);
    noSend(app);
  }
});
