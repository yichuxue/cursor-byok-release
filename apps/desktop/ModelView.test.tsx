import { expect, open, test } from "nsh/test";

function desktop(storage: Record<string, string> = {}, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, clock: {}, storage, network: {},
  });
}

test("model names open all history by stable ID and preserve the model view on return", async () => {
  for (const [locale, action] of [
    ["zh-CN", "查看全部调用记录"], ["en-US", "View all requests"], ["pt-BR", "Ver todas as solicitações"],
  ]) {
    const app = await desktop({ "fixture.orderCatalog": "same" }, locale);
    await app.press("nav-models");
    await app.press("channels-toggle-north");
    await app.type("models-search", "long-0");
    for (const id of ["shared-0", "shared-1"]) {
      const trigger = `models-history-${id}`;
      expect(app.accessibility(trigger)).toMatchObject({ role: "button", disabled: false });
      expect(app.accessibility(trigger)?.name).toContain(action);
      expect(app.accessibility(trigger)?.name).toContain(id);
      for (const button of [trigger, `models-pricing-${id}`, `models-test-${id}`, `models-set-default-${id}`]) {
        expect(app.layout(button)).toMatchObject({ hidden: false, clipped: false });
      }
      await app.press(trigger);
      expect(app.accessibility("nav-calls")?.selected).toBe(true);
      expect(JSON.parse(app.storage()["fixture.callQuery"]).scope).toEqual({ modelIds: [id] });
      expect(app.accessibility("calls-scope")?.name).toContain(id);
      await app.press("nav-models");
      expect(app.value("models-search")).toBe("long-0");
    }
    await app.press("models-clear");
    expect(app.accessibility("channels-toggle-north")?.expanded).toBe(false);
    expect(app.shows("models-row-shared-0")).toBe(false);
    expect(app.storage()["fixture.channelWrites"]).toBeUndefined();
    expect(app.storage()["fixture.discoveries"]).toBeUndefined();
    expect(app.storage()["fixture.tests"]).toBeUndefined();
    expect(app.requests()).toEqual([]);
  }
});

test("model history clears previous call filters and includes archived pages without matching a retired ID", async () => {
  const app = await desktop({ "fixture.history": "25", "fixture.alphaHistory": "yes" });
  await app.press("nav-calls");
  await app.press("calls-source");
  await app.press("API");
  await app.press("calls-filter-error");
  await app.type("calls-search", "beta-2");
  await app.wait(200);
  await app.press("calls-edit-scope");
  await app.press("range-day");
  await app.press("range-apply");
  expect(app.shows("call-status-two")).toBe(true);
  await app.press("nav-models");
  await app.press("models-history-alpha");
  const query = JSON.parse(app.storage()["fixture.callQuery"]);
  expect(query).toMatchObject({ page: 1, status: "all", source: null, search: "", routes: [] });
  expect(query.scope).toEqual({ modelIds: ["alpha"] });
  expect(app.shows("call-status-one")).toBe(true);
  await app.press("Next page");
  expect(app.shows("call-status-call-23")).toBe(true);
  await app.press("nav-models");
  await app.press("models-history-beta");
  expect(JSON.parse(app.storage()["fixture.callQuery"])).toMatchObject({ page: 1, scope: { modelIds: ["beta"] } });
  expect(app.shows("call-status-two")).toBe(false);
  expect(app.requests()).toEqual([]);
});

test("model search and collapsed channels survive navigation and window recreation in memory", async () => {
  for (const locale of ["zh-CN", "en-US", "pt-BR"]) {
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

test("restoring model filters never restores a test approval or channel draft", async () => {
  const app = await desktop();
  await app.press("nav-models");
  await app.type("models-search", "beta");
  await app.press("models-test-beta");
  expect(app.shows("models-send")).toBe(true);
  await app.press("nav-overview");
  await app.press("nav-models");
  expect(app.shows("models-send")).toBe(false);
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

test("first-use model selection clears a stale search and reveals every channel without sending", async () => {
  const app = await desktop({ "fixture.history": "0", "fixture.noDefault": "yes" });
  await app.press("nav-models");
  await app.press("channels-toggle-north");
  await app.type("models-search", "no-match");
  expect(app.shows("models-no-results")).toBe(true);
  await app.press("nav-overview");
  await app.press("overview-setup-action");
  expect(app.value("models-search")).toBe("");
  expect(app.shows("setup-choose")).toBe(true);
  expect(app.accessibility("channels-toggle-north")?.expanded).toBe(true);
  expect(app.shows("models-row-alpha")).toBe(true);
  expect(app.shows("models-row-beta")).toBe(true);
  expect(app.shows("models-send")).toBe(false);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});
