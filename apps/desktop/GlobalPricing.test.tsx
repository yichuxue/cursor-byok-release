import { expect, open, test, type App } from "nsh/test";

const fields = ["input", "output", "cacheRead", "cacheWrite"];

async function settings(storage: Record<string, string> = {}, locale = "en-US", colorScheme: "light" | "dark" = "light") {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, clock: {}, storage, locale, colorScheme,
  });
  await app.press("nav-settings");
  const panel = app.layout("global-pricing-panel")!;
  const viewport = app.layout("settings-scroll")!;
  const overflow = panel.y + panel.height - (viewport.y + viewport.height);
  if (overflow > 0) await app.scroll("settings-scroll", Math.ceil(overflow));
  return app;
}

function prices(app: App) {
  return fields.map(field => app.value(`pricing-${field}`));
}

function expectNoRequests(app: App) {
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
  expect(app.requests()).toHaveLength(0);
}

test("global pricing loads only on demand and discards edits on escape", async () => {
  const app = await settings();
  await app.press("refresh");
  expect(app.storage()["fixture.globalPriceReads"]).toBeUndefined();
  await app.press("global-pricing-open");
  expect(prices(app)).toEqual(["3", "15", "0.3", "3.75"]);
  expect(app.texts().join(" ")).toContain("Models use global prices unless set to “Custom” or “No estimate”.");
  expect(app.texts().join(" ")).toContain("Global prices start at the built-in rates.");
  for (const mode of ["inherit", "custom", "unknown"]) expect(app.shows(`pricing-${mode}`)).toBe(false);
  await app.type("pricing-input", ".5");
  expect(app.value("pricing-input")).toBe("3.5");
  await app.keyboard.press("escape");
  expect(app.shows("pricing-save")).toBe(false);
  await app.press("global-pricing-open");
  expect(app.value("pricing-input")).toBe("3");
  await app.press("pricing-cancel");
  expect(app.storage()["fixture.globalPriceReads"]).toBe("2");
  expect(app.storage()["fixture.globalPriceWrites"]).toBeUndefined();
  expectNoRequests(app);
});

test("Escape stays with the input method during composition and dismisses the form after it ends", async () => {
  const app = await settings({}, "zh-CN");
  await app.press("global-pricing-open");
  await app.type("pricing-output", ".5");
  await app.compose("pricing-output", "san");
  await app.keyboard.press("escape");
  expect(app.shows("pricing-save")).toBe(true);
  await app.compose("pricing-output", "");
  expect(app.value("pricing-output")).toBe("15.5");
  await app.keyboard.press("escape");
  expect(app.shows("pricing-save")).toBe(false);
  expect(app.storage()["fixture.globalPriceWrites"]).toBeUndefined();
});

test("unknown global prices stay empty until all four valid prices are saved, including zero", async () => {
  const app = await settings({ "fixture.globalPriceMissing": "yes" });
  await app.press("global-pricing-open");
  expect(app.shows("global-pricing-missing")).toBe(true);
  expect(prices(app)).toEqual(["", "", "", ""]);
  for (const field of fields) {
    await app.press("pricing-save");
    expect(app.shows("pricing-invalid")).toBe(true);
    await app.type(`pricing-${field}`, "0");
  }
  for (const text of ["-1", "1,2", "1e2", "9".repeat(320), `0.${"0".repeat(325)}1`]) {
    await app.clear("pricing-cacheRead");
    await app.paste("pricing-cacheRead", { text });
    await app.press("pricing-save");
    expect(app.shows("pricing-invalid")).toBe(true);
  }
  expect(app.storage()["fixture.globalPriceWrites"]).toBeUndefined();
  await app.clear("pricing-cacheRead");
  await app.type("pricing-cacheRead", "0");
  await app.press("pricing-save");
  expect(app.storage()["fixture.globalPriceWrites"]).toBe("1");
  expect(JSON.parse(app.storage()["fixture.globalPriceSaved"])).toEqual({
    mode: "custom", inputPerMillion: "0", outputPerMillion: "0", cacheReadPerMillion: "0", cacheWritePerMillion: "0",
  });
  await app.press("global-pricing-open");
  expect(prices(app)).toEqual(["0", "0", "0", "0"]);
  expect(app.shows("global-pricing-missing")).toBe(false);
  expectNoRequests(app);
});

test("new global prices reach inherited fields without replacing custom or unpriced models", async () => {
  const app = await settings();
  await app.press("nav-models");
  await app.press("models-settings-alpha");
  await app.press("model-settings-tab-pricing");
  await app.press("pricing-custom");
  await app.type("pricing-output", ".125");
  await app.press("pricing-save");
  await app.press("models-settings-beta");
  await app.press("model-settings-tab-pricing");
  await app.press("pricing-unknown");
  await app.press("pricing-save");
  await app.press("nav-settings");
  const panel = app.layout("global-pricing-panel")!;
  const viewport = app.layout("settings-scroll")!;
  const overflow = panel.y + panel.height - (viewport.y + viewport.height);
  if (overflow > 0) await app.scroll("settings-scroll", Math.ceil(overflow));
  await app.press("global-pricing-open");
  await app.type("pricing-output", ".5");
  await app.press("pricing-save");
  await app.press("nav-models");
  await app.press("models-settings-alpha");
  await app.press("model-settings-tab-pricing");
  expect(app.accessibility("pricing-custom")?.checked).toBe("true");
  expect(app.value("pricing-output")).toBe("15.125");
  await app.press("pricing-inherit");
  expect(app.value("pricing-output")).toBe("15.5");
  await app.press("pricing-cancel");
  await app.press("models-settings-beta");
  await app.press("model-settings-tab-pricing");
  expect(app.accessibility("pricing-unknown")?.checked).toBe("true");
  expect(prices(app)).toEqual(["", "", "", ""]);
  expect(JSON.parse(app.storage()["fixture.priceWrites"])).toEqual(["alpha", "beta"]);
  expectNoRequests(app);
});

test("failed global reads and writes retry independently without losing the draft on refresh", async () => {
  const app = await settings({ "fixture.globalPriceReadFailure": "yes", "fixture.globalPriceWriteFailure": "yes", "fixture.slowSnapshot": "2" });
  expect(app.storage()["fixture.reads"]).toBe("1");
  await app.press("global-pricing-open");
  expect(app.shows("pricing-load-error")).toBe(true);
  expect(app.enabled("pricing-save")).toBe(false);
  expect(app.texts().join(" ")).not.toContain("PRIVATE_PRICE_ERROR");
  await app.press("pricing-retry");
  await app.type("pricing-cacheWrite", "2");
  await app.press("pricing-save");
  expect(app.shows("pricing-save-error")).toBe(true);
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.texts().join(" ")).not.toContain("PRIVATE_PRICE_ERROR");
  await app.host.send("notifyChange");
  await app.wait(700);
  expect(Number(app.storage()["fixture.reads"])).toBeGreaterThan(1);
  expect(app.value("pricing-cacheWrite")).toBe("3.752");
  expect(app.storage()["fixture.globalPriceReads"]).toBe("2");
  expect(app.storage()["fixture.globalPriceWrites"]).toBe("1");
  await app.press("pricing-save");
  expect(app.shows("pricing-save")).toBe(false);
  expect(app.storage()["fixture.globalPriceWrites"]).toBe("2");
  expect(JSON.parse(app.storage()["fixture.globalPriceSaved"]).cacheWritePerMillion).toBe("3.752");
  expectNoRequests(app);
});

test("a late global price failure cannot replace a reopened draft", async () => {
  const app = await settings({ "fixture.slowGlobalPriceRead": "yes", "fixture.globalPriceReadFailure": "yes" });
  await app.press("global-pricing-open");
  expect(app.shows("pricing-loading")).toBe(true);
  expect(app.enabled("pricing-save")).toBe(false);
  await app.press("pricing-cancel");
  await app.press("global-pricing-open");
  await app.type("pricing-input", ".75");
  await app.wait(800);
  expect(app.value("pricing-input")).toBe("3.75");
  expect(app.shows("pricing-load-error")).toBe(false);
  expect(app.storage()["fixture.globalPriceReads"]).toBe("2");
  expect(app.storage()["fixture.globalPriceWrites"]).toBeUndefined();
});

test("saving global prices locks inputs and dismissal until the write finishes", async () => {
  const app = await settings({ "fixture.slowGlobalPriceWrite": "yes" });
  await app.press("global-pricing-open");
  await app.type("pricing-input", ".75");
  await app.press("pricing-save");
  for (const selector of [...fields, "cancel", "save"]) expect(app.enabled(`pricing-${selector}`)).toBe(false);
  await app.keyboard.press("escape");
  await app.press("pricing-backdrop", { position: { x: 8, y: 8 } });
  expect(app.shows("pricing-save")).toBe(true);
  await app.wait(800);
  expect(app.shows("pricing-save")).toBe(false);
  expect(app.storage()["fixture.globalPriceWrites"]).toBe("1");
  expect(JSON.parse(app.storage()["fixture.globalPriceSaved"]).inputPerMillion).toBe("3.75");
});

test("a failed global price write after closing the window is reported once and never replayed", async () => {
  const app = await settings({ "fixture.slowGlobalPriceWrite": "yes", "fixture.globalPriceWriteFailure": "yes" });
  await app.press("global-pricing-open");
  await app.press("pricing-save");
  await app.window("main").pressClose();
  await app.wait(800);
  await app.reopen();
  expect(app.shows("desktop-error")).toBe(true);
  expect(app.texts().join(" ")).not.toContain("PRIVATE_PRICE_ERROR");
  expect(app.shows("role:dialog")).toBe(false);
  await app.press("refresh");
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.storage()["fixture.globalPriceSaved"]).toBeUndefined();
  expect(app.storage()["fixture.globalPriceWrites"]).toBe("1");
  expect(app.storage()["fixture.globalPriceReads"]).toBe("1");
});

test("global price editing and the missing-price notice fit the minimum window in all locales and themes", async () => {
  for (const [locale, title, unit] of [["zh-CN", "全局单价", "USD / 百万 Token"], ["en-US", "Global prices", "USD per million tokens"]]) {
    for (const scheme of ["light", "dark"] as const) {
      const app = await settings({ "fixture.globalPriceMissing": "yes" }, locale, scheme);
      expect(app.layout("global-pricing-open")).toMatchObject({ hidden: false, clipped: false });
      await app.press("global-pricing-open");
      expect(app.accessibility("role:dialog")?.name).toBe(title);
      expect(app.accessibility("pricing-cacheRead")?.name).toContain(unit);
      for (const selector of ["unit", ...fields, "hint", "scope", "cancel", "save"]) {
        expect(app.layout(`pricing-${selector}`)).toMatchObject({ hidden: false, clipped: false });
      }
      expect(app.layout("global-pricing-hint")).toMatchObject({ hidden: false, clipped: false });
      expect(app.layout("global-pricing-missing")).toMatchObject({ hidden: false, clipped: false });
      expect(app.texts().join(" ")).not.toContain("pricing.");
      expect(app.texts().join(" ")).not.toContain("%{");
    }
  }
});
