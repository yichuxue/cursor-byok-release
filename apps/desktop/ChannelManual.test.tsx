import { expect, open, test } from "nsh/test";

const languages = [
  ["zh-CN", "按 Enter 或点「加入」添加此模型 ID，也可以清空输入后再保存。"],
  ["en-US", "Press Enter or click Add to add this model ID, or clear the field before saving."],
];

async function channel(action: "create" | "edit", locale = "en-US") {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale, clock: {} });
  await app.press("nav-models");
  if (action === "create") {
    await app.press("models-add");
    await app.type("models-url", "https://provider.invalid/v1");
    await app.type("models-api-key", "fixture-only");
  } else {
    await app.press("channels-edit-south");
  }
  return app;
}

test("saving a channel with a pending manual ID returns focus to it and Enter adds without saving", async () => {
  for (const [locale, message] of languages) {
    for (const action of ["create", "edit"] as const) {
      const app = await channel(action, locale);
      const existing = action === "create" ? "gamma-3" : "beta-2";
      if (action === "create") {
        await app.press("channels-fetch");
        await app.press(`channels-model-${existing}`);
      }
      await app.press("channels-manual");
      await app.type("channels-manual-id", "custom-5");
      await app.type("channels-name", "Draft");
      await app.press("models-save");
      expect(app.storage()["fixture.channelWrites"]).toBeUndefined();
      expect(app.value("channels-manual-id")).toBe("custom-5");
      expect(app.accessibility("channels-manual-error")).toMatchObject({ role: "alert", name: message });
      for (const control of ["channels-manual-id", "channels-manual-add", "channels-manual-error", "models-save"]) {
        expect(app.layout(control)).toMatchObject({ hidden: false, clipped: false });
      }
      await app.keyboard.press("enter");
      expect(app.shows("channels-manual-id")).toBe(false);
      expect(app.shows("channels-manual-error")).toBe(false);
      expect(app.storage()["fixture.channelWrites"]).toBeUndefined();
      for (const model of [existing, "custom-5"]) expect(app.accessibility(`channels-model-${model}`)?.checked).toBe("true");
      await app.press("models-save");
      expect(JSON.parse(app.storage()["fixture.channelWrites"])).toEqual([action === "create" ? "" : "south"]);
      await app.type("models-search", "custom-5");
      await app.press(action === "create" ? "channels-edit-channel-3" : "channels-edit-south");
      for (const model of [existing, "custom-5"]) expect(app.accessibility(`channels-model-${model}`)?.checked).toBe("true");
      expect(app.storage()["fixture.tests"]).toBeUndefined();
    }
  }
});

test("a pending first ID explains how to add it before asking for a model selection", async () => {
  const app = await channel("create");
  await app.press("channels-manual");
  await app.type("channels-manual-id", "first-model");
  await app.press("models-save");
  expect(app.shows("channels-manual-error")).toBe(true);
  expect(app.shows("models-error")).toBe(false);
  expect(app.storage()["fixture.channelWrites"]).toBeUndefined();
  await app.press("channels-manual-add");
  expect(app.shows("channels-manual-error")).toBe(false);
  await app.press("models-save");
  expect(JSON.parse(app.storage()["fixture.channelWrites"])).toEqual([""]);
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
});

test("canceling or clearing manual entry leaves existing models selectable and never blocks saving", async () => {
  for (const action of ["cancel", "clear"]) {
    const app = await channel("edit");
    await app.press("channels-manual");
    await app.type("channels-manual-id", "discarded");
    await app.press("models-save");
    expect(app.shows("channels-manual-error")).toBe(true);
    if (action === "cancel") {
      await app.press("channels-manual");
      expect(app.shows("channels-manual-id")).toBe(false);
      await app.press("channels-manual");
      expect(app.value("channels-manual-id")).toBe("");
      await app.press("channels-manual");
    } else {
      await app.clear("channels-manual-id");
      await app.type("channels-manual-id", "   ");
    }
    expect(app.shows("channels-manual-error")).toBe(false);
    await app.press("models-save");
    expect(JSON.parse(app.storage()["fixture.channelWrites"])).toEqual(["south"]);
    await app.press("channels-edit-south");
    expect(app.accessibility("channels-model-beta-2")?.checked).toBe("true");
    expect(app.shows("channels-model-discarded")).toBe(false);
    expect(app.storage()["fixture.discoveries"]).toBeUndefined();
  }
});

test("channel model picker pins selected models on fetch, toggles selected-only filter, and collapses key groups", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos",
    width: 820,
    height: 558,
    locale: "zh-CN",
    clock: {},
    storage: {
      "fixture.discoveryByKey": JSON.stringify({
        "sk-lex": [{ id: "aaa-unselected" }, { id: "bbb-unselected" }, { id: "zzz-picked" }],
        "sk-other": [{ id: "other-1" }, { id: "other-2" }],
      }),
    },
  });
  await app.press("nav-models");
  await app.press("models-add");
  await app.type("models-url", "https://multi.invalid/v1");
  await app.type("models-api-key-label", "lex");
  await app.type("models-api-key", "sk-lex");
  await app.press("channels-key-add");
  await app.type("models-api-key-label-1", "backup");
  await app.type("models-api-key-1", "sk-other");

  expect(app.enabled("channels-count")).toBe(false);
  await app.press("channels-fetch");

  expect(app.shows("channels-group-header-k-1 >> text:3")).toBe(true);
  expect(app.shows("channels-group-header-k-2 >> text:2")).toBe(true);
  expect(app.layout("channels-count")).toMatchObject({ hidden: false, clipped: false });

  // Select the last model in lex; row stays in place without jumping mid-click,
  // and the group header badge updates to 1/3 while channels-count unlocks.
  const yBeforeSelect = app.layout("channels-model-zzz-picked")?.y ?? 0;
  await app.press("channels-model-zzz-picked");
  expect(app.layout("channels-model-zzz-picked")?.y).toBe(yBeforeSelect);
  expect(app.shows("channels-group-header-k-1 >> text:1/3")).toBe(true);
  expect(app.enabled("channels-count")).toBe(true);

  // Re-fetching pins already-selected models to the top of their group.
  await app.press("channels-fetch");
  expect((app.layout("channels-model-zzz-picked")?.y ?? 9999)).toBeLessThan(app.layout("channels-model-aaa-unselected")?.y ?? 0);

  // Collapsing lex hides its models while keeping the header & 1/3 count visible.
  await app.press("channels-group-header-k-1");
  expect(app.shows("channels-model-zzz-picked")).toBe(false);
  expect(app.shows("channels-model-other-1")).toBe(true);

  // Searching temporarily expands collapsed groups; clearing search restores collapsed state.
  await app.type("channels-search", "zzz");
  expect(app.shows("channels-model-zzz-picked")).toBe(true);
  await app.clear("channels-search");
  expect(app.shows("channels-model-zzz-picked")).toBe(false);

  // Toggling "已选 1" filters to selected models only and auto-expands matching groups.
  await app.press("channels-count");
  expect(app.accessibility("channels-count")?.checked).toBe("true");
  expect(app.shows("channels-model-zzz-picked")).toBe(true);
  expect(app.shows("channels-model-aaa-unselected")).toBe(false);
  expect(app.shows("channels-group-header-k-2")).toBe(false);

  // Unchecking inside selected-only mode keeps the row visible for immediate undo until exiting.
  await app.press("channels-model-zzz-picked");
  expect(app.shows("channels-model-zzz-picked")).toBe(true);
  expect(app.accessibility("channels-model-zzz-picked")?.checked).toBe("false");
  expect(app.enabled("channels-count")).toBe(true);

  // Re-checking and exiting selected-only mode restores the full list and collapsed group state.
  await app.press("channels-model-zzz-picked");
  await app.press("channels-count");
  expect(app.accessibility("channels-count")?.checked).toBe("false");
  expect(app.shows("channels-model-zzz-picked")).toBe(false);
  expect(app.shows("channels-group-header-k-2")).toBe(true);
});
