import { expect, open, test } from "nsh/test";

const languages = [
  ["zh-CN", "按 Enter 或点「加入」添加此模型 ID，也可以清空输入后再保存。"],
  ["en-US", "Press Enter or click Add to add this model ID, or clear the field before saving."],
  ["pt-BR", "Pressione Enter ou clique em Adicionar para incluir este ID de modelo, ou limpe o campo antes de salvar."],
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
