import { expect, open, test } from "nsh/test";

function desktop(storage: Record<string, string> = {}, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, clock: {}, storage, network: {},
  });
}

test("model rows stay aligned under duplicate channel names and preserve search on return", async () => {
  for (const locale of ["zh-CN", "en-US"]) {
    const app = await desktop({ "fixture.orderCatalog": "same" }, locale);
    await app.press("nav-models");
    await app.press("channels-toggle-north");
    await app.type("models-search", "long-0");
    for (const id of ["shared-0", "shared-1"]) {
      expect(app.shows(`models-history-${id}`)).toBe(false);
      for (const button of [`models-context-${id}`, `models-settings-${id}`, `models-test-${id}`, `models-set-default-${id}`]) {
        expect(app.layout(button)).toMatchObject({ hidden: false, clipped: false });
      }
    }
    await app.press("nav-calls");
    await app.press("nav-models");
    expect(app.value("models-search")).toBe("long-0");
    await app.press("models-clear");
    expect(app.accessibility("channels-toggle-north")?.expanded).toBe(false);
    expect(app.shows("models-row-shared-0")).toBe(false);
    expect(app.storage()["fixture.channelWrites"]).toBeUndefined();
    expect(app.storage()["fixture.discoveries"]).toBeUndefined();
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    expect(app.requests()).toEqual([]);
  }
});

test("model search and collapsed channels survive navigation and window recreation in memory", async () => {
  for (const locale of ["zh-CN", "en-US"]) {
    const app = await desktop({}, locale);
    await app.press("nav-models");
    await app.press("channels-toggle-south");
    await app.type("models-search", " BeTa-2 ");
    await app.press("nav-calls");
    await app.press("nav-models");
    expect(app.value("models-search")).toBe(" BeTa-2 ");
    expect(app.shows("models-row-beta")).toBe(true);
    expect(app.shows("channels-row-north")).toBe(false);
    await app.window("main").pressClose();
    expect(app.storage()["fixture.listeners"]).toBe("0");
    await app.reopen();
    expect(app.shows("overview-view-calls")).toBe(true);
    await app.press("nav-models");
    expect(app.value("models-search")).toBe(" BeTa-2 ");
    expect(app.shows("models-row-beta")).toBe(true);
    expect(app.shows("channels-row-north")).toBe(false);
    expect(JSON.stringify(app.storage())).not.toContain(" BeTa-2 ");
    await app.press("models-clear");
    expect(app.accessibility("channels-toggle-south")?.expanded).toBe(false);
    expect(app.shows("models-row-beta")).toBe(false);
    expect(app.shows("models-row-alpha")).toBe(true);
    expect(app.storage()["fixture.starts"]).toBe("1");
    expect(app.storage()["fixture.listeners"]).toBe("1");
  }
});

test("restoring model filters never restores an unsaved channel draft", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.type("models-search", "beta");
  await app.press("nav-overview");
  await app.press("nav-models");
  expect(app.value("models-search")).toBe("beta");
  await app.press("models-add");
  await app.type("channels-name", "Unsaved");
  await app.type("models-api-key", "fixture-only");
  await app.window("main").pressClose();
  await app.reopen();
  await app.press("nav-models");
  expect(app.shows("role:dialog")).toBe(false);
  expect(app.value("models-search")).toBe("beta");
  await app.press("models-add");
  expect(app.value("channels-name")).toBe("");
  expect(app.value("models-api-key")).toBe("");
  expect(JSON.stringify(app.storage())).not.toContain("fixture-only");
  expect(app.storage()["fixture.channelWrites"]).toBeUndefined();
  expect(app.storage()["fixture.discoveries"]).toBeUndefined();
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("first-use model setup clears a stale search and reveals every channel without sending", async () => {
  const app = await desktop({ "fixture.history": "0", "fixture.noDefault": "yes" });
  await app.press("nav-models");
  expect(app.shows("models-default-alpha")).toBe(true);
  await app.press("channels-toggle-north");
  await app.type("models-search", "no-match");
  expect(app.shows("models-no-results")).toBe(true);
  await app.press("nav-overview");
  await app.press("overview-setup-action");
  expect(app.value("models-search")).toBe("");
  expect(app.accessibility("channels-toggle-north")?.expanded).toBe(true);
  expect(app.shows("models-row-alpha")).toBe(true);
  expect(app.shows("models-row-beta")).toBe(true);
  expect(app.shows("models-test-alpha")).toBe(true);
  expect(app.shows("role:dialog")).toBe(false);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});
