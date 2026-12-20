import { expect, open, test, type App } from "nsh/test";

const fields = ["input", "output", "cacheRead", "cacheWrite"];

async function models(storage: Record<string, string> = {}, locale = "en-US") {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", locale, width: 820, height: 558, clock: {}, storage });
  await app.press("nav-models");
  return app;
}

async function openPricing(app: App, id: string) {
  await app.press(`models-settings-${id}`);
  await app.press("model-settings-tab-pricing");
}

function prices(app: App) {
  return fields.map(field => app.value(`pricing-${field}`));
}

function expectNoRequests(app: App) {
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
}

test("pricing loads only for the chosen channel model and cancellation discards its draft", async () => {
  const app = await models({ "fixture.unassigned": "yes" });
  expect(app.shows("models-row-legacy")).toBe(true);
  expect(app.shows("models-settings-legacy")).toBe(false);
  expect(app.storage()["fixture.priceReads"]).toBeUndefined();
  await app.type("models-search", "beta");
  await app.press("models-settings-beta");
  expect(app.storage()["fixture.priceReads"]).toBeUndefined();
  await app.press("model-settings-tab-pricing");
  expect(app.accessibility("role:dialog")?.name).toBe("Model settings · South · Beta · beta-2");
  expect(app.accessibility("pricing-inherit")?.checked).toBe("true");
  expect(prices(app)).toEqual(["3", "15", "0.3", "3.75"]);
  expect(app.texts().join(" ")).toContain("If you haven’t set global prices, the built-in rates apply.");
  expect(app.enabled("pricing-input")).toBe(false);
  await app.press("pricing-custom");
  await app.type("pricing-input", ".5");
  await app.press("pricing-inherit");
  expect(app.value("pricing-input")).toBe("3");
  await app.press("pricing-custom");
  expect(app.value("pricing-input")).toBe("3.5");
  await app.press("pricing-cancel");
  expect(app.value("models-search")).toBe("beta");
  await openPricing(app, "beta");
  expect(app.value("pricing-input")).toBe("3");
  expect(JSON.parse(app.storage()["fixture.priceReads"])).toEqual(["beta", "beta"]);
  expect(app.storage()["fixture.priceWrites"]).toBeUndefined();
  expectNoRequests(app);
});

test("custom prices require four finite unsigned decimals and allow zero even without global prices", async () => {
  const app = await models({ "fixture.noGlobalPrices": "yes" });
  await openPricing(app, "alpha");
  expect(app.texts().join(" ")).toContain("Global prices are unavailable.");
  expect(prices(app)).toEqual(["", "", "", ""]);
  await app.press("pricing-custom");
  for (const field of fields) {
    await app.press("pricing-save");
    expect(app.shows("pricing-invalid")).toBe(true);
    await app.type(`pricing-${field}`, "0");
  }
  for (const text of [" ", "-1", "NaN", "Infinity", "1e2", ".1", "1.", "1,000", "1 2", "４", "9".repeat(320), `0.${"0".repeat(325)}1`]) {
    await app.clear("pricing-input");
    await app.paste("pricing-input", { text });
    await app.press("pricing-save");
    expect(app.shows("pricing-invalid")).toBe(true);
  }
  expect(app.storage()["fixture.priceWrites"]).toBeUndefined();
  await app.clear("pricing-input");
  await app.type("pricing-input", "0");
  await app.press("pricing-save");
  expect(JSON.parse(app.storage()["fixture.priceSaved"])).toEqual({
    id: "alpha", mode: "custom", inputPerMillion: "0", outputPerMillion: "0", cacheReadPerMillion: "0", cacheWritePerMillion: "0",
  });
  await openPricing(app, "alpha");
  expect(app.accessibility("pricing-custom")?.checked).toBe("true");
  expect(prices(app)).toEqual(["0", "0", "0", "0"]);
  await app.press("pricing-inherit");
  expect(prices(app)).toEqual(["", "", "", ""]);
  expect(app.texts().join(" ")).toContain("Global prices are unavailable.");
  await app.press("pricing-custom");
  expect(prices(app)).toEqual(["0", "0", "0", "0"]);
  expect(JSON.parse(app.storage()["fixture.priceWrites"])).toEqual(["alpha"]);
  expectNoRequests(app);
});

test("the maximum safe price is accepted but the next finite value never reaches the gateway", async () => {
  const app = await models();
  const limit = Number.MAX_VALUE / 2 ** 63 / 4;
  const maximum = BigInt(limit).toString();
  const excessive = BigInt(limit * (1 + Number.EPSILON)).toString();
  await openPricing(app, "alpha");
  await app.press("pricing-custom");
  await app.clear("pricing-cacheRead");
  await app.paste("pricing-cacheRead", { text: excessive });
  await app.press("pricing-save");
  expect(app.shows("pricing-invalid")).toBe(true);
  expect(app.storage()["fixture.priceWrites"]).toBeUndefined();
  await app.clear("pricing-cacheRead");
  await app.paste("pricing-cacheRead", { text: maximum });
  await app.press("pricing-save");
  expect(JSON.parse(app.storage()["fixture.priceSaved"]).cacheReadPerMillion).toBe(maximum);
  expectNoRequests(app);
});

test("pricing separates identical upstream IDs by channel and switches back to global prices without writing a stale draft", async () => {
  const app = await models();
  for (const channel of ["north", "south"]) {
    await app.press(`channels-edit-${channel}`);
    await app.press("channels-manual");
    await app.type("channels-manual-id", "shared");
    await app.press("channels-manual-add");
    await app.press("models-save");
  }
  await app.type("models-search", "shared");
  await openPricing(app, "south-shared");
  await app.press("pricing-custom");
  await app.type("pricing-output", ".125");
  await app.press("pricing-save");
  expect(JSON.parse(app.storage()["fixture.priceSaved"])).toMatchObject({ id: "south-shared", mode: "custom", outputPerMillion: "15.125" });
  await openPricing(app, "north-shared");
  expect(app.accessibility("pricing-inherit")?.checked).toBe("true");
  expect(app.value("pricing-output")).toBe("15");
  await app.press("pricing-unknown");
  await app.press("pricing-save");
  expect(JSON.parse(app.storage()["fixture.priceSaved"])).toEqual({
    id: "north-shared", mode: "unknown", inputPerMillion: "", outputPerMillion: "", cacheReadPerMillion: "", cacheWritePerMillion: "",
  });
  await openPricing(app, "north-shared");
  expect(app.accessibility("pricing-unknown")?.checked).toBe("true");
  expect(prices(app)).toEqual(["", "", "", ""]);
  await app.press("pricing-inherit");
  expect(prices(app)).toEqual(["3", "15", "0.3", "3.75"]);
  expect(app.enabled("pricing-input")).toBe(false);
  await app.press("pricing-cancel");
  await openPricing(app, "south-shared");
  expect(app.value("pricing-output")).toBe("15.125");
  await app.type("pricing-output", "7");
  await app.press("pricing-inherit");
  expect(prices(app)).toEqual(["3", "15", "0.3", "3.75"]);
  await app.press("pricing-custom");
  expect(app.value("pricing-output")).toBe("15.1257");
  expect(JSON.parse(app.storage()["fixture.priceWrites"])).toEqual(["south-shared", "north-shared"]);
  await app.press("pricing-inherit");
  await app.press("pricing-save");
  expect(JSON.parse(app.storage()["fixture.priceSaved"])).toMatchObject({ id: "south-shared", mode: "inherit", outputPerMillion: "" });
  await openPricing(app, "south-shared");
  expect(app.accessibility("pricing-inherit")?.checked).toBe("true");
  expect(app.value("pricing-output")).toBe("15");
  expectNoRequests(app);
});

test("a late pricing read cannot replace another model's draft after cancellation", async () => {
  const app = await models({ "fixture.slowPriceRead": "alpha" });
  await openPricing(app, "alpha");
  expect(app.shows("pricing-loading")).toBe(true);
  expect(app.enabled("pricing-save")).toBe(false);
  await app.press("pricing-cancel");
  await openPricing(app, "beta");
  await app.press("pricing-custom");
  await app.type("pricing-cacheWrite", "9");
  await app.wait(800);
  expect(app.value("pricing-cacheWrite")).toBe("3.759");
  await app.press("pricing-save");
  expect(JSON.parse(app.storage()["fixture.priceSaved"])).toMatchObject({ id: "beta", cacheWritePerMillion: "3.759" });
  expectNoRequests(app);
});

test("pricing retries hide native errors and a background refresh cannot reset the draft", async () => {
  const app = await models({ "fixture.priceReadFailure": "yes", "fixture.priceWriteFailure": "yes", "fixture.live": "yes" });
  await openPricing(app, "alpha");
  expect(app.shows("pricing-load-error")).toBe(true);
  expect(app.enabled("pricing-save")).toBe(false);
  expect(app.texts().join(" ")).not.toContain("PRIVATE_PRICE_ERROR");
  await app.press("pricing-retry");
  await app.press("pricing-custom");
  await app.type("pricing-cacheRead", "15");
  await app.press("pricing-save");
  expect(app.shows("pricing-save-error")).toBe(true);
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.texts().join(" ")).not.toContain("PRIVATE_PRICE_ERROR");
  await app.wait(1200);
  expect(Number(app.storage()["fixture.reads"])).toBeGreaterThan(1);
  expect(JSON.parse(app.storage()["fixture.priceReads"])).toEqual(["alpha", "alpha"]);
  expect(app.value("pricing-cacheRead")).toBe("0.315");
  await app.press("pricing-save");
  expect(app.shows("pricing-save")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.priceSaved"])).toMatchObject({ id: "alpha", mode: "custom", cacheReadPerMillion: "0.315" });
  expectNoRequests(app);
});

test("a failed pricing save survives closing the window without replaying the write", async () => {
  for (const reopenEarly of [false, true]) {
    const app = await models({ "fixture.slowPriceWrite": "yes", "fixture.priceWriteFailure": "yes" });
    await openPricing(app, "beta");
    await app.press("pricing-unknown");
    await app.press("pricing-save");
    await app.window("main").pressClose();
    if (reopenEarly) await app.reopen();
    await app.wait(800);
    if (!reopenEarly) await app.reopen();
    expect(app.shows("desktop-error")).toBe(true);
    expect(app.texts().join(" ")).not.toContain("PRIVATE_PRICE_ERROR");
    expect(app.shows("role:dialog")).toBe(false);
    await app.press("refresh");
    expect(app.shows("desktop-error")).toBe(false);
    expect(app.storage()["fixture.priceSaved"]).toBeUndefined();
    expect(JSON.parse(app.storage()["fixture.priceWrites"])).toEqual(["beta"]);
    expectNoRequests(app);
  }
});

test("a pending pricing save blocks repeated edits, tab switches, and dismissal", async () => {
  const app = await models({ "fixture.slowPriceWrite": "yes" });
  await openPricing(app, "beta");
  await app.press("pricing-custom");
  await app.press("pricing-save");
  for (const selector of ["pricing-input", "pricing-inherit", "pricing-cancel", "pricing-save", "model-settings-tab-limits", "model-settings-tab-pricing", "model-settings-close"]) {
    expect(app.enabled(selector)).toBe(false);
  }
  await app.press("model-settings-backdrop", { position: { x: 8, y: 8 } });
  expect(app.shows("pricing-save")).toBe(true);
  await app.wait(800);
  expect(app.shows("pricing-save")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.priceWrites"])).toEqual(["beta"]);
  expectNoRequests(app);
});

test("model pricing fits the minimum window with localized labels and accessible units", async () => {
  for (const [locale, unit, read] of [["zh-CN", "USD / 百万 Token", "缓存读取"], ["en-US", "USD per million tokens", "Cache read"]]) {
    const app = await models({}, locale);
    for (const selector of ["models-context-beta", "models-settings-beta", "models-test-beta", "models-set-default-beta"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.accessibility("models-settings-beta")?.name).toContain("South · Beta · beta-2");
    await openPricing(app, "beta");
    await app.press("pricing-custom");
    for (const selector of ["inherit", "unknown", "custom", "unit", ...fields, "hint", "cancel", "save"]) {
      expect(app.layout(`pricing-${selector}`)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.texts()).toContain(unit);
    expect(app.accessibility("pricing-cacheRead")?.name).toBe(`${read} · ${unit}`);
    expect(app.texts().join(" ")).not.toContain("pricing.");
    expect(app.texts().join(" ")).not.toContain("%{");
  }
});
