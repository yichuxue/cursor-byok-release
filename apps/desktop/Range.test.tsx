import { expect, test } from "nsh/test";
import { rangeBounds, rangeModelLabels } from "./src/screens/Range";

test("rolling presets keep the exact time across New Year and never start before the epoch", () => {
  const now = Date.UTC(2026, 0, 1, 0, 5, 30, 123);
  expect(rangeBounds({ preset: "tenMinutes" }, now)).toEqual([Date.UTC(2025, 11, 31, 23, 55, 30, 123), now]);
  expect(rangeBounds({ preset: "hour" }, now)).toEqual([Date.UTC(2025, 11, 31, 23, 5, 30, 123), now]);
  expect(rangeBounds({ preset: "week" }, now)).toEqual([Date.UTC(2025, 11, 25, 0, 5, 30, 123), now]);
  expect(rangeBounds({ preset: "hour" }, 1000)).toEqual([0, 1000]);
});

test("today starts at local midnight and stays nonempty at the first millisecond", () => {
  const midnight = new Date(2026, 0, 1).getTime();
  const now = new Date(2026, 0, 1, 12, 34, 56, 789).getTime();
  expect(rangeBounds({ preset: "today" }, midnight)).toEqual([midnight, midnight + 1]);
  expect(rangeBounds({ preset: "today" }, now)).toEqual([midnight, now]);
});

test("last month starts at local midnight on the matching day or the last day of February", () => {
  // Use dates with a local midnight. Some zones skipped midnight on March 31, 2024.
  for (const [now, start] of [
    [new Date(2020, 2, 31, 15), new Date(2020, 1, 29)],
    [new Date(2025, 2, 31, 15), new Date(2025, 1, 28)],
    [new Date(2026, 0, 12, 15), new Date(2025, 11, 12)],
  ]) {
    expect(rangeBounds({ preset: "month" }, now.getTime())).toEqual([start.getTime(), now.getTime()]);
  }
});

test("a custom range keeps both selected endpoints when refreshed later", () => {
  const startMs = Date.UTC(2024, 1, 29, 23, 59, 50, 123);
  const endMs = Date.UTC(2024, 2, 1, 0, 0, 10, 456);
  const filter = { preset: "custom" as const, startMs, endMs, modelIds: ["alpha"] };
  expect(rangeBounds(filter, Date.UTC(2024, 2, 2))).toEqual([startMs, endMs]);
});

test("only shared model names include IDs and available URL hosts, without repeating the model name", () => {
  const north = {
    channelId: "north", origin: "https://north.invalid:8443/v1", protocol: "openai-chat", testVersion: "1", isDefault: false,
  };
  const labels = rangeModelLabels([
    { ...north, id: "alpha", name: "Chat", model: "chat-v2" },
    { ...north, id: "beta", name: "Fast", model: "fast-v1" },
    { ...north, id: "gamma", channelId: "south", origin: "south.invalid", name: "Chat", model: "Chat" },
    { ...north, id: "delta", name: "Solo", model: "Solo" },
  ]);
  expect([...labels]).toEqual([
    ["alpha", "alpha · north.invalid:8443 · Chat · chat-v2"],
    ["beta", "Fast · fast-v1"],
    ["gamma", "gamma · Chat"],
    ["delta", "Solo"],
  ]);
});
