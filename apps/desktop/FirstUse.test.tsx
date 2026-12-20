import { expect, open, test } from "nsh/test";

function desktop(storage: Record<string, string> = {}, locale = "en-US", platform: "macos" | "linux" | "windows" = "macos") {
  return open("./src/fixtures/Desktop.tsx", {
    platform, width: 820, height: 558, locale, clock: {}, storage: { "fixture.history": "0", ...storage },
  });
}

test("a completed test never follows the same ID to another recipient or configuration", async () => {
  for (const [change, expected] of [["origin", "1250ms"], ["version", "Failed"]]) {
    const app = await desktop({ "fixture.testChanged": change, "fixture.failed": change === "version" ? "yes" : "" });
    await app.press("overview-setup-action");
    expect(app.accessibility("nav-models")?.selected).toBe(true);
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    await app.press("models-test-alpha");
    expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: expected });
    await app.wait(600);
    expect(app.shows("models-test-status-alpha")).toBe(false);
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
  }
});

test("first use guides channel setup and inline testing without treating a provider test as editor verification", async () => {
  for (const [locale, pendingLabel, caHint] of [
    ["zh-CN", "待验证", "本地根证书"],
    ["en-US", "Pending", "local root CA"],
  ]) {
    const app = await desktop({ "fixture.empty": "yes" }, locale);
    const scope = app.texts().find(text => text.includes(caHint));
    expect(scope).toBeTruthy();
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
    expect(app.texts().join(" ")).not.toContain("protected-path");
    expect(app.texts().join(" ")).not.toContain("fixture-only");
    expect(app.accessibility("models-test-status-channel-1-first")).toMatchObject({ role: "button", name: "1250ms" });
    expect(app.count("role:switch")).toBe(1);
    expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
    await app.press("cursor-toggle");
    expect(app.accessibility("cursor-editor-status")?.name).toBe(pendingLabel);
    await app.window("main").pressClose();
    await app.reopen();
    expect(app.shows("overview-setup")).toBe(false);
    expect(app.shows("overview-heatmap")).toBe(true);
    for (const selector of ["overview-heatmap", "overview-view-calls", "overview-trend", "cursor-toggle", "cursor-editor-status"]) {
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["channel-1-first"]);
    expect(JSON.parse(app.storage()["fixture.cursorWrites"])).toEqual([true]);
  }
});

test("first use opens channel edit when saved channels are missing API keys", async () => {
  const app = await desktop({ "fixture.missingKey": "north,south" });
  await app.press("overview-setup-action");
  expect(app.accessibility("nav-models")?.selected).toBe(true);
  expect(app.shows("models-api-key")).toBe(true);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("failed and canceled first tests stay inline without auto-retrying or enabling Cursor takeover", async () => {
  for (const outcome of ["failed", "slow"]) {
    const app = await desktop({ [`fixture.${outcome}`]: "yes" });
    await app.press("overview-setup-action");
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    await app.press("models-test-alpha");
    if (outcome === "slow") {
      expect(app.shows("models-test-status-alpha >> text:Testing…")).toBe(true);
      await app.press("models-stop-alpha");
      expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "Canceled" });
    } else {
      expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "Failed" });
    }
    expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
    expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
  }
});

test("saving a new provider destination invalidates the old test result without sending", async () => {
  const app = await desktop();
  await app.press("overview-setup-action");
  await app.press("models-test-alpha");
  expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "1250ms" });
  await app.press("channels-edit-north");
  await app.clear("models-url");
  await app.type("models-url", "https://other.invalid");
  await app.type("models-api-key", "fixture-only");
  await app.press("models-save");
  expect(app.shows("models-test-status-alpha")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
});

test("editor status transitions from Pending to Connected only when a Cursor proxy request is observed", async () => {
  const app = await desktop({ "fixture.live": "yes", "fixture.cursorAppState": "running" });
  await app.press("overview-setup-action");
  await app.press("models-test-alpha");
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Pending");
  expect(app.accessibility("cursor-editor-status")?.description).toContain("waiting for the first Cursor request");
  await app.wait(1500);
  expect(app.accessibility("cursor-editor-status")?.name).toBe("Connected");
  expect(app.accessibility("cursor-editor-status")?.description).toContain("verified through the local proxy");
  await app.press("nav-overview");
  expect(app.shows("overview-heatmap")).toBe(true);
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
});

test("inline tests never overwrite existing history or enable Cursor takeover for Gemini", async () => {
  const existing = await desktop({ "fixture.history": "3" });
  await existing.press("nav-models");
  await existing.press("models-test-alpha");
  expect(existing.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "1250ms" });
  await existing.press("nav-overview");
  expect(existing.shows("overview-heatmap")).toBe(true);

  const app = await desktop();
  await app.press("nav-models");
  await app.press("channels-edit-north");
  await app.press("models-protocol-gemini");
  await app.type("models-api-key", "fixture-only");
  await app.press("models-save");
  await app.press("models-test-alpha");
  expect(app.accessibility("models-test-status-alpha")).toMatchObject({ role: "button", name: "1250ms" });
  expect(app.storage()["fixture.cursorWrites"]).toBeUndefined();
  expect(JSON.parse(app.storage()["fixture.tests"])).toEqual(["alpha"]);
});
