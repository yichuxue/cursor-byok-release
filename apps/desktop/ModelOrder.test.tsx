import { expect, open, test, type App } from "nsh/test";

async function models(storage: Record<string, string> = {}, locale = "en-US") {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale, clock: {}, storage });
  await app.press("nav-models");
  return app;
}

function positions(app: App, ids: string[]) {
  for (const [index, id] of ids.entries()) {
    expect(app.accessibility(`order-position-${id}`)?.name).toBe(String(index + 1));
  }
}

function noRequests(app: App) {
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
}

test("global model order includes hidden channels and unassigned models, never selecting a new default", async () => {
  const app = await models({ "fixture.unassigned": "yes" });
  await app.press("channels-toggle-south");
  await app.type("models-search", "beta");
  await app.press("models-reorder");
  const previous = ["alpha", "beta", "legacy"];
  const ordered = ["beta", "alpha", "legacy"];
  positions(app, previous);
  for (const selector of ["order-up-alpha", "order-down-legacy", "order-save"]) expect(app.enabled(selector)).toBe(false);
  await app.press("order-up-beta");
  positions(app, ordered);
  expect(app.enabled("order-up-beta")).toBe(false);
  await app.press("order-down-beta");
  expect(app.enabled("order-save")).toBe(false);
  await app.press("order-down-alpha");
  expect(app.storage()["fixture.orderWrites"]).toBeUndefined();
  await app.press("order-save");
  expect(app.shows("role:dialog")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.orderWrites"])).toEqual([{ previous, ordered }]);
  expect(app.value("models-search")).toBe("beta");
  await app.press("models-clear");
  expect(app.accessibility("channels-toggle-south")?.expanded).toBe(false);
  expect(app.shows("models-default-alpha")).toBe(true);
  await app.press("models-reorder");
  positions(app, ordered);
  await app.press("order-up-legacy");
  await app.keyboard.press("escape");
  await app.press("models-reorder");
  positions(app, ordered);
  await app.press("order-cancel");
  expect(JSON.parse(app.storage()["fixture.orderWrites"])).toHaveLength(1);
  expect(app.storage()["fixture.defaultClears"]).toBeUndefined();
  noRequests(app);
});

test("an order write failure and unrelated refresh preserve the draft for a deliberate retry", async () => {
  const app = await models({ "fixture.orderFailure": "yes", "fixture.live": "yes" });
  await app.press("models-reorder");
  await app.press("order-down-alpha");
  await app.press("order-save");
  expect(app.shows("order-error")).toBe(true);
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.texts().join(" ")).not.toContain("PRIVATE_ORDER_ERROR");
  await app.wait(1200);
  expect(Number(app.storage()["fixture.reads"])).toBeGreaterThan(1);
  positions(app, ["beta", "alpha"]);
  await app.press("order-save");
  expect(app.shows("role:dialog")).toBe(false);
  const write = { previous: ["alpha", "beta"], ordered: ["beta", "alpha"] };
  expect(JSON.parse(app.storage()["fixture.orderWrites"])).toEqual([write, write]);
  noRequests(app);
});

test("a rejected order write is reported after closing the window even if reopened before completion", async () => {
  for (const reopenEarly of [false, true]) {
    const app = await models({ "fixture.unassigned": "yes", "fixture.slowOrder": "yes", "fixture.orderChanged": "yes" });
    await app.press("models-reorder");
    await app.press("order-up-beta");
    await app.press("order-save");
    await app.window("main").pressClose();
    if (reopenEarly) await app.reopen();
    await app.wait(800);
    if (!reopenEarly) await app.reopen();
    expect(app.shows("desktop-error")).toBe(true);
    expect(app.texts().join(" ")).not.toContain("INVALID_ORDER");
    expect(app.shows("role:dialog")).toBe(false);
    await app.press("refresh");
    expect(app.shows("desktop-error")).toBe(false);
    await app.press("nav-models");
    await app.press("models-reorder");
    positions(app, ["legacy", "beta", "alpha"]);
    expect(JSON.parse(app.storage()["fixture.orderWrites"])).toHaveLength(1);
  }
});

test("an updated model catalog blocks a stale save without replacing the open draft", async () => {
  const app = await models({ "fixture.orderChanged": "yes", "fixture.unassigned": "yes" });
  await app.press("models-reorder");
  await app.press("order-up-beta");
  await app.wait(600);
  expect(app.shows("order-stale")).toBe(true);
  positions(app, ["beta", "alpha", "legacy"]);
  expect(app.enabled("order-save")).toBe(false);
  await app.press("order-cancel");
  await app.press("models-reorder");
  positions(app, ["legacy", "beta", "alpha"]);
  expect(app.storage()["fixture.orderWrites"]).toBeUndefined();
});

test("saving model order prevents duplicate writes, further edits and dismissal", async () => {
  const app = await models({ "fixture.slowOrder": "yes" });
  await app.press("models-reorder");
  await app.press("order-up-beta");
  await app.press("order-save");
  for (const selector of ["order-save", "order-cancel", "order-down-beta", "order-up-alpha"]) expect(app.enabled(selector)).toBe(false);
  await app.keyboard.press("escape");
  await app.press("order-backdrop", { position: { x: 8, y: 8 } });
  expect(app.shows("role:dialog")).toBe(true);
  await app.wait(800);
  expect(app.shows("role:dialog")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.orderWrites"])).toHaveLength(1);
});

test("clearing a default is immediate, retryable and independent of ordering", async () => {
  const app = await models({ "fixture.clearFailure": "yes", "fixture.slowClear": "yes" });
  await app.press("models-clear-default-alpha");
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.texts().join(" ")).not.toContain("PRIVATE_DEFAULT_ERROR");
  expect(app.shows("models-default-alpha")).toBe(true);
  await app.press("models-clear-default-alpha");
  for (const selector of ["models-clear-default-alpha", "models-set-default-beta", "models-reorder"]) expect(app.enabled(selector)).toBe(false);
  await app.wait(800);
  expect(app.storage()["fixture.defaultClears"]).toBe("2");
  expect(app.storage()["fixture.orderWrites"]).toBeUndefined();
  expect(app.shows("models-no-default")).toBe(true);
  expect(app.shows("models-default-alpha")).toBe(false);
  await app.press("models-reorder");
  await app.press("order-up-beta");
  await app.press("order-save");
  expect(app.shows("models-no-default")).toBe(true);
  expect(app.shows("models-default-beta")).toBe(false);
  await app.press("models-set-default-beta");
  expect(app.shows("models-default-beta")).toBe(true);
  noRequests(app);
});

test("only enabled models are ordered and sorting is unavailable for zero or one model", async () => {
  const empty = await models({ "fixture.empty": "yes" });
  expect(empty.shows("models-reorder")).toBe(false);
  const app = await models({ "fixture.unassigned": "yes" });
  await app.press("channels-edit-south");
  await app.press("channels-model-beta-2");
  await app.press("models-save");
  await app.press("models-reorder");
  await app.press("order-up-legacy");
  await app.press("order-save");
  expect(JSON.parse(app.storage()["fixture.orderWrites"])).toEqual([{ previous: ["alpha", "legacy"], ordered: ["legacy", "alpha"] }]);
  await app.press("models-clear-default-alpha");
  await app.press("channels-edit-north");
  await app.press("channels-model-alpha-1");
  await app.press("models-save");
  expect(app.enabled("models-reorder")).toBe(false);
  expect(app.shows("models-no-default")).toBe(true);
  noRequests(app);
});

test("long names and duplicate models from different channels fit the three minimum windows", async () => {
  for (const [locale, title, clearLabel] of [
    ["zh-CN", "全局模型顺序", "立即取消默认"],
    ["en-US", "Global model order", "Clear default now"],
    ["pt-BR", "Ordem global dos modelos", "Remover padrão agora"],
  ]) {
    const app = await models({ "fixture.orderCatalog": "yes" }, locale);
    expect(app.accessibility("models-clear-default-alpha")?.name).toContain(clearLabel);
    expect(app.layout("models-clear-default-alpha")).toMatchObject({ hidden: false, clipped: false });
    await app.press("models-clear-default-alpha");
    for (const selector of ["page-title", "models-search", "models-reorder", "models-add", "models-no-default", "refresh"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    await app.press("models-reorder");
    expect(app.accessibility("role:dialog")?.name).toBe(title);
    for (const selector of ["order-list", "order-up-shared-0", "order-down-shared-1", "order-save", "order-cancel"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.accessibility("order-up-shared-0")?.name).toContain("North");
    expect(app.accessibility("order-up-shared-1")?.name).toContain("South");
    expect(app.accessibility("order-up-shared-1")?.name).toContain(`shared-${"long-".repeat(30)}0`);
    await app.scroll("order-list", 900);
    expect(app.enabled("order-down-shared-11")).toBe(false);
    await app.press("order-up-shared-11");
    expect(app.accessibility("order-position-shared-11")?.name).toBe("13");
    expect(app.texts().join(" ")).not.toContain("modelOrder.");
    expect(app.texts().join(" ")).not.toContain("%{");
    await app.press("order-cancel");
    noRequests(app);
  }
});
