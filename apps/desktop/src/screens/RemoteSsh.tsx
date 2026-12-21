import type { RemoteSshHost, RemoteSshRemoveResult } from "../shell/GatewayTypes";
import { cleanup, effect, signal, Text, View } from "nsh";
import { Button, Input } from "nsh/base";
import { t } from "nsh/i18n";
import { DEFAULT_TOAST_TIMEOUT, useToast } from "../ui/Toast";

export type RemoteSshBusy = {
  alias: string;
  action: "configuring" | "removing";
};

export interface RemoteSshActions {
  busy(): RemoteSshBusy | null;
  list(): Promise<RemoteSshHost[]>;
  configure(alias: string): Promise<RemoteSshHost | undefined>;
  remove(alias: string): Promise<RemoteSshRemoveResult | undefined>;
}

const subtleButtonClass = "h-7 shrink-0 cursor-pointer justify-center rounded-lg border border-border px-2.5 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const primaryButtonClass = "h-7 shrink-0 cursor-pointer justify-center rounded-lg bg-action px-2.5 transition-opacity duration-150 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const searchClass = "h-8 rounded-lg border border-input bg-background px-2.5 text-xs text-foreground focus:border-primary placeholder:text-muted-foreground";

type RemoteSshFailureKey =
  | "remoteSsh.errorProxyUnavailable"
  | "remoteSsh.errorHostNotFound"
  | "remoteSsh.errorNotInstalled"
  | "remoteSsh.errorAuthFailed"
  | "remoteSsh.errorEnvRejected"
  | "remoteSsh.errorUnsupportedOs"
  | "remoteSsh.errorTimeout"
  | "remoteSsh.errorFailed"
  | "remoteSsh.removeFailed";

function remoteSshErrorKey(error: unknown, op: "configure" | "remove"): RemoteSshFailureKey {
  const message = error instanceof Error ? error.message : typeof error === "string" ? error : "";
  if (message.startsWith("remote ssh unsupported os")) return "remoteSsh.errorUnsupportedOs";
  switch (message) {
    case "remote ssh proxy unavailable": return "remoteSsh.errorProxyUnavailable";
    case "remote ssh host not found": return "remoteSsh.errorHostNotFound";
    case "remote ssh not installed": return "remoteSsh.errorNotInstalled";
    case "remote ssh auth failed": return "remoteSsh.errorAuthFailed";
    case "remote ssh env rejected": return "remoteSsh.errorEnvRejected";
    case "remote ssh timeout": return "remoteSsh.errorTimeout";
    default: return op === "remove" ? "remoteSsh.removeFailed" : "remoteSsh.errorFailed";
  }
}

function parseProxyPort(proxyUrl?: string | null): number | null {
  if (!proxyUrl) return null;
  const match = /:([1-9][0-9]{0,4})$/.exec(proxyUrl.trim());
  if (!match) return null;
  const port = Number(match[1]);
  return Number.isInteger(port) && port > 0 && port <= 65535 ? port : null;
}

function statusRank(status: string): number {
  switch (status) {
    case "outdated": return 0;
    case "configured": return 1;
    default: return 2;
  }
}

function statusLabel(host: RemoteSshHost, currentProxyPort: number | null): string {
  switch (host.status) {
    case "configured":
      return host.forwardedPort ? t("remoteSsh.statusConfiguredPort", { port: String(host.forwardedPort) }) : t("remoteSsh.statusConfigured");
    case "outdated":
      return host.forwardedPort != null && currentProxyPort !== null && host.forwardedPort !== currentProxyPort
        ? t("remoteSsh.statusOutdatedPort", { port: String(host.forwardedPort) })
        : t("remoteSsh.statusOutdated");
    default:
      return t("remoteSsh.statusUnconfigured");
  }
}

function statusClass(status: string): string {
  switch (status) {
    case "configured": return "text-xs font-medium text-primary";
    case "outdated": return "text-xs font-medium text-destructive";
    default: return "text-xs text-muted-foreground";
  }
}

export function RemoteSsh(props: {
  proxyUrl?: string | null;
  caState: string;
  blocked: boolean;
  actions: RemoteSshActions;
}) {
  const toast = useToast();
  const hosts = signal<RemoteSshHost[]>([]);
  const loading = signal(true);
  const loadFailed = signal(false);
  const search = signal("");
  let active = true;
  let loadSequence = 0;

  cleanup(() => {
    active = false;
    toast.clear("remote-ssh");
    toast.clear("remote-ssh-load");
  });

  const proxyPort = () => parseProxyPort(props.proxyUrl);
  const caReady = () => props.caState === "ready";
  const canConfigure = () => caReady() && proxyPort() !== null && !props.blocked;
  const activeMutation = () => props.actions.busy();
  const mutating = () => activeMutation() !== null;
  let awaitingExternalMutation = activeMutation() !== null;

  async function reload() {
    const seq = ++loadSequence;
    loading.set(true);
    try {
      const list = await props.actions.list();
      if (!active || seq !== loadSequence) return;
      toast.clear("remote-ssh-load");
      loadFailed.set(false);
      hosts.set(list);
      if (list.length <= 6) search.set("");
    } catch {
      if (!active || seq !== loadSequence) return;
      loadFailed.set(true);
      toast.show({
        id: "remote-ssh-load",
        testID: "remote-ssh-load-toast",
        tone: "error",
        message: () => t("remoteSsh.loadFailed"),
        timeout: hosts().length === 0 ? null : DEFAULT_TOAST_TIMEOUT,
      });
    } finally {
      if (active && seq === loadSequence) loading.set(false);
    }
  }

  effect(() => {
    void props.proxyUrl;
    void props.caState;
    void reload();
  });

  effect(() => {
    if (awaitingExternalMutation && !activeMutation()) {
      awaitingExternalMutation = false;
      void reload();
    }
  });

  async function configure(alias: string) {
    if (!canConfigure() || loading() || mutating()) return;
    try {
      const updated = await props.actions.configure(alias);
      if (!active || !updated) return;
      loadSequence++;
      hosts.update(previous => previous.map(item => item.alias === updated.alias ? updated : item));
      toast.show({
        id: "remote-ssh",
        testID: "remote-ssh-toast",
        tone: "success",
        message: () => t("remoteSsh.configuredToast", { host: alias }),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      await reload();
    } catch (error) {
      if (!active) return;
      const key = remoteSshErrorKey(error, "configure");
      toast.show({
        id: "remote-ssh",
        testID: "remote-ssh-toast",
        tone: "error",
        message: () => t(key, { host: alias }),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
    }
  }

  async function remove(alias: string) {
    if (props.blocked || loading() || mutating()) return;
    try {
      const result = await props.actions.remove(alias);
      if (!active || !result) return;
      loadSequence++;
      toast.show({
        id: "remote-ssh",
        testID: "remote-ssh-toast",
        tone: "success",
        message: () => t(
          result.remoteCleaned ? "remoteSsh.removedToast" : "remoteSsh.removedLocalOnlyToast",
          { host: alias },
        ),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      await reload();
    } catch (error) {
      if (!active) return;
      const key = remoteSshErrorKey(error, "remove");
      toast.show({
        id: "remote-ssh",
        testID: "remote-ssh-toast",
        tone: "error",
        message: () => t(key, { host: alias }),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
    }
  }

  const visibleHosts = () => {
    const query = search().trim().toLowerCase();
    return [...hosts()]
      .sort((a, b) => {
        const byStatus = statusRank(a.status) - statusRank(b.status);
        if (byStatus !== 0) return byStatus;
        return Number(b.cursorUsed) - Number(a.cursorUsed);
      })
      .filter(host => !query
        || host.alias.toLowerCase().includes(query)
        || (host.hostname?.toLowerCase().includes(query) ?? false));
  };

  return (
    <View testID="remote-ssh-card" class="overflow-hidden rounded-[14px] border border-border bg-card">
      <View selectable class="h-11 flex-row items-center justify-between gap-3 border-b border-border bg-muted/50 px-[18px]">
        <View class="flex-row items-center gap-2">
          <Text role="header" class="text-sm font-semibold text-foreground">{t("remoteSsh.title")}</Text>
          <If when={proxyPort()}>
            {port => (
              <Text testID="remote-ssh-port" role="text" class="font-mono text-xs text-muted-foreground">:{port()}</Text>
            )}
          </If>
        </View>
        <Button
          testID="remote-ssh-refresh"
          style={{ userSelect: "none" }}
          disabled={loading() || mutating() || props.blocked}
          busy={loading()}
          accessibilityLabel={t("remoteSsh.refresh")}
          onPress={() => { if (!loading() && !mutating() && !props.blocked) void reload(); }}
          class={subtleButtonClass}
        >
          <Text class="text-xs font-medium text-foreground">{t("remoteSsh.refresh")}</Text>
        </Button>
      </View>
      <View selectable class="gap-3 px-[18px] py-3.5">
        <View class="gap-1">
          <Text testID="remote-ssh-hint" class="text-[13px] text-muted-foreground">{t("remoteSsh.hint")}</Text>
          <If when={!caReady() || proxyPort() === null}>
            <Text testID="remote-ssh-require-proxy" class="text-xs text-muted-foreground">
              {t("remoteSsh.requireProxy")}
            </Text>
          </If>
        </View>
        <If when={hosts().length > 6}>
          <Input
            testID="remote-ssh-search"
            value={search()}
            placeholder={t("remoteSsh.search")}
            accessibilityLabel={t("remoteSsh.search")}
            onChange={({ value }) => search.set(value)}
            class={searchClass}
          />
        </If>
        <If when={loading() && hosts().length === 0}>
          <Text testID="remote-ssh-loading" class="text-xs text-muted-foreground">{t("remoteSsh.loading")}</Text>
        </If>
        <If when={!loading() && !loadFailed() && hosts().length === 0}>
          <Text testID="remote-ssh-empty" class="text-xs text-muted-foreground">{t("remoteSsh.empty")}</Text>
        </If>
        <If when={hosts().length > 0}>
          <View class="overflow-hidden rounded-lg border border-border">
            <Each of={visibleHosts()} key={host => host.alias}>
              {(host, index) => {
                const rowBusy = () => activeMutation()?.alias === host().alias ? activeMutation()?.action : undefined;
                const configured = () => host().status !== "unconfigured";
                const outdated = () => host().status === "outdated";
                return (
                  <View
                    testID={`remote-ssh-row-${host().alias}`}
                    class={`flex-row items-center justify-between gap-3 px-3 py-2 ${index() > 0 ? "border-t border-border" : ""}`}
                  >
                    <View class="min-w-0 flex-1 flex-row flex-wrap items-center gap-x-2 gap-y-0.5">
                      <Text testID={`remote-ssh-alias-${host().alias}`} class="text-[13px] font-medium text-foreground">
                        {host().alias}
                      </Text>
                      <If when={host().cursorUsed}>
                        <View
                          testID={`remote-ssh-cursor-badge-${host().alias}`}
                          class="rounded border border-primary/25 bg-primary/10 px-1.5 py-0.5"
                        >
                          <Text class="text-[10px] font-medium text-primary">{t("remoteSsh.cursorBadge")}</Text>
                        </View>
                      </If>
                      <If when={host().hostname}>
                        {hostname => (
                          <Text class="font-mono text-xs text-muted-foreground">{hostname()}</Text>
                        )}
                      </If>
                    </View>
                    <View class="shrink-0 flex-row items-center gap-2">
                      <Text testID={`remote-ssh-status-${host().alias}`} role="text" class={statusClass(host().status)}>
                        {statusLabel(host(), proxyPort())}
                      </Text>
                      <Button
                        testID={`remote-ssh-configure-${host().alias}`}
                        style={{ userSelect: "none" }}
                        disabled={!canConfigure() || loading() || mutating()}
                        busy={rowBusy() === "configuring"}
                        accessibilityLabel={t(outdated() ? "remoteSsh.updateNamed" : configured() ? "remoteSsh.reconfigureNamed" : "remoteSsh.configureNamed", { host: host().alias })}
                        onPress={() => void configure(host().alias)}
                        class={configured() && !outdated() ? subtleButtonClass : primaryButtonClass}
                      >
                        <Text class={configured() && !outdated() ? "text-xs font-medium text-foreground" : "text-xs font-medium text-primary-foreground"}>
                          {rowBusy() === "configuring"
                            ? t("remoteSsh.configuring")
                            : t(outdated() ? "remoteSsh.update" : configured() ? "remoteSsh.reconfigure" : "remoteSsh.configure")}
                        </Text>
                      </Button>
                      <If when={configured()}>
                        <Button
                          testID={`remote-ssh-remove-${host().alias}`}
                          style={{ userSelect: "none" }}
                          disabled={props.blocked || loading() || mutating()}
                          busy={rowBusy() === "removing"}
                          accessibilityLabel={t("remoteSsh.removeNamed", { host: host().alias })}
                          onPress={() => void remove(host().alias)}
                          class={subtleButtonClass}
                        >
                          <Text class="text-xs font-medium text-muted-foreground">
                            {rowBusy() === "removing" ? t("remoteSsh.removing") : t("remoteSsh.remove")}
                          </Text>
                        </Button>
                      </If>
                    </View>
                  </View>
                );
              }}
            </Each>
            <If when={visibleHosts().length === 0}>
              <View class="px-3 py-2.5">
                <Text testID="remote-ssh-no-match" class="text-xs text-muted-foreground">{t("remoteSsh.noMatch")}</Text>
              </View>
            </If>
          </View>
        </If>
      </View>
    </View>
  );
}
