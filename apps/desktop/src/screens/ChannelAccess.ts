import type { ChannelRow, ModelRow, Snapshot } from "cursor-byok/native";

type Scope = Pick<ChannelRow, "baseUrl" | "protocol" | "useFullUrl">;

type ModelSetup =
  | { step: "add" | "enable" }
  | { step: "key"; channel?: ChannelRow }
  | { step: "test"; model?: ModelRow };

export function modelSetup({ channels, models }: Pick<Snapshot, "channels" | "models">): ModelSetup {
  if (!models.length) return { step: channels.length ? "enable" : "add" };
  const target = models.find(model => model.isDefault) ?? (models.length === 1 ? models[0] : undefined);
  const blocked = new Map(channels.filter(channel => channel.hasEnabledGrant === false).map(channel => [channel.id, channel]));
  if (target) {
    const channel = blocked.get(target.channelId);
    return channel ? { step: "key", channel } : { step: "test", model: target };
  }
  if (models.some(model => !blocked.has(model.channelId))) return { step: "test" };
  const first = models[0].channelId;
  return { step: "key", channel: models.every(model => model.channelId === first) ? blocked.get(first) : undefined };
}

export function sameScope(channel: ChannelRow, other: Scope) {
  return channel.baseUrl === other.baseUrl && channel.protocol === other.protocol && channel.useFullUrl === other.useFullUrl;
}

export function sameChannel(channel: ChannelRow, current?: ChannelRow) {
  return !!current && channel.id === current.id && channel.name === current.name && sameScope(channel, current);
}

export function sameChannelRevision(channel: ChannelRow, current?: ChannelRow) {
  return !!channel.revision && channel.revision === current?.revision && sameChannel(channel, current);
}
