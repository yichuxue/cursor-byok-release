import { expect, open, test } from "nsh/test";

function desktop(storage: Record<string, string> = {}, locale = "en-US", platform: "macos" | "linux" | "windows" = "macos") {
  return open("./src/fixtures/Desktop.tsx", {
    platform, width: 820, height: 558, locale, clock: {}, storage: { "fixture.history": "0", ...storage },
  });
}

test("a second click at the test position or Enter never sends a model request", async () => {
  for (const [page, preview, send, cancel] of [
    ["nav-settings", "settings-test", "settings-send", "settings-cancel"],
    ["nav-models", "models-test-alpha", "models-send", "models-cancel-test"],
    ["nav-overview", "overview-setup-action", "models-send", "models-cancel-test"],
  ]) {
    const app = await desktop();
    await app.press(page);
    const original = app.layout(preview)!;
    const center = { x: original.x + original.width / 2, y: original.y + original.height / 2 };
    await app.press(preview);
    expect(app.enabled(send)).toBe(true);
    const approval = app.layout(send)!;
    expect(approval.x + approval.width <= original.x || original.x + original.width <= approval.x
      || approval.y + approval.height <= original.y || original.y + approval.height <= approval.y).toBe(true);
    for (const target of [send, cancel]) {
      const bounds = app.layout(target)!;
      const position = { x: center.x - bounds.x, y: center.y - bounds.y };
      if (position.x >= 0 && position.x < bounds.width && position.y >= 0 && position.y < bounds.height) {
        await app.press(target, { position });
        break;
      }
    }
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    if (!app.shows(send)) {
      await app.press(page);
      await app.press(preview);
    }
    await app.keyboard.press("enter");
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    if (app.shows(cancel)) await app.press(cancel);
    expect(app.shows(send)).toBe(false);
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
});

test("model and settings confirmations expire when the same model's recipient or version changes", async () => {
  for (const scope of ["models", "settings"]) {
    for (const change of ["origin", "protocol", "version", "unknown"]) {
      const app = await desktop({ "fixture.testChanged": change });
      const preview = scope === "models" ? "models-test-alpha" : "settings-test";
      await app.press(`nav-${scope}`);
      await app.press(preview);
      expect(app.enabled(`${scope}-send`)).toBe(true);
      await app.wait(600);
      expect(app.shows(`${scope}-send`)).toBe(false);
      expect(app.storage()["fixture.tests"]).toBeUndefined();
      await app.press(preview);
      if (change === "unknown") {
        expect(app.enabled(`${scope}-send`)).toBe(false);
        expect(app.shows("test-unknown-recipient")).toBe(true);
      } else {
        if (change === "origin") expect(app.accessibility("test-recipient")?.name).toContain("http://other.invalid:8080");
        if (change === "protocol") expect(app.texts().join(" ")).toContain("OpenAI Responses");
        expect(app.enabled(`${scope}-send`)).toBe(true);
      }
      await app.press(scope === "models" ? "models-cancel-test" : "settings-cancel");
      expect(app.storage()["fixture.tests"]).toBeUndefined();
    }
  }
});

test("a disabled model releases the confirmation lock, and a new default needs its own confirmation", async () => {
  const app = await desktop({ "fixture.noDefault": "yes", "fixture.testChanged": "removed" });
  await app.press("nav-models");
  await app.press("models-test-alpha");
  await app.wait(600);
  expect(app.shows("models-send")).toBe(false);
  expect(app.enabled("models-add")).toBe(true);
  await app.press("models-test-beta");
  expect(app.accessibility("test-recipient")?.name).toContain("https://south.invalid");
  await app.press("models-cancel-test");
  expect(app.storage()["fixture.tests"]).toBeUndefined();

  const settings = await desktop({ "fixture.testChanged": "default" });
  await settings.press("nav-settings");
  await settings.press("settings-test");
  await settings.wait(600);
  expect(settings.shows("settings-send")).toBe(false);
  await settings.press("settings-test");
  expect(settings.accessibility("test-recipient")?.name).toContain("https://south.invalid");
  await settings.press("settings-cancel");
  expect(settings.storage()["fixture.tests"]).toBeUndefined();
});

test("ordinary refresh preserves a pending test, and changing the default does not retarget an explicit selection", async () => {
  for (const [scope, change] of [["models", "default"], ["settings", "refresh"]]) {
    const app = await desktop({ "fixture.testChanged": change });
    await app.press(`nav-${scope}`);
    await app.press(scope === "models" ? "models-test-alpha" : "settings-test");
    await app.wait(600);
    expect(app.accessibility("test-recipient")?.name).toContain("https://north.invalid");
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    await app.press(`${scope}-send`);
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
  }
});

test("a completed test never follows the same ID to another recipient or configuration", async () => {
  for (const [change, result] of [["origin", "Test passed"], ["version", "Test failed"]]) {
    const app = await desktop({ "fixture.testChanged": change, "fixture.failed": change === "version" ? "yes" : "" });
    await app.press("overview-setup-action");
    await app.press("models-send");
    expect(app.texts()).toContain(result);
    expect(app.shows("setup-next")).toBe(true);
    await app.wait(600);
    expect(app.texts()).not.toContain(result);
    expect(app.shows("models-dismiss")).toBe(false);
    await app.press("nav-overview");
    expect(app.shows("setup-next")).toBe(false);
    await app.press("nav-settings");
    expect(app.texts()).not.toContain(result);
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
  }
});

test("changing or disabling a model never hides the stop control or attributes cancellation to the replacement", async () => {
  for (const [scope, change] of [["models", "removed"], ["settings", "origin"], ["settings", "default"]]) {
    const app = await desktop({ "fixture.slow": "yes", "fixture.testChanged": change });
    await app.press(`nav-${scope}`);
    await app.press(scope === "models" ? "models-test-alpha" : "settings-test");
    await app.press(`${scope}-send`);
    await app.wait(600);
    expect(app.enabled(`${scope}-stop`)).toBe(true);
    await app.press(`${scope}-stop`);
    expect(app.shows(`${scope}-stop`)).toBe(false);
    expect(app.texts()).not.toContain("Test canceled");
    expect(app.shows("setup-next")).toBe(false);
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
  }
});

test("first use names the selected channel and host before sending, even when the row is filtered out", async () => {
  const app = await desktop({ "fixture.noDefault": "yes" });
  await app.press("overview-setup-action");
  expect(app.shows("models-send")).toBe(false);
  expect(app.shows("setup-choose")).toBe(true);
  await app.press("models-test-beta");
  await app.type("models-search", "north");
  expect(app.shows("models-row-beta")).toBe(false);
  expect(app.shows("setup-choose")).toBe(false);
  expect(app.accessibility("test-recipient")?.name).toBe("https://south.invalid · South");
  expect(app.accessibility("test-stable-id")?.name).toBe("Model ID: beta");
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  await app.press("models-cancel-test");
  expect(app.shows("test-recipient")).toBe(false);
  await app.press("models-set-default-alpha");
  await app.press("nav-settings");
  await app.press("settings-test");
  expect(app.accessibility("test-recipient")?.name).toBe("https://north.invalid · North");
  expect(app.accessibility("test-stable-id")?.name).toBe("Model ID: alpha");
  await app.press("settings-cancel");
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
});

test("first use guides CA trust or Cursor takeover without treating a provider test as editor verification", async () => {
  for (const [locale, off, cursorReady, pendingLabel, caHint] of [
    ["zh-CN", "底栏", "模型选择器", "待验证", "本地根证书"],
    ["en-US", "status bar", "model picker", "Pending", "local CA certificate"],
    ["pt-BR", "barra de status", "seletor do Cursor", "Aguardando", "certificado CA local"],
  ]) {
    const app = await desktop({ "fixture.empty": "yes" }, locale);
    const scope = app.texts().find(text => text.includes(caHint));
    expect(scope).toContain(locale === "zh-CN" ? "文本响应" : locale === "en-US" ? "text reply" : "resposta em texto");
    expect(app.layout(`text:${scope}`)).toMatchObject({ hidden: false, clipped: false });
    expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
    await app.press("overview-setup-action");
    await app.type("channels-name", "Local");
    await app.type("models-url", "https://local.invalid:8443/protected-path");
    await app.type("models-api-key", "fixture-only");
    await app.press("channels-manual");
    await app.type("channels-manual-id", "first");
    await app.press("channels-manual-add");
    await app.press("models-save");
    expect(app.layout("setup-choose")).toMatchObject({ hidden: false, clipped: false });
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    await app.press("models-test-channel-1-first");
    expect(app.accessibility("test-recipient")?.name).toBe("https://local.invalid:8443 · Local");
    expect(app.texts().join(" ")).not.toContain("protected-path");
    expect(app.texts().join(" ")).not.toContain("fixture-only");
    expect(app.layout("test-confirmation")).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout("models-send")).toMatchObject({ hidden: false, clipped: false });
    await app.press("models-send");
    expect(app.count("role:switch")).toBe(1);
    expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
    expect(app.shows("first-use-selection")).toBe(false);
    expect(app.accessibility("setup-next")?.name).toContain(off);
    expect(app.layout("setup-next")).toMatchObject({ hidden: false, clipped: false });
    await app.press("cursor-toggle");
    expect(app.accessibility("cursor-editor-status")?.name).toBe(pendingLabel);
    expect(app.accessibility("setup-next")?.name).toContain(cursorReady);
    expect(app.layout("setup-next")).toMatchObject({ hidden: false, clipped: false });
    await app.window("main").pressClose();
    await app.reopen();
    expect(app.accessibility("setup-next")?.name).toContain(cursorReady);
    for (const selector of ["setup-next", "overview-view-calls", "overview-trend", "cursor-toggle", "cursor-editor-status"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    await app.press("setup-dismiss");
    expect(app.shows("setup-next")).toBe(false);
    expect(app.shows("overview-heatmap")).toBe(true);
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["channel-1-first"]);
    expect(JSON.parse(app.storage()["fixture.cursorWrites"])).toEqual([true]);
  }
});

test("first use directs users to System settings when the local CA certificate is not trusted yet", async () => {
  const app = await desktop({ "fixture.caState": "missing" });
  await app.press("overview-setup-action");
  await app.press("models-send");
  expect(app.accessibility("setup-next")?.name).toContain("System settings");
  expect(app.accessibility("setup-next")?.name).toContain("CA certificate");
});

test("failed and canceled first tests require another confirmation, not an automatic retry or an enable", async () => {
  for (const outcome of ["failed", "slow"]) {
    const app = await desktop({ [`fixture.${outcome}`]: "yes" });
    await app.press("overview-setup-action");
    await app.press("models-send");
    if (outcome === "slow") {
      expect(app.shows("setup-next")).toBe(false);
      await app.press("models-stop");
      expect(app.texts()).toContain("Test canceled");
    } else {
      expect(app.texts()).toContain("Test failed");
    }
    expect(app.accessibility("setup-next")?.name).toContain("provider may have received");
    await app.press("models-test-alpha");
    expect(app.shows("setup-next")).toBe(false);
    expect(app.shows("models-send")).toBe(true);
    await app.press("models-cancel-test");
    expect(app.accessibility("setup-next")?.name).toContain("requires confirmation");
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
    expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
  }
});

test("saving a new provider destination invalidates the old test result without sending", async () => {
  const app = await desktop();
  await app.press("overview-setup-action");
  await app.press("models-send");
  expect(app.shows("setup-next")).toBe(true);
  await app.press("channels-edit-north");
  await app.clear("models-url");
  await app.type("models-url", "https://other.invalid");
  await app.type("models-api-key", "fixture-only");
  await app.press("models-save");
  expect(app.shows("setup-next")).toBe(false);
  expect(app.texts()).not.toContain("Test passed");
  await app.press("models-test-alpha");
  expect(app.accessibility("test-recipient")?.name).toBe("https://other.invalid · North");
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
});

test("editor status transitions from Pending to Connected only when a Cursor proxy request is observed", async () => {
  const app = await desktop({ "fixture.live": "yes", "fixture.cursorAppState": "running" });
  await app.press("overview-setup-action");
  await app.press("models-send");
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Pending");
  expect(app.accessibility("cursor-editor-status")?.description).toContain("waiting for the first Cursor request");
  await app.wait(1500);
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Connected");
  expect(app.accessibility("cursor-editor-status")?.description).toContain("verified through the local proxy");
  await app.press("nav-overview");
  await app.press("setup-dismiss");
  expect(app.shows("overview-heatmap")).toBe(true);
  expect(app.shows("setup-next")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
});

test("test guidance never overwrites existing history or treats a Gemini text test as Cursor Agent support", async () => {
  const existing = await desktop({ "fixture.history": "3" });
  await existing.press("nav-settings");
  await existing.press("settings-test");
  await existing.press("settings-send");
  expect(existing.texts()).toContain("Test passed");
  expect(existing.shows("setup-next")).toBe(false);
  await existing.press("nav-overview");
  expect(existing.shows("overview-heatmap")).toBe(true);

  const app = await desktop();
  await app.press("nav-models");
  await app.press("channels-edit-north");
  await app.press("models-protocol-gemini");
  await app.type("models-api-key", "fixture-only");
  await app.press("models-save");
  await app.press("models-test-alpha");
  await app.press("models-send");
  expect(app.texts()).toContain("Test passed");
  expect(app.shows("setup-next")).toBe(false);
  expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
});
