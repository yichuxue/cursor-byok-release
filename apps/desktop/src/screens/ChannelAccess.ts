import type { ChannelRow, ModelRow, Snapshot } from "../shell/GatewayTypes";

type Scope = Pick<ChannelRow, "baseUrl" | "protocol" | "useFullUrl">;

type ModelSetup =
  | { step: "add" | "enable" | "test" }
  | { step: "key"; channel?: ChannelRow };

export function isChannelEnabled(channel?: Pick<ChannelRow, "enabled">): boolean {
  return channel?.enabled !== false;
}

export function isModelEnabled(model: Pick<ModelRow, "enabled">): boolean {
  return model.enabled !== false;
}

export function isModelActive(model: Pick<ModelRow, "channelId" | "enabled">, channels: readonly Pick<ChannelRow, "id" | "enabled">[]): boolean {
  if (!isModelEnabled(model)) return false;
  if (!model.channelId) return true;
  const channel = channels.find(item => item.id === model.channelId);
  return isChannelEnabled(channel);
}

export function modelSetup({ channels, models }: Pick<Snapshot, "channels" | "models">): ModelSetup {
  const activeModels = models.filter(model => isModelActive(model, channels));
  if (!activeModels.length) return { step: channels.length ? "enable" : "add" };
  const target = activeModels.find(model => model.isDefault) ?? (activeModels.length === 1 ? activeModels[0] : undefined);
  const blocked = new Map(channels.filter(channel => channel.hasEnabledGrant === false).map(channel => [channel.id, channel]));
  if (target) {
    const channel = blocked.get(target.channelId);
    return channel ? { step: "key", channel } : { step: "test" };
  }
  if (activeModels.some(model => !blocked.has(model.channelId))) return { step: "test" };
  const first = activeModels[0].channelId;
  return { step: "key", channel: activeModels.every(model => model.channelId === first) ? blocked.get(first) : undefined };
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
