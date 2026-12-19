import { expect, open, test, type App } from "nsh/test";

async function batch(storage: Record<string, string> = {}, locale = "en-US") {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale, clock: {}, storage });
  await app.press("nav-models");
  await app.press("models-batch");
  return app;
}

function assertLocalOnly(app: App) {
  for (const key of ["tests", "discoveries", "channelWrites", "orderWrites", "defaultClears"]) {
    expect(app.storage()[`fixture.${key}`]).toBeUndefined();
  }
}

test("batch selection protects the default and never reuses a hidden selection", async () => {
  const app = await batch({ "fixture.unassigned": "yes" });
  expect(app.enabled("batch-model-alpha")).toBe(false);
  expect(app.shows("batch-model-legacy")).toBe(false);
  expect(app.enabled("batch-save")).toBe(false);
  await app.press("batch-select");
  expect(app.accessibility("batch-model-alpha")?.checked).toBe("false");
  expect(app.accessibility("batch-model-beta")?.checked).toBe("true");
  await app.type("batch-search", "north");
  expect(app.enabled("batch-select")).toBe(false);
  expect(app.enabled("batch-save")).toBe(false);
  await app.clear("batch-search");
  await app.press("batch-model-beta");
  await app.press("batch-disabled");
  expect(app.shows("batch-empty")).toBe(true);
  expect(app.enabled("batch-save")).toBe(false);
  await app.press("batch-enabled");
  expect(app.accessibility("batch-model-beta")?.checked).toBe("false");
  await app.press("batch-select");
  await app.keyboard.press("escape");
  expect(app.storage()["fixture.batchWrites"]).toBeUndefined();
  expect(app.shows("models-default-alpha")).toBe(true);
  assertLocalOnly(app);
});

test("batch disabling every channel and enabling one preserves model identity without choosing a default", async () => {
  const app = await batch({ "fixture.noDefault": "yes" });
  await app.press("batch-select");
  await app.press("batch-save");
  expect(app.shows("models-row-alpha")).toBe(false);
  expect(app.shows("models-row-beta")).toBe(false);
  expect(app.shows("models-no-default")).toBe(true);
  await app.press("models-batch");
  expect(app.accessibility("batch-disabled")?.checked).toBe("true");
  await app.type("batch-search", "South");
  await app.press("batch-select");
  await app.press("batch-save");
  expect(app.shows("models-row-alpha")).toBe(false);
  expect(app.shows("models-row-beta")).toBe(true);
  expect(app.shows("models-no-default")).toBe(true);
  expect(JSON.parse(app.storage()["fixture.batchWrites"])).toEqual([
    { ids: ["alpha", "beta"], enabled: false }, { ids: ["beta"], enabled: true },
  ]);
  assertLocalOnly(app);
});

test("batch errors preserve a draft across unrelated updates and block duplicate writes", async () => {
  const app = await batch({ "fixture.batchFailure": "yes", "fixture.slowBatch": "yes", "fixture.live": "yes" });
  await app.press("batch-model-beta");
  await app.press("batch-save");
  expect(app.shows("batch-error")).toBe(true);
  expect(app.texts().join(" ")).not.toContain("PRIVATE_BATCH_ERROR");
  await app.wait(1200);
  expect(app.accessibility("batch-model-beta")?.checked).toBe("true");
  await app.press("batch-save");
  for (const selector of ["batch-select", "batch-cancel", "batch-model-beta", "batch-save", "batch-disabled"]) {
    expect(app.enabled(selector)).toBe(false);
  }
  await app.keyboard.press("escape");
  expect(app.shows("role:dialog")).toBe(true);
  await app.wait(800);
  expect(app.shows("role:dialog")).toBe(false);
  expect(app.shows("models-row-beta")).toBe(false);
  expect(app.shows("models-default-alpha")).toBe(true);
  expect(JSON.parse(app.storage()["fixture.batchWrites"])).toHaveLength(2);
  assertLocalOnly(app);
});

test("batch refuses an outdated default without losing draft state or sending", async () => {
  const app = await batch({ "fixture.batchChanged": "yes" });
  await app.press("batch-model-beta");
  await app.wait(600);
  expect(app.shows("batch-stale")).toBe(true);
  expect(app.enabled("batch-save")).toBe(false);
  expect(app.accessibility("batch-model-beta")?.checked).toBe("true");
  await app.press("batch-cancel");
  await app.press("models-batch");
  expect(app.enabled("batch-model-beta")).toBe(false);
  expect(app.enabled("batch-model-alpha")).toBe(true);
  expect(app.storage()["fixture.batchWrites"]).toBeUndefined();
  assertLocalOnly(app);
});

test("batch distinguishes equal provider model names and fits all minimum windows", async () => {
  for (const locale of ["zh-CN", "en-US", "pt-BR"]) {
    const app = await batch({ "fixture.orderCatalog": "yes" }, locale);
    await app.type("batch-search", `shared-${"long-".repeat(30)}0`);
    for (const selector of ["batch-enabled", "batch-disabled", "batch-select", "batch-search", "batch-model-shared-0", "batch-model-shared-1", "batch-save", "batch-cancel"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.accessibility("batch-model-shared-0")?.name).toContain("North");
    expect(app.accessibility("batch-model-shared-1")?.name).toContain("South");
    await app.press("batch-model-shared-1");
    expect(app.texts().join(" ")).not.toContain("modelBatch.");
    expect(app.texts().join(" ")).not.toContain("%{");
    await app.press("batch-save");
    expect(JSON.parse(app.storage()["fixture.batchWrites"])).toEqual([{ ids: ["shared-1"], enabled: false }]);
    assertLocalOnly(app);
  }
});

test("batch identifies identical names on the same host by stable ID rather than URL path", async () => {
  const app = await batch({ "fixture.orderCatalog": "same" });
  await app.type("batch-search", `shared-${"long-".repeat(30)}1`);
  for (const id of ["shared-2", "shared-3"]) {
    const name = app.accessibility(`batch-model-${id}`)?.name;
    expect(name).toContain(`${id} · North · north.invalid`);
    expect(name).not.toContain("other-path");
    expect(app.texts().join(" ")).toContain(`${id} · North`);
  }
  await app.clear("batch-search");
  await app.type("batch-search", "shared-3");
  expect(app.shows("batch-model-shared-2")).toBe(false);
  await app.press("batch-select");
  await app.press("batch-save");
  expect(JSON.parse(app.storage()["fixture.batchWrites"])).toEqual([{ ids: ["shared-3"], enabled: false }]);
  assertLocalOnly(app);
});
