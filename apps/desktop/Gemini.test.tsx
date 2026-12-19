import { expect, open, test } from "nsh/test";

async function editor(locale = "en-US", width = 1120, height = 760) {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", locale, width, height });
  await app.press("nav-models");
  await app.press("models-add");
  await app.press("models-protocol-gemini");
  return app;
}

test("Gemini distinguishes external API capabilities from explicit desktop tests", async () => {
  const app = await editor();
  expect(app.accessibility("models-protocol-gemini")?.checked).toBe("true");
  expect(app.texts().join(" ")).toContain("The external API accepts text and inline images for Gemini.");
  expect(app.texts().join(" ")).toContain("External Chat also supports function tools and thought signatures.");
  expect(app.texts().join(" ")).toContain("Cursor Agent is not supported.");
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
  await app.type("models-url", "https://gemini.invalid/v1beta");
  await app.type("models-api-key", "fixture-only");
  await app.press("channels-fetch");
  expect(JSON.parse(app.storage()["fixture.discoveryDraft"])).toMatchObject({ protocol: "gemini", baseUrl: "https://gemini.invalid/v1beta", useFullUrl: false });
  await app.press("channels-model-gamma-3");
  await app.press("models-save");
  await app.type("models-search", "gemini");
  expect(app.shows("models-row-channel-3-gamma-3")).toBe(true);
  expect(app.shows("models-row-alpha")).toBe(false);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  await app.clear("models-search");
  expect(app.shows("models-default-alpha")).toBe(true);
});

test("Gemini rejects model endpoints in the service address before querying with credentials", async () => {
  const app = await editor();
  await app.type("models-api-key", "fixture-only");
  for (const url of [
    "https://gemini.invalid/v1beta/models/gemini-test:generateContent",
    "https://gemini.invalid/v1beta/models/gemini-test:streamGenerateContent",
    "https://gemini.invalid/v1beta/models/gemini-test",
  ]) {
    await app.clear("models-url");
    await app.type("models-url", url);
    await app.press("channels-fetch");
    expect(app.shows("models-error")).toBe(true);
    expect(app.storage()["fixture.discoveries"]).toBeUndefined();
  }
});

test("Gemini text, tool and image tests each require confirmation and leave editor verification pending", async () => {
  const app = await editor();
  await app.type("models-url", "https://gemini.invalid");
  await app.type("models-api-key", "fixture-only");
  await app.press("channels-manual");
  await app.type("channels-manual-id", "gemini-text");
  await app.press("channels-manual-add");
  await app.press("models-save");
  await app.press("models-test-channel-3-gemini-text");
  expect(app.texts().join(" ")).toContain("Test text, tool calls and image input separately.");
  expect(app.accessibility("test-kind-text")?.checked).toBe("true");
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  await app.press("models-send");
  expect(app.texts()).toContain("Test passed");
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["channel-3-gemini-text"]);
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Off");
  await app.press("models-test-channel-3-gemini-text");
  await app.press("test-kind-tool");
  expect(JSON.parse(app.storage()["fixture.testKinds"])).toEqual(["text"]);
  await app.press("models-send");
  expect(app.texts()).toContain("Tool test passed");
  expect(JSON.parse(app.storage()["fixture.testKinds"])).toEqual(["text", "tool"]);
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Off");
  await app.press("models-test-channel-3-gemini-text");
  await app.press("test-kind-image");
  expect(JSON.parse(app.storage()["fixture.testKinds"])).toEqual(["text", "tool"]);
  await app.press("models-send");
  expect(app.texts()).toContain("Image test passed");
  expect(JSON.parse(app.storage()["fixture.testKinds"])).toEqual(["text", "tool", "image"]);
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Off");
});

test("Gemini selection and capability labels fit the minimum window in every language", async () => {
  for (const locale of ["zh-CN", "en-US", "pt-BR"]) {
    const app = await editor(locale, 820, 558);
    for (const selector of ["models-protocol-gemini", "models-protocol-anthropic", "channels-close", "channels-fetch"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.accessibility("models-gemini-limit")?.name).toContain("Gemini");
    expect(app.texts().join(" ")).not.toContain("models.geminiLimit");
    expect(app.texts().join(" ")).not.toContain("%{");
  }
});
