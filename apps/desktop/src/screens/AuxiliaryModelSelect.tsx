import type { Snapshot } from "cursor-byok/native";
import { Image, Text, token, View } from "nsh";
import { Select, Tooltip, type SelectItem } from "nsh/base";
import { t } from "nsh/i18n";
import downIcon from "../../assets/mdi/chevron-down.svg";

export type AuxiliaryOption = SelectItem & { blocked?: boolean; testVersion?: string };

export function modelChoices(snapshot: Snapshot, empty: string): AuxiliaryOption[] {
  const channels = new Map(snapshot.channels.map(channel => [channel.id, channel]));
  const seen = new Set<string>();
  const repeated = new Set<string>();
  const options = snapshot.models.map(row => {
    const channel = channels.get(row.channelId);
    const title = [channel?.name ?? t("channels.unassigned"), URL.parse(channel?.baseUrl ?? "")?.host, row.name,
      row.name !== row.model ? row.model : ""].filter(Boolean).join(" · ");
    if (seen.has(title) || !channel) repeated.add(title);
    seen.add(title);
    return { value: row.id, title, blocked: channel?.hasEnabledGrant === false, testVersion: row.testVersion };
  });
  for (const item of options) if (repeated.has(item.title)) item.title += ` · ${item.value}`;
  return [{ value: "", title: empty }, ...options];
}

interface ModelChoice {
  id: string;
  options: SelectItem[];
  missing: string;
}

export function ModelLabel(props: ModelChoice & { testID?: string }) {
  const title = () => props.options.find(option => option.value === props.id)?.title ?? props.missing;
  return (
    <Text testID={props.testID} accessibilityLabel={title()} class="min-w-0 flex-1 truncate text-[13px] text-foreground" tooltip={
      <Tooltip class="max-w-[500px] rounded-md border border-border bg-card px-2 py-1 shadow-sm">
        <Text class="text-xs text-foreground">{title()}</Text>
      </Tooltip>
    }>{title()}</Text>
  );
}

export function AuxiliaryModelSelect(props: ModelChoice & {
  testID: string;
  label: string;
  disabled: boolean;
  select: (value: string) => void;
}) {
  return (
    <View class="min-w-0 gap-1.5">
      <Text class="text-xs font-medium text-foreground">{props.label}</Text>
      <Select accessibilityLabel={props.label} items={props.options} value={props.id} disabled={props.disabled} cover={false} offset={4}
        onChange={({ value }) => { if (value != null) props.select(value); }}
        popupClass="rounded-lg border border-border bg-card p-1 shadow-md"
        itemClass="h-8 justify-center rounded-md px-2 text-xs text-foreground focus:bg-muted selected:bg-accent selected:focus:bg-accent selected:text-primary"
        trigger={
          <View testID={props.testID} class="h-8 flex-row items-center gap-2 rounded-lg border border-input bg-background px-2.5 hover:bg-muted focus-visible:ring-2 focus-visible:ring-primary">
            <ModelLabel id={props.id} options={props.options} missing={props.missing} />
            <Image src={downIcon} class="size-3.5" style={{ tintColor: token("muted-foreground") }} />
          </View>
        } />
    </View>
  );
}
