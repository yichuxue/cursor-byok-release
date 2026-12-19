import type { CallAttempt } from "cursor-byok/native";
import { expect, open, test } from "nsh/test";

const sharedId = "cursor:one";
const official = `id:call-row-["cursor_official","${sharedId}"] >> id:call-status-${sharedId}`;
const local = `id:call-row-["external_api","${sharedId}"] >> id:call-status-${sharedId}`;

async function attemptTimeline(timestamps: Partial<CallAttempt>, locale = "en-US") {
  const attempt: CallAttempt = {
    id: "one-1", number: 1, modelId: "alpha-1", protocol: "openai-chat", status: "completed", sendState: "response_received",
    ...timestamps,
  };
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, storage: { "fixture.attempts.one": JSON.stringify([attempt]) }, network: {},
  });
  await app.press("nav-calls");
  await app.press("call-status-one");
  await app.press("call-tab-attempts");
  return app;
}

test("the local timeline keeps six recorded timestamps at millisecond precision in each minimum window", async () => {
  const start = new Date(2026, 11, 17, 10, 45, 32).getTime();
  for (const [locale, title, eventLabel, textLabel] of [
    ["zh-CN", "时间线（本地时间）", "首个事件", "首段文本"],
    ["en-US", "Timeline (local time)", "First event", "First text"],
    ["pt-BR", "Linha do tempo (hora local)", "Primeiro evento", "Primeiro texto"],
  ]) {
    const app = await attemptTimeline({
      createdAtMs: start, startedAtMs: start + 5, responseAtMs: start + 40,
      firstEventAtMs: start + 37, firstTextAtMs: start + 37, finishedAtMs: start + 1234,
    }, locale);
    expect(app.accessibility("attempt-1-timeline")?.name).toContain(title);
    expect(app.accessibility("attempt-1-timeline")?.expanded).toBe(false);
    expect(app.accessibility("attempt-1-sent")?.name).toBe("12-17 10:45:32");
    expect(app.shows("attempt-1-created")).toBe(false);
    await app.press("attempt-1-timeline");
    expect(app.accessibility("attempt-1-timeline")?.expanded).toBe(true);
    expect(app.accessibility("attempt-1-first-event-at")?.description).toBe(eventLabel);
    expect(app.accessibility("attempt-1-first-text-at")?.description).toBe(textLabel);
    for (const [field, seconds] of [
      ["created", "32.000"], ["sent", "32.005"], ["response", "32.040"],
      ["first-event-at", "32.037"], ["first-text-at", "32.037"], ["finished", "33.234"],
    ]) {
      const selector = `attempt-1-${field}`;
      expect(app.layout(selector)).toMatchObject({ hidden: false, clipped: false });
      expect(app.accessibility(selector)?.name).toBe(`2026-12-17 10:45:${seconds}`);
    }
    expect(app.accessibility("attempt-1-duration")?.name).toBe("—");
    await app.press("attempt-1-timeline");
    expect(app.shows("attempt-1-first-event-at")).toBe(false);
    expect(app.accessibility("attempt-1-finished")?.name).toBe("12-17 10:45:33");
    expect(app.storage()["fixture.attemptReads"]).toBe(JSON.stringify(["one"]));
    expect(app.requests()).toEqual([]);
  }
});

test("a recorded epoch differs from absent events even when the attempt has latency measurements", async () => {
  const app = await attemptTimeline({ createdAtMs: 0, startedAtMs: 0, firstEventAtMs: null, durationMs: 0, ttfbMs: 0, ttftMs: 50 });
  await app.press("attempt-1-timeline");
  const epoch = app.accessibility("attempt-1-created")!.name;
  expect(epoch.endsWith(".000")).toBe(true);
  expect(app.accessibility("attempt-1-sent")?.name).toBe(epoch);
  for (const field of ["response", "first-event-at", "first-text-at", "finished"]) {
    expect(app.accessibility(`attempt-1-${field}`)?.name).toBe("—");
  }
  expect(app.accessibility("attempt-1-duration")?.name).toBe("0 ms");
});

async function collidingCalls() {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale: "en-US", clock: {}, storage: {
      "fixture.official": "collision",
      [`fixture.attempts.${sharedId}`]: JSON.stringify([{
        id: "local-attempt", number: 1, status: "error", sendState: "failed_before_send",
        destination: "south.invalid", modelId: "beta-2", protocol: "anthropic",
      }]),
    },
  });
  await app.press("nav-calls");
  return app;
}

test("official and local calls sharing an ID keep independent sessions and send attempts across source filters", async () => {
  const app = await collidingCalls();
  for (const [trigger, session, source] of [
    [official, "thread-a", ""], [local, "thread-b", ""], [official, "thread-a", "Cursor"], [local, "thread-b", "API"],
  ]) {
    if (source) {
      await app.press("calls-source");
      await app.press(source);
      expect(app.shows(trigger === official ? local : official)).toBe(false);
    }
    await app.press(trigger);
    expect(app.accessibility("call-requested")?.name).toBe("beta-2");
    expect(app.accessibility("call-destination")?.name).toBe(trigger === official ? "—" : "south.invalid");
    await app.press("call-tab-identifiers");
    expect(app.accessibility("call-id")?.name).toBe(sharedId);
    expect(app.accessibility("call-session-id")?.name).toBe(session);
    await app.press("call-tab-attempts");
    if (trigger === official) {
      expect(app.texts()).toContain("Official Cursor traces do not include local model send attempts.");
      expect(app.shows("call-attempts-list")).toBe(false);
    } else {
      expect(app.accessibility("attempt-1-destination")?.name).toBe("south.invalid");
    }
    await app.keyboard.press("escape");
  }
  expect(JSON.parse(app.storage()["fixture.attemptReads"])).toEqual([sharedId, sharedId]);
});

test("removing the open official trace leaves the same-ID local call closed and unselected", async () => {
  const app = await collidingCalls();
  await app.press(official);
  await app.press("call-tab-identifiers");
  await app.press("call-id-select");
  expect(app.accessibility("call-id-select")?.selected).toBe(true);
  await app.host.send("removeOfficialTrace");
  expect(app.shows(official)).toBe(false);
  expect(app.shows("call-id-select")).toBe(false);
  expect(app.shows("call-tab-details")).toBe(false);
  await app.press(local);
  expect(app.accessibility("call-requested")?.name).toBe("beta-2");
  await app.press("call-tab-identifiers");
  expect(app.accessibility("call-id-select")?.selected).toBe(false);
  expect(app.accessibility("call-session-id")?.name).toBe("thread-b");
  expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
});
