import { expect, open, test, type App } from "nsh/test";

function desktop(storage: Record<string, string> = {}, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", { platform: "macos", locale, width: 820, height: 558, clock: {}, storage });
}

async function settings(app: App) {
  await app.press("nav-settings");
  const control = app.layout("commit-edit") ?? app.layout("commit-retry");
  const offset = control!.y - app.layout("settings-scroll")!.y - 24;
  if (offset > 0) await app.scroll("settings-scroll", offset);
}

function noSend(app: App) {
  for (const field of ["tests", "discoveries", "cursorWrites", "defaultClears", "caInits"]) {
    expect(app.storage()[`fixture.${field}`]).toBeUndefined();
  }
}

test("commit settings choose a stable ID for duplicate models and never change the default or send", async () => {
  const app = await desktop();
  await app.press("nav-models");
  for (const channel of ["north", "south"]) {
    await app.press(`channels-edit-${channel}`);
    await app.clear("channels-name");
    await app.type("channels-name", "Same");
    await app.press("channels-manual");
    await app.type("channels-manual-id", "shared");
    await app.press("channels-manual-add");
    await app.press("models-save");
  }
  await settings(app);
  expect(app.shows("commit-generate")).toBe(false);
  await app.press("commit-edit");
  expect(app.value("commit-limit")).toBe("40000");
  expect(app.accessibility("commit-model")?.value).toBe("Off · No forwarding to Cursor");
  await app.press("commit-model");
  await app.hover("role:option[Same · north.invalid · shared]");
  await app.wait(20);
  expect(app.viewStyle("role:option[Same · north.invalid · shared]")?.backgroundColor).toBe("#f0f0f2ff");
  await app.hover("role:option[Off · No forwarding to Cursor]");
  await app.wait(20);
  expect(app.viewStyle("role:option[Off · No forwarding to Cursor]")?.backgroundColor).toBe("#e6f5efff");
  expect(app.texts()).toContain("Same · north.invalid · shared");
  await app.press("Same · south.invalid · shared");
  await app.paste("commit-prompt", { text: "Write a title\nThen a summary" });
  await app.clear("commit-limit");
  await app.type("commit-limit", "1000");
  await app.press("commit-save");
  expect(JSON.parse(app.storage()["fixture.commitSaved"])).toEqual({
    modelId: "south-shared", prompt: "Write a title\nThen a summary", locale: "en-US", diffLimit: 1000,
  });
  expect(app.accessibility("commit-current")?.name).toBe("Same · south.invalid · shared");
  await app.press("commit-edit");
  expect(app.value("commit-prompt")).toBe("Write a title\nThen a summary");
  await app.press("commit-model");
  await app.press("Off · No forwarding to Cursor");
  await app.press("commit-save");
  expect(JSON.parse(app.storage()["fixture.commitSaved"]).modelId).toBe("");
  await app.press("nav-models");
  expect(app.shows("models-default-alpha")).toBe(true);
  noSend(app);
});

test("a model without a channel can be selected without a default and clearing a custom prompt restores its built-in replacement", async () => {
  const app = await desktop({ "fixture.noDefault": "yes", "fixture.unassigned": "yes",
    "fixture.commitDraft": JSON.stringify({ modelId: "", prompt: "Example", locale: "zh-CN", diffLimit: 40000 }) });
  await settings(app);
  await app.press("commit-edit");
  await app.press("commit-model");
  await app.press("Unassigned channel · Alpha · alpha-1 · legacy");
  await app.clear("commit-prompt");
  await app.press("commit-save");
  expect(JSON.parse(app.storage()["fixture.commitSaved"])).toEqual({ modelId: "legacy", prompt: "", locale: "en-US", diffLimit: 40000 });
  await app.press("nav-models");
  expect(app.shows("models-no-default")).toBe(true);
  noSend(app);
});

test("commit settings keep a blocked saved model visible and allow disabling forwarding", async () => {
  const app = await desktop({ "fixture.missingKey": "south",
    "fixture.commitDraft": JSON.stringify({ modelId: "beta", prompt: "Example", locale: "en-US", diffLimit: 3000 }) });
  await settings(app);
  expect(app.shows("commit-blocked")).toBe(true);
  expect(app.accessibility("commit-current")?.name).toBe("South · south.invalid · Beta · beta-2");
  await app.press("commit-edit");
  expect(app.enabled("commit-save")).toBe(false);
  expect(app.shows("commit-invalid")).toBe(true);
  await app.press("commit-model");
  await app.press("Off · No forwarding to Cursor");
  expect(app.enabled("commit-save")).toBe(true);
  await app.press("commit-save");
  expect(JSON.parse(app.storage()["fixture.commitSaved"]).modelId).toBe("");
  noSend(app);
});

test("commit drafts reject missing selections, invalid limits and whitespace-only prompts without substituting the default", async () => {
  const app = await desktop({ "fixture.commitDraft": JSON.stringify({ modelId: "removed", prompt: "", locale: "zh-CN", diffLimit: 3000 }) });
  await settings(app);
  await app.press("commit-edit");
  expect(app.shows("commit-invalid")).toBe(true);
  expect(app.enabled("commit-save")).toBe(false);
  await app.press("commit-model");
  await app.press("South · south.invalid · Beta · beta-2");
  for (const text of ["", "999", "40001", "1e4", "1000.5", "1000 ", "-2000"]) {
    await app.clear("commit-limit");
    if (text) await app.paste("commit-limit", { text });
    expect(app.shows("commit-invalid")).toBe(true);
    expect(app.enabled("commit-save")).toBe(false);
  }
  await app.clear("commit-limit");
  await app.type("commit-limit", "40000");
  await app.paste("commit-prompt", { text: "   " });
  expect(app.enabled("commit-save")).toBe(false);
  await app.press("commit-cancel");
  expect(app.storage()["fixture.commitWrites"]).toBeUndefined();
  await app.press("commit-edit");
  expect(app.value("commit-limit")).toBe("3000");
  expect(app.value("commit-prompt")).toBe("");
  noSend(app);
});

test("commit settings preserve the saved prompt locale until reset and fit the three minimum windows", async () => {
  for (const [locale, previous, expected] of [["zh-CN", "en-US", "zh-CN"], ["en-US", "zh-CN", "en-US"], ["pt-BR", "zh-CN", "en-US"]]) {
    const app = await desktop({ "fixture.commitDraft": JSON.stringify({ modelId: "beta", prompt: "", locale: previous, diffLimit: 40000 }) }, locale);
    await settings(app);
    expect(app.layout("commit-edit")).toMatchObject({ hidden: false, clipped: false });
    await app.press("commit-edit");
    for (const selector of ["commit-model", "commit-limit", "commit-prompt", "commit-reset", "commit-save", "commit-cancel"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.texts().join(" ")).not.toContain("%{");
    expect(app.texts().join(" ")).not.toContain("commit.");
    await app.clear("commit-limit");
    await app.type("commit-limit", "24000");
    await app.press("commit-save");
    expect(JSON.parse(app.storage()["fixture.commitSaved"]).locale).toBe(previous);
    await app.press("commit-edit");
    await app.type("commit-prompt", "Example");
    await app.press("commit-reset");
    expect(app.value("commit-prompt")).toBe("");
    await app.press("commit-save");
    expect(JSON.parse(app.storage()["fixture.commitSaved"])).toEqual({ modelId: "beta", prompt: "", locale: expected, diffLimit: 24000 });
    noSend(app);
  }
});

test("commit read and write failures are redacted, retryable and do not discard a draft", async () => {
  const app = await desktop({ "fixture.commitReadFailure": "yes", "fixture.commitWriteFailure": "yes", "fixture.slowCommitWrite": "yes" });
  await settings(app);
  expect(app.shows("commit-load-error")).toBe(true);
  await app.press("commit-retry");
  await app.press("commit-edit");
  await app.type("commit-prompt", "Example");
  await app.press("commit-save");
  for (const selector of ["commit-save", "commit-cancel", "commit-prompt", "commit-limit"]) expect(app.enabled(selector)).toBe(false);
  await app.keyboard.press("escape");
  await app.wait(800);
  expect(app.shows("commit-save-error")).toBe(true);
  expect(app.shows("desktop-error")).toBe(false);
  expect(app.value("commit-prompt")).toBe("Example");
  expect(app.texts().join(" ")).not.toContain("PRIVATE_COMMIT_ERROR");
  await app.press("commit-save");
  await app.wait(800);
  expect(app.shows("commit-save")).toBe(false);
  expect(app.storage()["fixture.commitWrites"]).toBe("2");
  noSend(app);
});
