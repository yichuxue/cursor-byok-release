import type { CallRow } from "../shell/GatewayTypes";
import { platform, Scroll, signal, Text, View, type Signal, type ViewRef } from "nsh";
import { Button } from "nsh/base";
import { t } from "nsh/i18n";
import { trimCallSearch } from "./CallFormat";

function sessionId({ id, conversationId, route }: CallRow) {
  if (!trimCallSearch(conversationId) || conversationId === id || route === "model_test") return;
  if (route === "cursor_official" && id === `cursor:${conversationId}`) return;
  return conversationId;
}

function Identifier(props: { id: string; label: string; value: string; selection: Signal<string | undefined> }) {
  let area: ViewRef;
  function updateSelection(text: string) {
    if (text && text === props.value) props.selection.set(text);
    else if (props.selection() === props.value) props.selection.set(undefined);
  }
  return (
    <View class="gap-1">
      <View class="flex-row items-center justify-between gap-2">
        <Text class="text-xs font-medium text-foreground">{props.label}</Text>
        <Button testID={`${props.id}-select`} accessibilityLabel={`${t("log.selectAll")} · ${props.label}`}
          selected={props.selection() === props.value} onPress={() => area.selectAll()}
          class={`h-6 justify-center rounded-md px-2 focus-visible:ring-2 focus-visible:ring-primary ${
            props.selection() === props.value ? "bg-accent" : "hover:bg-muted"
          }`}>
          <Text class="text-xs font-medium text-primary">{t("log.selectAll")}</Text>
        </Button>
      </View>
      <Scroll testID={`${props.id}-scroll`} class="max-h-24 rounded-md border border-border bg-muted/50" contentClass="px-2 py-1.5">
        <View ref={view => { area = view; }} selectable onSelectionChange={({ text }) => updateSelection(text)}>
          <Text testID={props.id} accessibilityLabel={props.value} class="font-mono text-xs text-foreground">{props.value}</Text>
        </View>
      </Scroll>
    </View>
  );
}

export function CallIdentifiers(props: { call: CallRow; onSession: (id: string) => void }) {
  const selection = signal<string>();
  function hint() {
    const selected = selection();
    if (!selected || (selected !== props.call.id && selected !== sessionId(props.call))) return t("log.identifierHint");
    return t("log.selectedId", {
      label: selected === props.call.id ? t("log.callId") : t("log.sessionId"),
      shortcut: platform.os === "macos" ? "⌘C" : "Ctrl+C",
    });
  }
  return (
    <View class="gap-2.5">
      <Identifier id="call-id" label={t("log.callId")} value={props.call.id} selection={selection} />
      <If when={sessionId(props.call)} else={
        <Text testID="call-session-missing" class="text-xs text-muted-foreground">{t("log.noSessionId")}</Text>
      }>
        {value => (
          <>
            <Identifier id="call-session-id" label={t("log.sessionId")} value={value()} selection={selection} />
            <Button testID="call-session-history" accessibilityLabel={t("log.sessionHistory")} onPress={() => props.onSession(value())}
              class="h-7 self-start justify-center rounded-md border border-border px-2 hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-xs font-medium text-primary">{t("log.sessionHistory")}</Text>
            </Button>
          </>
        )}
      </If>
      <Text testID="call-id-hint" role="text" accessibilityLabel={hint()} accessibilityLiveRegion="polite"
        class="text-xs text-muted-foreground">{hint()}</Text>
    </View>
  );
}
