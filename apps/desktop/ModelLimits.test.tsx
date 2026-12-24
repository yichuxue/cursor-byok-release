import { expect, open, test, type App } from "nsh/test";

async function models(storage: Record<string, string> = {}, locale = "en-US") {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, clock: {}, network: {}, storage,
    host: { params: { deferModelChange: true } },
  });
  await app.press("nav-models");
  return app;
}

function draft(app: App) {
  return [app.value("limits-context"), app.value("limits-output")];
}

function localOnly(app: App) {
  for (const key of ["tests", "discoveries", "channelWrites", "priceWrites"]) {
    expect(app.storage()[`fixture.${key}`]).toBeUndefined();
  }
  expect(app.requests()).toEqual([]);
}

test("model limits fit the minimum window in every language and exclude unassigned models", async () => {
  for (const [locale, title, context, output, fast, defaultFast] of [
    ["zh-CN", "模型设置", "上下文窗口（Token）", "输出上限（Token）", "支持 Fast 模式", "默认 Fast"],
    ["en-US", "Model settings", "Context window (tokens)", "Maximum output (tokens)", "Fast mode", "Default Fast"],
  ]) {
    const app = await models({ "fixture.unassigned": "yes" }, locale);
    expect(app.shows("models-row-legacy")).toBe(true);
    expect(app.shows("models-settings-legacy")).toBe(false);
    expect(app.storage()["fixture.limitsReads"]).toBeUndefined();
    expect(app.storage()["fixture.priceReads"]).toBeUndefined();
    for (const selector of ["models-context-alpha", "models-settings-alpha", "models-test-alpha", "models-default-alpha"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    await app.press("models-settings-alpha");
    expect(app.accessibility("role:dialog")?.name).toContain(title);
    expect(app.accessibility("model-settings-title")?.name).toContain("alpha-1");
    expect(app.accessibility("model-settings-tab-limits")?.checked).toBe("true");
    expect(app.accessibility("model-settings-tab-pricing")?.checked).toBe("false");
    expect(app.storage()["fixture.priceReads"]).toBeUndefined();
    expect(app.accessibility("limits-context")?.name).toBe(context);
    expect(app.accessibility("limits-output")?.name).toBe(output);
    expect(app.accessibility("limits-fast")?.name).toBe(fast);
    expect(app.accessibility("limits-default-fast")?.name).toBe(defaultFast);
    for (const selector of ["model-settings-title", "model-settings-tab-limits", "model-settings-tab-pricing", "model-settings-close"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    for (const field of ["display-name", "display-name-hint", "context", "output", "default-context", "default-effort", "fast", "default-fast", "hint", "scope", "cancel", "save"]) {
      expect(app.layout(`limits-${field}`)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.texts().join(" ")).not.toContain("%{");
    expect(draft(app)).toEqual(["", ""]);
    await app.type("limits-context", "8192");
    await app.keyboard.press("escape");
    expect(app.shows("limits-save")).toBe(false);
    await app.press("models-settings-alpha");
    expect(draft(app)).toEqual(["", ""]);
    await app.press("limits-cancel");
    expect(app.storage()["fixture.limitsWrites"]).toBeUndefined();
    localOnly(app);
  }
});

test("limits round trip independent fields and only advance the model version when values change", async () => {
  const app = await models();
  expect(app.accessibility("models-context-alpha")?.name).toBe("Default context 200K");
  await app.press("models-settings-alpha");
  for (const [contextWindowTokens, maxOutputTokens, badge] of [
    ["1", "", "Context 1"],
    ["1", "", "Context 1"],
    ["", "1", "Default context 200K"],
    ["2147483647", "2147483647", "Context 2147.5M"],
    ["", "", "Default context 200K"],
  ]) {
    for (const [input, value] of [["limits-context", contextWindowTokens], ["limits-output", maxOutputTokens]]) {
      if (app.value(input)) await app.clear(input);
      if (value) await app.type(input, value);
    }
    await app.press("limits-save");
    expect(app.shows("limits-save")).toBe(false);
    expect(app.accessibility("models-context-alpha")?.name).toBe(badge);
    expect(JSON.parse(app.storage()["fixture.limitsSaved"])).toEqual({ id: "alpha", contextWindowTokens, maxOutputTokens });
    await app.press("models-settings-alpha");
    expect(draft(app)).toEqual([contextWindowTokens, maxOutputTokens]);
  }
  const reads = JSON.parse(app.storage()["fixture.limitsReads"]);
  expect(JSON.parse(app.storage()["fixture.limitsWrites"])).toEqual(reads.slice(0, -1));
  expect(reads[0].version).not.toBe(reads[1].version);
  expect(reads[1].version).toBe(reads[2].version);
  expect(reads[4].version).not.toBe(reads[5].version);
  localOnly(app);
});

test("model limits stay separate for identical names on different channels", async () => {
  const app = await models({ "fixture.orderCatalog": "same" });
  await app.type("models-search", "long-0");
  await app.press("models-settings-shared-1");
  await app.type("limits-context", "8192");
  await app.type("limits-output", "512");
  await app.press("limits-save");
  expect(app.value("models-search")).toBe("long-0");
  await app.press("models-settings-shared-0");
  expect(draft(app)).toEqual(["", ""]);
  await app.type("limits-output", "1");
  await app.press("limits-cancel");
  await app.press("models-settings-shared-1");
  expect(draft(app)).toEqual(["8192", "512"]);
  expect(JSON.parse(app.storage()["fixture.limitsWrites"])).toEqual([JSON.parse(app.storage()["fixture.limitsReads"])[0]]);
  expect(JSON.parse(app.storage()["fixture.limitsSaved"]).id).toBe("shared-1");
  localOnly(app);
});

test("invalid model limits and output above the context window never reach the gateway", async () => {
  const app = await models();
  await app.press("models-settings-alpha");
  for (const field of ["limits-context", "limits-output"]) {
    for (const text of ["0", "-1", "+1", " 1", "1 ", "１", "1.5", "1e3", "2147483648", "9".repeat(64)]) {
      await app.paste(field, { text });
      await app.press("limits-save");
      expect(app.shows("limits-invalid")).toBe(true);
      expect(app.accessibility("limits-invalid")?.name).toContain("2147483647");
      await app.clear(field);
    }
  }
  await app.type("limits-context", "1024");
  await app.type("limits-output", "1025");
  await app.press("limits-save");
  expect(app.accessibility("limits-invalid")?.name).toBe("Maximum output cannot exceed the context window.");
  expect(app.storage()["fixture.limitsWrites"]).toBeUndefined();
  await app.clear("limits-output");
  await app.type("limits-output", "1024");
  expect(app.shows("limits-invalid")).toBe(false);
  await app.press("limits-save");
  expect(JSON.parse(app.storage()["fixture.limitsSaved"]).maxOutputTokens).toBe("1024");
  localOnly(app);
});

test("model limits retry failed reads and writes without exposing errors or discarding the draft", async () => {
  for (const error of ["PRIVATE_LIMIT_ERROR", "model limits conflict"]) {
    const app = await models({ "fixture.limitsLoadError": error, "fixture.limitsSaveError": error });
    const conflict = error === "model limits conflict" ? "Check for conflicts with older settings or extra parameters." : undefined;
    await app.press("models-settings-beta");
    expect(app.accessibility("limits-load-error")?.name).toBe(conflict ?? "Could not load model limits. Try again.");
    expect(app.enabled("limits-save")).toBe(false);
    await app.press("limits-retry");
    await app.type("limits-output", "64");
    await app.press("limits-save");
    expect(app.accessibility("limits-save-error")?.name).toBe(conflict ?? "Could not save model limits. Try again.");
    expect(app.shows("desktop-error")).toBe(false);
    expect(app.texts().join(" ")).not.toContain(error);
    expect(draft(app)).toEqual(["", "64"]);
    expect(app.storage()["fixture.limitsSaved"]).toBeUndefined();
    await app.press("limits-save");
    expect(app.shows("limits-save")).toBe(false);
    expect(JSON.parse(app.storage()["fixture.limitsSaved"])).toEqual({ id: "beta", contextWindowTokens: "", maxOutputTokens: "64" });
    const reads = JSON.parse(app.storage()["fixture.limitsReads"]);
    expect(reads).toHaveLength(2);
    expect(JSON.parse(app.storage()["fixture.limitsWrites"])).toEqual(reads);
    localOnly(app);
  }
});

test("a cancelled load cannot overwrite a different draft and pending saves block dismissal and tab switches", async () => {
  const app = await models({ "fixture.slowLimitsRead": "alpha", "fixture.slowLimitsWrite": "beta" });
  await app.press("models-settings-alpha");
  expect(app.shows("limits-loading")).toBe(true);
  expect(app.enabled("limits-save")).toBe(false);
  await app.press("limits-cancel");
  await app.press("models-settings-beta");
  await app.type("limits-output", "256");
  await app.wait(800);
  expect(draft(app)).toEqual(["", "256"]);
  await app.press("limits-save");
  for (const field of ["context", "output", "default-context", "default-effort", "fast", "default-fast", "cancel", "save"]) expect(app.enabled(`limits-${field}`)).toBe(false);
  for (const control of ["model-settings-tab-limits", "model-settings-tab-pricing", "model-settings-close"]) {
    expect(app.enabled(control)).toBe(false);
  }
  await app.press("model-settings-backdrop", { position: { x: 8, y: 8 } });
  expect(app.shows("limits-save")).toBe(true);
  await app.wait(800);
  expect(app.shows("limits-save")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.limitsWrites"])).toHaveLength(1);
  expect(JSON.parse(app.storage()["fixture.limitsSaved"])).toMatchObject({ id: "beta", maxOutputTokens: "256" });
  localOnly(app);
});

test("a late read for an obsolete model version cannot be edited or retried", async () => {
  const app = await models({ "fixture.testChanged": "version", "fixture.missedChange": "yes", "fixture.slowLimitsRead": "alpha" });
  await app.press("models-settings-alpha");
  expect(app.shows("limits-loading")).toBe(true);
  await app.host.send("changeModel", {});
  await app.wait(800);
  expect(app.shows("limits-stale")).toBe(true);
  expect(app.shows("limits-retry")).toBe(false);
  expect(app.enabled("limits-save")).toBe(false);
  expect(app.enabled("limits-cancel")).toBe(true);
  expect(app.storage()["fixture.limitsWrites"]).toBeUndefined();
  localOnly(app);
});

test("a default change keeps the current model limits editable without reloading the draft", async () => {
  const app = await models({ "fixture.testChanged": "default" });
  await app.press("models-settings-alpha");
  await app.type("limits-output", "256");
  await app.host.send("changeModel", {});
  expect(draft(app)).toEqual(["", "256"]);
  expect(app.shows("limits-stale")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.limitsReads"])).toHaveLength(1);
  await app.press("limits-save");
  expect(JSON.parse(app.storage()["fixture.limitsSaved"])).toMatchObject({ id: "alpha", maxOutputTokens: "256" });
  expect(app.shows("models-default-beta")).toBe(true);
  localOnly(app);
});

test("model version changes preserve the limits draft and prevent writes even after a missed refresh", async () => {
  for (const missed of [false, true]) {
    const app = await models({ "fixture.testChanged": "version", "fixture.missedChange": missed ? "yes" : "" });
    await app.press("models-settings-alpha");
    await app.type("limits-context", "4096");
    await app.type("limits-output", "256");
    await app.host.send("changeModel", {});
    if (missed) {
      expect(app.enabled("limits-save")).toBe(true);
      await app.press("limits-save");
      expect(JSON.parse(app.storage()["fixture.limitsWrites"])).toEqual(JSON.parse(app.storage()["fixture.limitsReads"]));
    } else {
      expect(app.storage()["fixture.limitsWrites"]).toBeUndefined();
    }
    expect(app.shows("limits-stale")).toBe(true);
    expect(draft(app)).toEqual(["4096", "256"]);
    for (const field of ["context", "output", "save"]) expect(app.enabled(`limits-${field}`)).toBe(false);
    expect(app.storage()["fixture.limitsSaved"]).toBeUndefined();
    await app.press("limits-cancel");
    await app.press("refresh");
    await app.press("models-settings-alpha");
    expect(draft(app)).toEqual(["", ""]);
    expect(app.enabled("limits-save")).toBe(true);
    const reads = JSON.parse(app.storage()["fixture.limitsReads"]);
    expect(reads).toHaveLength(2);
    expect(reads[0].version).not.toBe(reads[1].version);
    localOnly(app);
  }
});

test("model display name alias updates the visible label without changing model identity", async () => {
  const app = await models();
  await app.press("models-settings-alpha");
  expect(app.layout("limits-display-name")).toMatchObject({ hidden: false, clipped: false });
  expect(app.value("limits-display-name")).toBe("");
  await app.paste("limits-display-name", { text: "  My\nCustom\tAlpha  " });
  await app.press("limits-save");
  expect(app.shows("limits-save")).toBe(false);
  expect(app.shows("models-row-alpha")).toBe(true);
  expect(app.shows("models-row-alpha >> text:My Custom Alpha")).toBe(true);
  expect(JSON.parse(app.storage()["fixture.limitsSaved"])).toEqual({
    id: "alpha",
    displayName: "My Custom Alpha",
    contextWindowTokens: "",
    maxOutputTokens: "",
  });

  await app.press("models-settings-alpha");
  expect(app.value("limits-display-name")).toBe("My Custom Alpha");
  await app.clear("limits-display-name");
  await app.press("limits-save");
  expect(app.shows("models-row-alpha")).toBe(true);
  expect(app.shows("models-row-alpha >> text:alpha-1")).toBe(true);
  expect(JSON.parse(app.storage()["fixture.limitsSaved"])).toEqual({
    id: "alpha",
    contextWindowTokens: "",
    maxOutputTokens: "",
  });
  localOnly(app);
});

test("model default context and effort presets round trip, support custom windows, and flag fallbacks", async () => {
  const app = await models();
  await app.press("models-settings-alpha");
  expect(app.shows("limits-default-context >> text:Follow global setting")).toBe(true);
  expect(app.shows("limits-default-effort >> text:Model default")).toBe(true);

  await app.press("limits-default-context");
  await app.press("500K");
  await app.press("limits-default-effort");
  await app.press("High");
  await app.press("limits-save");
  expect(app.shows("limits-save")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.limitsSaved"])).toEqual({
    id: "alpha",
    contextWindowTokens: "",
    maxOutputTokens: "",
    defaultContext: "500k",
    defaultEffort: "high",
  });

  // Lowering the context window below the saved 500K preset surfaces the fallback indicator,
  // and offers the custom window as a selectable context preset.
  await app.press("models-settings-alpha");
  expect(app.shows("limits-default-context >> text:500K")).toBe(true);
  expect(app.shows("limits-default-effort >> text:High")).toBe(true);
  await app.type("limits-context", "128000");
  expect(app.shows("limits-default-context >> text:500K (fallback)")).toBe(true);

  await app.press("limits-default-context");
  await app.press("128K (Custom)");
  await app.press("limits-default-effort");
  await app.press("Off");
  await app.press("limits-save");
  expect(JSON.parse(app.storage()["fixture.limitsSaved"])).toEqual({
    id: "alpha",
    contextWindowTokens: "128000",
    maxOutputTokens: "",
    defaultContext: "128000",
    defaultEffort: "none",
  });

  // Resetting back to Follow global setting and Model default clears both presets.
  await app.press("models-settings-alpha");
  expect(app.shows("limits-default-context >> text:128K (Custom)")).toBe(true);
  expect(app.shows("limits-default-effort >> text:Off")).toBe(true);
  await app.press("limits-default-context");
  await app.press("Follow global setting");
  await app.press("limits-default-effort");
  await app.press("Model default");
  await app.press("limits-save");
  expect(JSON.parse(app.storage()["fixture.limitsSaved"])).toEqual({
    id: "alpha",
    contextWindowTokens: "128000",
    maxOutputTokens: "",
  });
  localOnly(app);
});

test("model default fast preset round trips and resets when fast capability is disabled", async () => {
  const app = await models();
  await app.press("models-settings-alpha");
  expect(app.enabled("limits-fast")).toBe(true);
  expect(app.accessibility("limits-fast")?.checked).toBe("true");
  expect(app.enabled("limits-default-fast")).toBe(true);
  expect(app.accessibility("limits-default-fast")?.checked).toBe("false");

  // Enabling defaultFast saves and reads back.
  await app.press("limits-default-fast");
  expect(app.accessibility("limits-default-fast")?.checked).toBe("true");
  await app.press("limits-save");
  expect(app.shows("limits-save")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.limitsSaved"])).toEqual({
    id: "alpha",
    contextWindowTokens: "",
    maxOutputTokens: "",
    defaultFast: true,
  });

  await app.press("models-settings-alpha");
  expect(app.accessibility("limits-fast")?.checked).toBe("true");
  expect(app.accessibility("limits-default-fast")?.checked).toBe("true");

  // Disabling fast capability immediately resets and disables defaultFast.
  await app.press("limits-fast");
  expect(app.accessibility("limits-fast")?.checked).toBe("false");
  expect(app.accessibility("limits-default-fast")?.checked).toBe("false");
  expect(app.enabled("limits-default-fast")).toBe(false);
  await app.press("limits-save");
  expect(app.shows("limits-save")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.limitsSaved"])).toEqual({
    id: "alpha",
    contextWindowTokens: "",
    maxOutputTokens: "",
    fast: false,
  });

  // Readback keeps both disabled; re-enabling fast capability leaves defaultFast off until chosen.
  await app.press("models-settings-alpha");
  expect(app.accessibility("limits-fast")?.checked).toBe("false");
  expect(app.accessibility("limits-default-fast")?.checked).toBe("false");
  expect(app.enabled("limits-default-fast")).toBe(false);
  await app.press("limits-fast");
  expect(app.accessibility("limits-fast")?.checked).toBe("true");
  expect(app.enabled("limits-default-fast")).toBe(true);
  expect(app.accessibility("limits-default-fast")?.checked).toBe("false");
  await app.press("limits-save");
  expect(JSON.parse(app.storage()["fixture.limitsSaved"])).toEqual({
    id: "alpha",
    contextWindowTokens: "",
    maxOutputTokens: "",
  });

  await app.press("models-settings-alpha");
  expect(app.accessibility("limits-fast")?.checked).toBe("true");
  expect(app.accessibility("limits-default-fast")?.checked).toBe("false");
  localOnly(app);
});
