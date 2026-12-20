import type { DiscoveredModel } from "cursor-byok/native";
import { expect, open, test, type App } from "nsh/test";

const declared = { id: "gamma-3", contextWindowTokens: 16384, maxInputTokens: 8192, maxOutputTokens: 4096, imageInput: true };
const saved = { ...declared, id: "beta-2" };

async function editor(responses: (DiscoveredModel[] | "error")[], locale = "en-US", storage: Record<string, string> = {}) {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, clock: {}, network: {},
    storage: { "fixture.discoveryResponses": JSON.stringify(responses), ...storage },
  });
  await app.press("nav-models");
  await app.press("channels-edit-south");
  return app;
}

function readOnly(app: App, ...channels: string[]) {
  const storage = app.storage();
  expect(JSON.parse(storage["fixture.discoveries"] ?? "[]")).toEqual(channels);
  for (const operation of ["limitsReads", "limitsWrites", "limitsSaved", "channelWrites", "tests"]) {
    expect(storage[`fixture.${operation}`]).toBeUndefined();
  }
  expect(app.requests()).toEqual([]);
}

function fits(app: App, ...fields: string[]) {
  for (const field of fields) expect(app.layout(`channels-specs-${field}`)).toMatchObject({ hidden: false, clipped: false });
  expect(app.texts().some(text => /\b(channels|models)\.[a-z]|%\{/.test(text))).toBe(false);
}

test("only an explicit lookup shows unverified declarations and distinct token limits in each minimum window", async () => {
  for (const [locale, note, yes, no, window, input, output] of [
    ["zh-CN", "供应商声明，未验证", "图片输入：支持", "图片输入：不支持",
      "上下文窗口：16,384 Token", "最大输入：8,192 Token", "最大输出：4,096 Token"],
    ["en-US", "Provider declaration · Not verified", "Image input: Yes", "Image input: No",
      "Context window: 16,384 tokens", "Maximum input: 8,192 tokens", "Maximum output: 4,096 tokens"],
  ]) {
    const app = await editor([[declared, { id: "delta-4", imageInput: false }]], locale);
    expect(app.shows("channels-specs-gamma-3")).toBe(false);
    expect(app.shows("channels-specs-dialog")).toBe(false);
    readOnly(app);
    await app.press("channels-fetch");
    fits(app, "gamma-3", "delta-4");
    expect(app.shows("channels-specs-dialog")).toBe(false);
    expect(app.accessibility("channels-model-gamma-3")?.checked).toBe("false");
    await app.press("channels-specs-gamma-3");
    fits(app, "id", "note", "window", "input", "output", "image", "close");
    expect(app.accessibility("channels-specs-id")?.name).toContain(declared.id);
    expect(app.accessibility("channels-specs-note")?.name).toContain(note);
    expect(app.accessibility("channels-specs-window")?.name).toBe(window);
    expect(app.accessibility("channels-specs-input")?.name).toBe(input);
    expect(app.accessibility("channels-specs-output")?.name).toBe(output);
    expect(app.accessibility("channels-specs-image")?.name).toBe(yes);
    await app.press("channels-specs-close");
    expect(app.accessibility("channels-model-gamma-3")?.checked).toBe("false");
    await app.press("channels-specs-delta-4");
    fits(app, "id", "note", "image", "close");
    expect(app.accessibility("channels-specs-id")?.name).toContain("delta-4");
    expect(app.accessibility("channels-specs-image")?.name).toBe(no);
    for (const field of ["window", "input", "output"]) expect(app.shows(`channels-specs-${field}`)).toBe(false);
    await app.keyboard.press("escape");
    expect(app.shows("channels-specs-dialog")).toBe(false);
    expect(app.accessibility("channels-model-delta-4")?.checked).toBe("false");
    await app.press("models-cancel");
    expect(app.shows("models-default-alpha")).toBe(true);
    readOnly(app, "south");
  }
});

test("an input limit alone implies neither a context window nor image support; empty declarations have no action", async () => {
  const app = await editor([[
    { id: "beta-2", contextWindowTokens: null, maxInputTokens: null, maxOutputTokens: null, imageInput: null },
    { id: "gamma-3", maxInputTokens: 8192, imageInput: null }, { id: "delta-4" },
  ]]);
  await app.press("channels-fetch");
  for (const model of ["beta-2", "delta-4"]) {
    expect(app.shows(`channels-model-${model}`)).toBe(true);
    expect(app.shows(`channels-specs-${model}`)).toBe(false);
  }
  await app.type("channels-search", "GAMMA");
  await app.press("channels-specs-gamma-3");
  expect(app.accessibility("channels-specs-input")?.name).toContain("8,192");
  for (const field of ["window", "output", "image"]) expect(app.shows(`channels-specs-${field}`)).toBe(false);
  await app.press("channels-specs-close");
  expect(app.value("channels-search")).toBe("GAMMA");
  readOnly(app, "south");
});

test("a second lookup replaces the whole declaration even when the model stays selected", async () => {
  const app = await editor([[saved], [{ id: saved.id, imageInput: false }]]);
  await app.press("channels-fetch");
  expect(app.shows("channels-specs-beta-2")).toBe(true);
  await app.press("channels-fetch");
  await app.press("channels-specs-beta-2");
  expect(app.accessibility("channels-specs-image")?.name).toBe("Image input: No");
  for (const field of ["window", "input", "output"]) expect(app.shows(`channels-specs-${field}`)).toBe(false);
  await app.press("channels-specs-close");
  expect(app.accessibility("channels-model-beta-2")?.checked).toBe("true");
  readOnly(app, "south", "south");
});

test("a failed, empty or ID-only lookup clears previous declarations but keeps the saved selection", async () => {
  for (const response of [[{ id: saved.id }], [], "error" as const]) {
    const app = await editor([[saved], response]);
    await app.press("channels-fetch");
    expect(app.shows("channels-specs-beta-2")).toBe(true);
    await app.press("channels-fetch");
    expect(app.shows("channels-specs-beta-2")).toBe(false);
    expect(app.shows("channels-fetch-error")).toBe(response === "error");
    expect(app.accessibility("channels-model-beta-2")?.checked).toBe("true");
    readOnly(app, "south", "south");
  }
});

test("a changed URL, protocol or credential draft invalidates declarations without another request", async () => {
  for (const change of ["address", "protocol", "credential"]) {
    const app = await editor([[saved]]);
    await app.press("channels-fetch");
    expect(app.shows("channels-specs-beta-2")).toBe(true);
    if (change === "address") {
      await app.clear("models-url");
      await app.type("models-url", "https://other.invalid/v1");
    } else if (change === "protocol") {
      await app.press("models-protocol-openai-chat");
    } else {
      await app.type("models-api-key", "fixture-only");
      expect(JSON.stringify(app.storage())).not.toContain("fixture-only");
    }
    expect(app.shows("channels-specs-beta-2")).toBe(false);
    expect(app.accessibility("channels-model-beta-2")?.checked).toBe("true");
    readOnly(app, "south");
  }
});

test("a new credential revision dismisses an open declaration only for its own channel", async () => {
  const app = await editor([[saved]]);
  await app.press("channels-fetch");
  await app.press("channels-specs-beta-2");
  await app.host.send("changeChannel", { id: "north" });
  expect(app.shows("channels-specs-dialog")).toBe(true);
  await app.host.send("changeChannel", { id: "south" });
  expect(app.shows("channels-specs-dialog")).toBe(false);
  expect(app.shows("channels-specs-beta-2")).toBe(false);
  expect(app.enabled("channels-fetch")).toBe(false);
  readOnly(app, "south");
});

test("a late directory response cannot restore declarations after the credential draft changes", async () => {
  const app = await editor([[saved]], "en-US", { "fixture.slowDiscovery": "yes" });
  await app.press("channels-fetch");
  expect(app.enabled("channels-fetch")).toBe(false);
  await app.type("models-api-key", "fixture-only");
  await app.wait(800);
  expect(app.shows("channels-specs-beta-2")).toBe(false);
  expect(app.shows("channels-fetch-error")).toBe(false);
  readOnly(app, "south");
});

test("switching channels does not share declarations by model ID and the default model can still be inspected", async () => {
  const app = await editor([[declared], [{ id: declared.id, imageInput: false }, { id: "alpha-1", maxOutputTokens: 4096 }]]);
  await app.press("channels-fetch");
  await app.press("channels-specs-gamma-3");
  expect(app.accessibility("channels-specs-image")?.name).toBe("Image input: Yes");
  await app.press("channels-specs-close");
  await app.press("models-cancel");
  await app.press("channels-edit-north");
  expect(app.shows("channels-specs-gamma-3")).toBe(false);
  expect(app.shows("channels-specs-alpha-1")).toBe(false);
  await app.press("channels-fetch");
  await app.press("channels-specs-gamma-3");
  expect(app.accessibility("channels-specs-image")?.name).toBe("Image input: No");
  expect(app.shows("channels-specs-window")).toBe(false);
  await app.press("channels-specs-close");
  expect(app.accessibility("channels-model-alpha-1")?.disabled).toBe(false);
  await app.press("channels-specs-alpha-1");
  expect(app.accessibility("channels-specs-output")?.name).toContain("4,096");
  await app.press("channels-specs-close");
  expect(app.accessibility("channels-model-alpha-1")?.checked).toBe("true");
  await app.press("models-cancel");
  expect(app.shows("models-default-alpha")).toBe(true);
  readOnly(app, "south", "north");
});

test("saving a chosen model populates declared context without setting max output or overwriting manual limits", async () => {
  const inputOnly = { id: "delta-4", maxInputTokens: 131072, maxOutputTokens: 8192 };
  const app = await editor([[declared, inputOnly], [declared, inputOnly]]);
  await app.press("channels-fetch");
  await app.press("channels-model-gamma-3");
  await app.press("channels-model-delta-4");
  expect(app.shows("channels-specs-dialog")).toBe(false);
  await app.press("channels-specs-gamma-3");
  await app.press("channels-specs-close");
  expect(app.accessibility("channels-model-gamma-3")?.checked).toBe("true");
  readOnly(app, "south");
  await app.press("models-save");
  expect(app.shows("models-default-alpha")).toBe(true);
  await app.press("channels-edit-south");
  expect(app.accessibility("channels-model-gamma-3")?.checked).toBe("true");
  expect(app.shows("channels-specs-gamma-3")).toBe(false);
  await app.press("models-cancel");

  await app.type("models-search", "gamma-3");
  expect(app.accessibility("models-context-south-gamma-3")?.name).toBe("Context 16K");
  await app.press("models-settings-south-gamma-3");
  expect(app.value("limits-context")).toBe("16384");
  expect(app.value("limits-output")).toBe("");
  await app.clear("limits-context");
  await app.type("limits-context", "65536");
  await app.press("limits-save");
  expect(app.accessibility("models-context-south-gamma-3")?.name).toBe("Context 66K");

  await app.clear("models-search");
  await app.type("models-search", "delta-4");
  expect(app.accessibility("models-context-south-delta-4")?.name).toBe("Context 131K");
  await app.press("models-settings-south-delta-4");
  expect(app.value("limits-context")).toBe("131072");
  expect(app.value("limits-output")).toBe("");
  await app.press("limits-cancel");

  // Re-fetching and re-saving never overwrites a user's manual context window override.
  await app.clear("models-search");
  await app.press("channels-edit-south");
  await app.press("channels-fetch");
  await app.press("models-save");
  await app.type("models-search", "gamma-3");
  expect(app.accessibility("models-context-south-gamma-3")?.name).toBe("Context 66K");
  await app.press("models-settings-south-gamma-3");
  expect(app.value("limits-context")).toBe("65536");
  expect(app.value("limits-output")).toBe("");
  await app.press("limits-cancel");

  expect(JSON.parse(app.storage()["fixture.discoveries"])).toEqual(["south", "south"]);
  expect(JSON.parse(app.storage()["fixture.channelWrites"])).toEqual(["south", "south"]);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  expect(app.requests()).toEqual([]);
});

test("zero declared context falls back to maxInputTokens on save", async () => {
  const fallback = { id: "gamma-3", contextWindowTokens: 0, maxInputTokens: 131072, maxOutputTokens: 8192 };
  const app = await editor([[fallback]]);
  await app.press("channels-fetch");
  await app.press("channels-model-gamma-3");
  await app.press("models-save");
  await app.type("models-search", "gamma-3");
  expect(app.accessibility("models-context-south-gamma-3")?.name).toBe("Context 131K");
  await app.press("models-settings-south-gamma-3");
  expect(app.value("limits-context")).toBe("131072");
  expect(app.value("limits-output")).toBe("");
  await app.press("limits-cancel");
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  expect(app.requests()).toEqual([]);
});

test("manual max output or cleared context is never overwritten or resurrected on re-fetch and re-save", async () => {
  const smallerForBeta = { id: "beta-2", contextWindowTokens: 8192, maxOutputTokens: 4096 };
  const app = await editor([[declared], [smallerForBeta, declared]]);
  await app.press("channels-fetch");
  await app.press("channels-model-gamma-3");
  await app.press("models-save");

  // Manually set maxOutputTokens on beta while leaving context window blank.
  await app.press("models-settings-beta");
  expect(app.value("limits-context")).toBe("");
  expect(app.value("limits-output")).toBe("");
  await app.type("limits-output", "16384");
  await app.press("limits-save");
  expect(app.accessibility("models-context-beta")?.name).toBe("Default context 200K");

  // Manually clear the auto-filled context window on gamma-3 back to blank.
  await app.press("models-settings-south-gamma-3");
  expect(app.value("limits-context")).toBe("16384");
  await app.clear("limits-context");
  await app.press("limits-save");
  expect(app.accessibility("models-context-south-gamma-3")?.name).toBe("Default context 200K");

  // Re-fetch and re-save the channel with smaller declared context for beta and original declared context for gamma-3.
  await app.press("channels-edit-south");
  await app.press("channels-fetch");
  await app.press("models-save");

  // Beta keeps blank context and remains editable without conflict against its 16384 max output.
  expect(app.accessibility("models-context-beta")?.name).toBe("Default context 200K");
  await app.press("models-settings-beta");
  expect(app.value("limits-context")).toBe("");
  expect(app.value("limits-output")).toBe("16384");
  expect(app.shows("limits-invalid")).toBe(false);
  expect(app.shows("limits-save-error")).toBe(false);
  await app.clear("limits-output");
  await app.type("limits-output", "12288");
  await app.press("limits-save");
  expect(app.shows("limits-save")).toBe(false);
  expect(app.accessibility("models-context-beta")?.name).toBe("Default context 200K");

  // Gamma-3 keeps its manually cleared blank context instead of resurrecting 16384.
  expect(app.accessibility("models-context-south-gamma-3")?.name).toBe("Default context 200K");
  await app.press("models-settings-south-gamma-3");
  expect(app.value("limits-context")).toBe("");
  expect(app.value("limits-output")).toBe("");
  await app.press("limits-cancel");

  expect(JSON.parse(app.storage()["fixture.discoveries"])).toEqual(["south", "south"]);
  expect(JSON.parse(app.storage()["fixture.channelWrites"])).toEqual(["south", "south"]);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  expect(app.requests()).toEqual([]);
});
