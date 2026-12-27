import { expect, test } from "nsh/test";
import { isModelActive, modelSetup, sameChannel, sameChannelRevision, sameScope } from "./src/screens/ChannelAccess";
import type { ChannelRow, ModelRow } from "./src/shell/GatewayTypes";

const north: ChannelRow = {
  id: "north", name: "North", revision: "r1", hasEnabledGrant: false,
  protocol: "openai-chat", baseUrl: "https://north.invalid", useFullUrl: false,
  models: [], defaultModel: "",
};
const south: ChannelRow = {
  ...north, id: "south", name: "South", baseUrl: "https://south.invalid", hasEnabledGrant: true,
};

function model(id: string, channel: ChannelRow): ModelRow {
  return {
    id, name: id, model: id, channelId: channel.id, protocol: channel.protocol,
    origin: channel.baseUrl, testVersion: "v1", isDefault: false,
  };
}

const alpha = model("alpha", north);
const beta = model("beta", south);

test("setup asks for the default model's channel key even when another model is ready", () => {
  const channels = [north, south];
  expect(modelSetup({ channels, models: [beta, { ...alpha, isDefault: true }] })).toEqual({ step: "key", channel: north });
  expect(modelSetup({ channels, models: [alpha, beta] })).toEqual({ step: "test" });
});

test("muting the default model's channel redirects setup to the remaining active model", () => {
  const models = [{ ...beta, isDefault: true }, alpha];
  const muted = { ...south, enabled: false };
  expect(modelSetup({ channels: [north, muted], models })).toEqual({ step: "key", channel: north });
  expect(modelSetup({ channels: [north, south], models })).toEqual({ step: "test" });
});

test("without a default, setup names a keyless channel only when all active models share it", () => {
  const channels = [north, { ...south, hasEnabledGrant: false }];
  const models = [alpha, model("gamma", north)];
  expect(modelSetup({ channels, models: [...models, { ...beta, enabled: false }] })).toEqual({ step: "key", channel: north });
  expect(modelSetup({ channels, models: [...models, beta] })).toEqual({ step: "key", channel: undefined });
});

test("models with an empty or unknown channel ID follow their own switch", () => {
  const channels = [{ ...north, enabled: false }];
  for (const channelId of ["", "removed"]) {
    const orphan = { ...beta, channelId };
    const disabled = { ...orphan, enabled: false };
    expect(isModelActive(orphan, channels)).toBe(true);
    expect(modelSetup({ channels, models: [alpha, orphan] })).toEqual({ step: "test" });
    expect(modelSetup({ channels, models: [alpha, disabled] })).toEqual({ step: "enable" });
    expect(modelSetup({ channels: [], models: [disabled] })).toEqual({ step: "add" });
  }
});

test("switching or renaming a channel invalidates the draft even with the same endpoint and revision", () => {
  for (const current of [{ ...north, id: "other" }, { ...north, name: "Renamed" }]) {
    expect(sameScope(north, current)).toBe(true);
    expect(sameChannel(north, current)).toBe(false);
    expect(sameChannelRevision(north, current)).toBe(false);
  }
});

test("a change to the URL path, protocol or full URL mode invalidates the channel draft", () => {
  for (const current of [
    { ...north, baseUrl: "https://north.invalid/v2" },
    { ...north, protocol: "anthropic" },
    { ...north, useFullUrl: true },
  ]) {
    expect(sameScope(north, current)).toBe(false);
    expect(sameChannelRevision(north, current)).toBe(false);
  }
});

test("a refreshed channel keeps its draft current only with a matching nonempty revision", () => {
  const updated = { ...north, revision: "r2" };
  const unversioned = { ...north, revision: "" };
  expect(sameChannelRevision(north, { ...north })).toBe(true);
  expect(sameChannel(north, updated)).toBe(true);
  expect(sameChannelRevision(north, updated)).toBe(false);
  expect(sameChannelRevision(unversioned, { ...unversioned })).toBe(false);
  expect(sameChannel(north, undefined)).toBe(false);
  expect(sameChannelRevision(north, undefined)).toBe(false);
});
