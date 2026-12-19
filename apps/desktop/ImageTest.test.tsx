import { expect, open, test, type App } from "nsh/test";

const pages = ["models", "settings"] as const;
type Page = (typeof pages)[number];
const callId = "model-test-image-1";

async function desktop(page: Page, storage: Record<string, string> = {}, locale = "en-US") {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, clock: {}, network: {}, clipboard: "unchanged", storage,
  });
  await app.press(`nav-${page}`);
  return app;
}

async function preview(app: App, page: Page, model = "alpha") {
  await app.press(page === "models" ? `models-test-${model}` : "settings-test");
  expect(app.accessibility("test-kind-text")?.checked).toBe("true");
  expect(app.accessibility("test-kind-image")?.checked).toBe("false");
  expect(app.accessibility("test-confirmation")?.name).not.toContain("PNG");
  await app.press("test-kind-image");
  expect(app.accessibility("test-kind-image")?.checked).toBe("true");
  for (const kind of ["text", "tool"]) expect(app.accessibility(`test-kind-${kind}`)?.checked).toBe("false");
  expect(app.accessibility("test-confirmation")?.name).toContain("PNG");
}

function sends(app: App, model?: string) {
  const storage = app.storage();
  expect(JSON.parse(storage["fixture.tests"] ?? "[]")).toEqual(model ? [model] : []);
  expect(JSON.parse(storage["fixture.testKinds"] ?? "[]")).toEqual(model ? ["image"] : []);
  for (const operation of ["cursorWrites", "discoveries", "defaultClears", "limitsWrites"]) {
    expect(storage[`fixture.${operation}`]).toBeUndefined();
  }
  expect(app.requests()).toEqual([]);
  expect(app.clipboard()).toBe("unchanged");
}

function fits(app: App, ...fields: string[]) {
  for (const field of fields) expect(app.layout(field)).toMatchObject({ hidden: false, clipped: false });
  expect(app.texts().some(text => /\bmodelTest\.[a-z]|%\{/.test(text))).toBe(false);
}

test("selecting an image never sends; canceling or reopening the window restores the text default", async () => {
  for (const page of pages) {
    const app = await desktop(page);
    await preview(app, page);
    await app.press(page === "models" ? "models-cancel-test" : "settings-cancel");
    await preview(app, page);
    await app.window("main").pressClose();
    await app.reopen();
    await app.press(`nav-${page}`);
    expect(app.shows(`${page}-send`)).toBe(false);
    await preview(app, page);
    await app.host.send("changeChannel", { id: "north" });
    expect(app.shows(`${page}-send`)).toBe(false);
    sends(app);
  }
});

test("one approved PNG test verifies only its own reply in all three minimum windows", async () => {
  for (const [locale, label, notice, charge, title, status, scope] of [
    ["zh-CN", "图片输入", "不读取用户文件", "可能产生费用", "图片输入测试详情", "图片测试成功", "仅本次合成 PNG"],
    ["en-US", "Image input", "No user files are read", "You may be charged", "Image input test details", "Image test passed", "this generated PNG only"],
    ["pt-BR", "Entrada de imagem", "não lê seus arquivos", "Pode haver cobrança", "Detalhes do teste de entrada de imagem",
      "Teste de imagem bem-sucedido", "apenas para este PNG gerado"],
  ]) {
    for (const page of pages) {
      const app = await desktop(page, { "fixture.observed": "none" }, locale);
      const editor = app.accessibility("cursor-editor-status")!;
      await preview(app, page);
      expect(app.accessibility("test-kind-image")?.name).toBe(label);
      expect(app.accessibility("test-recipient")?.name).toContain("https://north.invalid");
      for (const text of [notice, charge, "Cursor Agent"]) expect(app.accessibility("test-confirmation")?.name).toContain(text);
      fits(app, "test-kind-text", "test-kind-tool", "test-kind-image", "test-recipient", "test-confirmation", `${page}-send`);
      sends(app);
      await app.press(`${page}-send`);
      expect(app.shows(`${page}-send`)).toBe(false);
      expect(app.accessibility("test-status")?.name).toBe(status);
      expect(app.accessibility("cursor-editor-status")).toMatchObject({ name: editor.name, description: editor.description });
      await app.press(`${page}-test-details-alpha`);
      expect(app.accessibility("model-test-dialog")?.name).toBe(title);
      expect(app.accessibility("model-test-id")?.name).toBe(callId);
      expect(app.accessibility("model-test-status")?.name).toBe(status);
      expect(app.accessibility("test-metrics-hint")?.name).toContain(scope);
      expect(app.accessibility("test-metrics-hint")?.name).toContain("Cursor Agent");
      fits(app, "model-test-title", "model-test-status", "test-metrics-hint", "model-test-close");
      expect(JSON.parse(app.storage()["fixture.attemptReads"])).toEqual([callId]);
      sends(app, "alpha");
    }
  }
});

test("failed and canceled image tests keep the selected model, receipt and history without retries", async () => {
  for (const [page, model, flag, result, status] of [
    ["models", "beta", "failed", "Image test failed", "Failed"],
    ["settings", "alpha", "slow", "Image test canceled", "Canceled"],
  ] as const) {
    const app = await desktop(page, { [`fixture.${flag}`]: "yes" });
    await preview(app, page, model);
    expect(app.accessibility("test-stable-id")?.name).toBe(`Model ID: ${model}`);
    expect(app.accessibility("test-recipient")?.name).toContain(model === "beta" ? "https://south.invalid" : "https://north.invalid");
    sends(app);
    await app.press(`${page}-send`);
    if (flag === "slow") {
      expect(app.shows(`${page}-send`)).toBe(false);
      expect(app.shows(`${page}-test-details-${model}`)).toBe(false);
      await app.press(`${page}-stop`);
      await app.wait(2100);
    }
    expect(app.accessibility("test-status")?.name).toBe(result);
    await app.press(`${page}-test-details-${model}`);
    expect(app.accessibility("model-test-id")?.name).toBe(callId);
    expect(app.accessibility("model-test-status")?.name).toBe(result);
    expect(app.shows("model-test-cancelled")).toBe(flag === "slow");
    for (const field of ["test-first-event", "test-output", "test-metrics-hint"]) expect(app.shows(field)).toBe(false);
    await app.press("model-test-close");
    await app.press(`${page}-test-history-${model}`);
    expect(JSON.parse(app.storage()["fixture.callQuery"])).toMatchObject({ source: "model_test", scope: { modelIds: [model] } });
    expect(app.accessibility(`call-status-${callId}`)?.name).toContain(status);
    await app.press(`call-status-${callId}`);
    expect(app.accessibility("call-selection-reason")?.name).toBe("Image input test");
    sends(app, model);
  }
});
