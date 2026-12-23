import type { ChannelDraft, ChannelKeyDraft, ChannelRow, DesktopGateway, DiscoveredKeyGroup, DiscoveredModel, ModelContextHint } from "../shell/GatewayTypes";
import { cleanup, computed, effect, Image, List, Scroll, signal, Text, token, View, type InputRef } from "nsh";
import { Button, Checkbox, Dialog, Input, Tooltip } from "nsh/base";
import { t } from "nsh/i18n";
import addIcon from "../../assets/mdi/add.svg";
import chevronDownIcon from "../../assets/mdi/chevron-down.svg";
import chevronRightIcon from "../../assets/mdi/chevron-right.svg";
import closeIcon from "../../assets/mdi/close.svg";
import eyeOffIcon from "../../assets/mdi/eye-off.svg";
import eyeIcon from "../../assets/mdi/eye.svg";
import { credentialIssue, type CredentialIssue } from "../ui/GatewayError";
import { DEFAULT_TOAST_TIMEOUT, ToastViewport, useToast } from "../ui/Toast";
import { sameChannelRevision } from "./ChannelAccess";
import { ChannelSpecs, hasSpecs } from "./ChannelSpecs";
import { protocols, ProtocolSelector } from "./ModelProtocol";

const fieldClass = "h-8 min-w-0 rounded-lg border border-input bg-background px-2.5 text-[13px] text-foreground placeholder:text-muted-foreground focus:border-primary disabled:opacity-50";
const buttonClass = "h-8 shrink-0 cursor-pointer items-center justify-center rounded-lg border border-border px-3 transition-colors duration-150 hover:border-foreground/25 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";

interface KeyEntry {
  localId: string;
  id?: string;
  label: string;
  secret: string;
  loadedSecret: string | null;
  enabled: boolean;
  visible: boolean;
  savedModels: string[] | null;
}

type CatalogItem =
  | {
      kind: "header";
      key: string;
      groupId: string;
      title: string;
      count: number;
      selectedCount: number;
      collapsed: boolean;
      collapsible: boolean;
      hasError?: boolean;
      first: boolean;
    }
  | { kind: "error"; key: string; groupId: string; message: string }
  | { kind: "empty"; key: string; groupId: string }
  | { kind: "model"; key: string; model: string; testId: string };

function pinSelectedFirst(ids: string[], pinned: Set<string>): string[] {
  if (pinned.size === 0) return ids;
  const front: string[] = [];
  const rest: string[] = [];
  for (const id of ids) {
    if (pinned.has(id)) front.push(id);
    else rest.push(id);
  }
  return front.length > 0 ? [...front, ...rest] : ids;
}

function isExplicitKeyName(label: string): boolean {
  const trimmed = label.trim();
  return trimmed.length > 0 && !/^(?:default|key\s+\d+)$/i.test(trimmed);
}

export type SaveChannel = (
  draft: ChannelDraft,
  models: string[],
  declaredContexts: ModelContextHint[],
  handlesError: (issue?: CredentialIssue) => boolean,
) => Promise<boolean>;

export function ChannelForm(props: {
  channel?: ChannelRow;
  loadApiKeys: DesktopGateway["channelApiKeys"];
  discover: DesktopGateway["discoverChannel"];
  save: SaveChannel;
  close: (saved: boolean) => void;
}) {
  const channel = props.channel;
  let nextLocalKeyId = 1;
  function createKeyEntry(init?: Partial<Omit<KeyEntry, "localId">>): KeyEntry {
    return {
      localId: `k-${nextLocalKeyId++}`,
      id: init?.id,
      label: init?.label ?? "",
      secret: init?.secret ?? "",
      loadedSecret: init?.loadedSecret ?? null,
      enabled: init?.enabled ?? true,
      visible: init?.visible ?? false,
      savedModels: init?.savedModels ?? null,
    };
  }
  const initialKeyEntries = channel?.keys?.length
    ? channel.keys.map(key => createKeyEntry({
        id: key.id,
        label: key.label,
        enabled: key.enabled,
        savedModels: key.models ?? null,
      }))
    : [createKeyEntry()];
  const hasAnySavedKeys = !!channel && (channel.hasEnabledGrant || (channel.keys?.length ?? 0) > 0);
  const legacyReusableLocalId = channel?.hasEnabledGrant && !(channel.keys?.length) ? initialKeyEntries[0]?.localId : undefined;
  const title = () => channel ? t("channels.edit") : t("channels.create");
  const protocol = signal(channel?.protocol ?? protocols[0].value);
  const name = signal(channel?.name ?? "");
  const baseUrl = signal(channel?.baseUrl ?? "");
  const keyEntries = signal<KeyEntry[]>(initialKeyEntries);
  const loadingKey = signal(hasAnySavedKeys);
  const credentialsUnavailable = signal(false);
  const keyLoadError = signal<CredentialIssue>();
  let keyTouched = false;
  let pendingFocusLocalId: string | undefined;
  const savedModels = channel?.models.map(row => row.model) ?? [];
  const savedSelection = channel?.models.filter(row => row.selected).map(row => row.model) ?? [];
  const selected = signal(savedSelection);
  const pinnedOrder = signal<Set<string>>(new Set(savedSelection));
  const selectedOnly = signal(false);
  const selectedFilterSnapshot = signal<Set<string>>(new Set());
  const collapsedGroups = signal<Set<string>>(new Set());
  const manualModels = signal<string[]>([]);
  const discoveredGroups = signal<DiscoveredKeyGroup[] | null>(null);
  const declarations = signal(new Map<string, DiscoveredModel>());
  const inspecting = signal<string>();
  const details = computed(() => {
    const id = inspecting();
    return id ? declarations().get(id) : undefined;
  });
  const search = signal("");
  const manual = signal(false);
  const modelId = signal("");
  const discovery = signal<"idle" | "loading" | "empty" | "loaded">("idle");
  const saving = signal(false);
  const failure = signal<CredentialIssue | "channels.failed" | "channels.saveFailed">();
  const stale = signal(false);
  const current = () => !channel || sameChannelRevision(channel, props.channel);
  const readOnly = () => stale() || saving();
  const toast = useToast();
  const attempted = signal<"fetch" | "save">();
  const attemptTick = signal(0);
  const fetching = () => discovery() === "loading";
  const useFullUrl = () => !!channel?.useFullUrl && baseUrl().trim() === channel.baseUrl && protocol() === channel.protocol;
  const sameHostForKey = () => !!channel && !stale() && sameHost(channel.baseUrl, baseUrl());
  const isKeyReusable = (entry: KeyEntry) => sameHostForKey() && !credentialsUnavailable() && !keyLoadError() && (
    !!entry.id || entry.localId === legacyReusableLocalId
  );
  const isKeyUsable = (entry: KeyEntry) => entry.secret.trim().length > 0 || isKeyReusable(entry);
  const usableKeys = computed(() => keyEntries().filter(isKeyUsable));
  const enabledUsableKeys = computed(() => keyEntries().filter(entry => entry.enabled && isKeyUsable(entry)));
  const indexedKeys = computed(() => keyEntries().map((entry, index) => ({ entry, index })));
  const showRowControls = () => keyEntries().length > 1 || keyEntries().some(entry => !entry.enabled);
  const scopeNote = () => {
    if (!channel) return t("models.savedKeyNote");
    if (!sameHostForKey()) return enabledUsableKeys().length > 0 ? t("models.savedKeyNote") : t("channels.resetKeys");
    const rows = keyEntries();
    if (rows.length === 1) {
      const only = rows[0];
      if (isKeyReusable(only) && !(only.loadedSecret !== null && only.secret.trim() === only.loadedSecret)) {
        return t("channels.rotateKey");
      }
    }
    return t("models.savedKeyNote");
  };
  const address = computed(() => URL.parse(baseUrl().trim()));
  const hasEndpointPath = () => {
    const path = address()?.pathname.replace(/\/+$/, "").toLowerCase();
    return !!path && (/(?:^|\/)(?:chat\/completions|completions|responses|messages|models?)$/.test(path)
      || (protocol() === "gemini" && (/\/models\//.test(path) || /:(?:generatecontent|streamgeneratecontent)$/.test(path))));
  };
  const invalidUrl = () => {
    const url = address();
    return !url?.hostname || !["https:", "http:"].includes(url.protocol) || !!url.username || !!url.password || /[?#]/.test(baseUrl()) || (!useFullUrl() && hasEndpointPath());
  };
  const missingKey = () => enabledUsableKeys().length === 0;
  const allKeysDisabled = () => missingKey() && usableKeys().length > 0;
  const pendingManual = () => manual() && !!modelId().trim();
  const error = computed(() => {
    if (stale() || !attempted()) return "";
    if (invalidUrl()) return hasEndpointPath() && !useFullUrl() ? t("channels.endpointUrl") : t("channels.invalidUrl");
    if (missingKey()) {
      if (allKeysDisabled()) return t("channels.enabledKeyRequired");
      return channel && !sameHostForKey() ? t("channels.newKey") : t("channels.keyRequired");
    }
    if (attempted() === "save" && !channel && !selected().length && !pendingManual()) return t("channels.selectOne");
    return "";
  });
  const manualError = () => attempted() === "save" && pendingManual() && !error() && !stale();
  function keyDisplayName(entry: KeyEntry, index: number) {
    return entry.label.trim() || t("channels.keyDefaultName", { index: String(index + 1) });
  }
  const hasCatalog = computed(() => {
    if (savedModels.length > 0 || selected().length > 0 || manualModels().length > 0) return true;
    return discoveredGroups()?.some(group => group.models.length > 0 || !!group.error) ?? false;
  });
  const catalogItems = computed<CatalogItem[]>(() => {
    const query = search().trim().toLowerCase();
    const entries = keyEntries();
    const groups = discoveredGroups();
    const currentSelected = selected();
    const selectedSet = new Set(currentSelected);
    const onlySelected = selectedOnly();
    const filterSnapshot = selectedFilterSnapshot();
    const pinned = pinnedOrder();
    const collapsed = collapsedGroups();
    const canCollapse = !query && !onlySelected;
    const matchesSelected = (id: string) => !onlySelected || selectedSet.has(id) || filterSnapshot.has(id);
    const knownModels = [...new Set([...manualModels(), ...savedModels, ...currentSelected])];
    const seenTestIds = new Set<string>();
    const nextTestId = (groupId: string, model: string) => {
      if (!seenTestIds.has(model)) {
        seenTestIds.add(model);
        return `channels-model-${model}`;
      }
      return `channels-model-${groupId}-${model}`;
    };

    interface DisplayGroup {
      groupId: string;
      title: string;
      explicitName: boolean;
      modelIds: string[];
      error: string | null;
    }

    let displayGroups: DisplayGroup[] | null = null;
    if (groups !== null) {
      displayGroups = groups.map((group, fallbackIndex) => {
        const matchIndex = entries.findIndex(entry =>
          entry.localId === group.slotId || (!!group.keyId && entry.id === group.keyId),
        );
        const entry = matchIndex >= 0 ? entries[matchIndex] : undefined;
        const title = entry ? keyDisplayName(entry, matchIndex) : (group.label.trim() || t("channels.keyDefaultName", { index: String(fallbackIndex + 1) }));
        const explicitName = entry ? isExplicitKeyName(entry.label) : isExplicitKeyName(group.label);
        return {
          groupId: group.slotId,
          title,
          explicitName,
          modelIds: [...new Set(group.models.map(item => item.id))],
          error: group.error?.trim() || null,
        };
      });
    } else if (knownModels.length > 0 && entries.some(entry => (entry.savedModels?.length ?? 0) > 0)) {
      const savedSet = new Set(knownModels);
      const shouldGroupSaved = entries.length > 1 || entries.some(entry => isExplicitKeyName(entry.label));
      if (shouldGroupSaved) {
        const grouped: DisplayGroup[] = entries
          .map((entry, index) => ({
            groupId: entry.localId,
            title: keyDisplayName(entry, index),
            explicitName: isExplicitKeyName(entry.label),
            modelIds: (entry.savedModels ?? []).filter(id => savedSet.has(id)),
            error: null,
          }))
          .filter(group => group.modelIds.length > 0);
        if (grouped.length > 0) displayGroups = grouped;
      }
    }

    if (!displayGroups) {
      const ordered = pinSelectedFirst(knownModels, pinned);
      const filtered = ordered.filter(id => matchesSelected(id) && (!query || id.toLowerCase().includes(query)));
      return filtered.map(id => ({
        kind: "model",
        key: `flat:${id}`,
        model: id,
        testId: nextTestId("flat", id),
      }));
    }

    const showHeaders = displayGroups.length > 1
      || displayGroups.some(group => group.explicitName || !!group.error);

    if (!showHeaders) {
      const flatIds = pinSelectedFirst([...new Set([
        ...manualModels(),
        ...savedModels,
        ...currentSelected,
        ...displayGroups.flatMap(group => group.modelIds),
      ])], pinned);
      const filtered = flatIds.filter(id => matchesSelected(id) && (!query || id.toLowerCase().includes(query)));
      return filtered.map(id => ({
        kind: "model",
        key: `flat:${id}`,
        model: id,
        testId: nextTestId("flat", id),
      }));
    }

    const items: CatalogItem[] = [];
    const groupedIds = new Set<string>();
    let firstHeader = true;

    for (const group of displayGroups) {
      for (const id of group.modelIds) groupedIds.add(id);
      const orderedIds = pinSelectedFirst(group.modelIds, pinned);
      let selectedCount = 0;
      for (const id of orderedIds) {
        if (selectedSet.has(id)) selectedCount++;
      }
      const scopedIds = orderedIds.filter(matchesSelected);
      const titleMatches = !!query && group.title.toLowerCase().includes(query);
      const filteredIds = !query || titleMatches
        ? scopedIds
        : scopedIds.filter(id => id.toLowerCase().includes(query));
      if (onlySelected && filteredIds.length === 0) continue;
      if (query && filteredIds.length === 0 && !titleMatches) continue;

      const isCollapsed = canCollapse && collapsed.has(group.groupId);
      items.push({
        kind: "header",
        key: `hdr:${group.groupId}`,
        groupId: group.groupId,
        title: group.title,
        count: group.modelIds.length,
        selectedCount,
        collapsed: isCollapsed,
        collapsible: canCollapse,
        hasError: !!group.error,
        first: firstHeader,
      });
      firstHeader = false;
      if (isCollapsed) continue;
      if (group.error) {
        items.push({ kind: "error", key: `err:${group.groupId}`, groupId: group.groupId, message: group.error });
      } else if (filteredIds.length === 0) {
        items.push({ kind: "empty", key: `emp:${group.groupId}`, groupId: group.groupId });
      } else {
        for (const id of filteredIds) {
          items.push({
            kind: "model",
            key: `m:${group.groupId}:${id}`,
            model: id,
            testId: nextTestId(group.groupId, id),
          });
        }
      }
    }

    const unmatched = pinSelectedFirst(knownModels.filter(id => !groupedIds.has(id)), pinned);
    let selectedOtherCount = 0;
    for (const id of unmatched) {
      if (selectedSet.has(id)) selectedOtherCount++;
    }
    const scopedOther = unmatched.filter(matchesSelected);
    const filteredOther = query ? scopedOther.filter(id => id.toLowerCase().includes(query)) : scopedOther;
    if (filteredOther.length > 0) {
      const isCollapsed = canCollapse && collapsed.has("other");
      items.push({
        kind: "header",
        key: "hdr:other",
        groupId: "other",
        title: t("channels.otherModels"),
        count: unmatched.length,
        selectedCount: selectedOtherCount,
        collapsed: isCollapsed,
        collapsible: canCollapse,
        first: firstHeader,
      });
      if (!isCollapsed) {
        for (const id of filteredOther) {
          items.push({
            kind: "model",
            key: `m:other:${id}`,
            model: id,
            testId: nextTestId("other", id),
          });
        }
      }
    }

    return items;
  });
  let addressInput: InputRef;
  const keyInputs = new Map<string, InputRef>();
  let manualInput: InputRef;
  let discoverySequence = 0;
  let active = true;
  function focusFirstKeyInput() {
    const firstId = keyEntries()[0]?.localId;
    if (firstId) keyInputs.get(firstId)?.focus();
  }
  if (hasAnySavedKeys) {
    void props.loadApiKeys(channel!.id).then(saved => {
      if (!active || keyTouched || stale()) return;
      if (saved.length > 0) {
        keyInputs.clear();
        keyEntries.set(saved.map(key => createKeyEntry({
          id: key.id,
          label: key.label,
          secret: key.secret,
          loadedSecret: key.secret,
          enabled: key.enabled,
          savedModels: key.models ?? null,
        })));
      }
    }, reason => {
      if (!active || stale()) return;
      const issue = credentialIssue(reason);
      if (issue) {
        credentialsUnavailable.set(true);
        if (!keyTouched) {
          keyEntries.update(previous => previous.map(entry => ({ ...entry, id: undefined })));
          keyLoadError.set(issue);
        }
      }
    }).finally(() => {
      if (active) loadingKey.set(false);
    });
  }
  cleanup(() => {
    active = false;
    keyInputs.clear();
    keyEntries.set([createKeyEntry()]);
    toast.clear("channels-form");
  });

  effect(() => {
    attemptTick();
    if (stale()) {
      toast.show({
        id: "channels-form",
        testID: "channels-save-error",
        tone: "error",
        message: () => t("channels.stale"),
        timeout: null,
      });
      return;
    }
    const validation = error();
    if (validation) {
      toast.show({
        id: "channels-form",
        testID: "models-error",
        tone: "error",
        message: () => validation,
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    if (manualError()) {
      toast.show({
        id: "channels-form",
        testID: "channels-manual-error",
        tone: "error",
        message: () => t("channels.pendingId"),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    const fail = failure();
    if (fail && attempted() === "fetch") {
      toast.show({
        id: "channels-form",
        testID: "channels-fetch-error",
        tone: "error",
        message: () => t(fail),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    if (fail && attempted() === "save") {
      toast.show({
        id: "channels-form",
        testID: "channels-save-error",
        tone: "error",
        message: () => t(fail),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    const keyIssue = keyLoadError();
    if (keyIssue) {
      toast.show({
        id: "channels-form",
        testID: "channels-key-error",
        tone: "error",
        message: () => t(keyIssue),
        timeout: DEFAULT_TOAST_TIMEOUT,
      });
      return;
    }
    toast.clear("channels-form");
  });

  function setDiscoveryResult(groups: DiscoveredKeyGroup[] | null, preserveSelected = false) {
    inspecting.set(undefined);
    const specs = new Map<string, DiscoveredModel>();
    for (const group of groups ?? []) {
      for (const model of group.models) {
        if (hasSpecs(model) && !specs.has(model.id)) {
          specs.set(model.id, model);
        }
      }
    }
    if (preserveSelected) {
      const previous = declarations();
      for (const id of selected()) {
        if (!specs.has(id)) {
          const existing = previous.get(id);
          if (existing) specs.set(id, existing);
        }
      }
    }
    declarations.set(specs);
    discoveredGroups.set(groups);
  }

  function invalidate(preserveSelectedDeclarations = false) {
    discoverySequence++;
    failure.set(undefined);
    discovery.set("idle");
    setDiscoveryResult(null, preserveSelectedDeclarations);
    search.set("");
  }

  function sameHost(left: string, right: string) {
    const a = URL.parse(left.trim());
    const b = URL.parse(right.trim());
    return !!a?.host && !!b?.host && a.protocol === b.protocol && a.host === b.host;
  }

  function resetCatalogView(nextSelected: string[]) {
    pinnedOrder.set(new Set(nextSelected));
    selectedOnly.set(false);
    selectedFilterSnapshot.set(new Set());
    collapsedGroups.set(new Set());
  }

  function resetScope() {
    keyTouched = true;
    keyLoadError.set(undefined);
    keyInputs.clear();
    keyEntries.set([createKeyEntry()]);
    selected.set(savedSelection);
    resetCatalogView(savedSelection);
    manualModels.set([]);
    modelId.set("");
    invalidate();
  }

  function updateKeyEntry(localId: string, updater: (entry: KeyEntry) => KeyEntry) {
    keyEntries.update(previous => previous.map(entry => entry.localId === localId ? updater(entry) : entry));
  }

  function addKeyRow() {
    if (readOnly() || loadingKey()) return;
    keyTouched = true;
    keyLoadError.set(undefined);
    const added = createKeyEntry();
    pendingFocusLocalId = added.localId;
    keyEntries.update(previous => [...previous, added]);
  }

  function removeKeyRow(localId: string) {
    if (readOnly() || loadingKey()) return;
    keyTouched = true;
    keyLoadError.set(undefined);
    keyInputs.delete(localId);
    keyEntries.update(previous => {
      const remaining = previous.filter(entry => entry.localId !== localId);
      return remaining.length > 0 ? remaining : [createKeyEntry()];
    });
    invalidate(true);
  }

  function changeKeyLabel(localId: string, value: string) {
    keyTouched = true;
    keyLoadError.set(undefined);
    updateKeyEntry(localId, entry => ({ ...entry, label: value }));
  }

  function changeKeySecret(localId: string, value: string) {
    keyTouched = true;
    keyLoadError.set(undefined);
    updateKeyEntry(localId, entry => ({ ...entry, secret: value }));
    invalidate(true);
  }

  function toggleKeyEnabled(localId: string, enabled: boolean) {
    if (readOnly() || loadingKey()) return;
    keyTouched = true;
    keyLoadError.set(undefined);
    updateKeyEntry(localId, entry => ({ ...entry, enabled }));
    invalidate(true);
  }

  function toggleKeyVisible(localId: string) {
    if (readOnly() || loadingKey()) return;
    updateKeyEntry(localId, entry => ({ ...entry, visible: !entry.visible }));
  }

  effect(() => {
    if (saving() || stale() || current()) return;
    stale.set(true);
    resetScope();
  });

  function changeUrl(value: string) {
    const previous = baseUrl();
    if (value.trim() !== previous.trim()) {
      if (!channel) {
        invalidate();
      } else if (sameHost(previous, value)) {
        selected.set(savedSelection);
        resetCatalogView(savedSelection);
        manualModels.set([]);
        modelId.set("");
        invalidate();
      } else {
        resetScope();
      }
    }
    baseUrl.set(value);
  }

  function changeProtocol(value: string) {
    if (protocol() === value) return;
    selected.set(savedSelection);
    resetCatalogView(savedSelection);
    manualModels.set([]);
    modelId.set("");
    invalidate();
    protocol.set(value);
  }

  function draft(action: "fetch" | "save"): ChannelDraft | undefined {
    if (!active || readOnly() || fetching() || loadingKey() || !current()) return;
    failure.set(undefined);
    attempted.set(action);
    attemptTick.update(count => count + 1);
    if (error()) {
      if (invalidUrl()) addressInput.focus();
      else if (missingKey()) focusFirstKeyInput();
      return;
    }
    if (manualError()) {
      manualInput.focus();
      return;
    }
    const preserveIds = sameHostForKey() && !credentialsUnavailable();
    const groupsBySlot = new Map((discoveredGroups() ?? []).map(group => [group.slotId, group]));
    const apiKeys: ChannelKeyDraft[] = keyEntries()
      .filter(entry => entry.secret.trim().length > 0 || (preserveIds && !!entry.id))
      .map((entry, index) => {
        const trimmed = entry.secret.trim();
        const unchanged = preserveIds && (
          (entry.loadedSecret !== null && trimmed === entry.loadedSecret)
          || (!!entry.id && trimmed === "")
        );
        const discovered = groupsBySlot.get(entry.localId);
        const modelsField = action === "save"
          ? (discovered && !discovered.error
              ? { models: discovered.models.length > 0 ? discovered.models.map(item => item.id) : null }
              : (!unchanged ? { models: null } : {}))
          : {};
        return {
          ...(preserveIds && entry.id ? { id: entry.id } : {}),
          slotId: entry.localId,
          label: entry.label.trim() || `Key ${index + 1}`,
          secret: action === "save"
            ? (unchanged ? "" : trimmed)
            : (entry.enabled ? trimmed : ""),
          enabled: entry.enabled,
          ...modelsField,
        };
      });
    const primaryEnabledKey = apiKeys.find(key => key.enabled && key.secret.length > 0)?.secret ?? "";
    return {
      id: channel?.id ?? "",
      revision: channel?.revision ?? "",
      name: name().trim() || address()!.host,
      protocol: protocol(),
      baseUrl: baseUrl().trim(),
      apiKey: primaryEnabledKey,
      ...(apiKeys.length > 0 ? { apiKeys } : {}),
      useFullUrl: useFullUrl(),
    };
  }

  async function fetchModels() {
    const input = draft("fetch");
    if (!input) return;
    const request = ++discoverySequence;
    discovery.set("loading");
    setDiscoveryResult(null, true);
    try {
      const groups = await props.discover(input);
      if (!active || request !== discoverySequence || !current()) return;
      setDiscoveryResult(groups, true);
      pinnedOrder.set(new Set(selected()));
      collapsedGroups.set(new Set());
      search.set("");
      const totalDiscovered = groups.reduce((sum, group) => sum + group.models.length, 0);
      discovery.set(totalDiscovered > 0 ? "loaded" : "empty");
    } catch (reason) {
      if (!active || request !== discoverySequence || !current()) return;
      discovery.set("idle");
      failure.set(credentialIssue(reason) ?? "channels.failed");
    }
  }

  function toggleSelectedOnly() {
    if (selectedOnly()) {
      selectedOnly.set(false);
      selectedFilterSnapshot.set(new Set());
    } else if (selected().length > 0) {
      selectedFilterSnapshot.set(new Set(selected()));
      selectedOnly.set(true);
    }
  }

  function toggleGroupCollapsed(groupId: string) {
    collapsedGroups.update(previous => {
      const next = new Set(previous);
      if (next.has(groupId)) next.delete(groupId);
      else next.add(groupId);
      return next;
    });
  }

  function toggle(id: string, checked: boolean) {
    if (readOnly()) return;
    selected.update(previous => checked ? [...new Set([...previous, id])] : previous.filter(item => item !== id));
  }

  function closeManual() {
    modelId.set("");
    manual.set(false);
  }

  function addManual() {
    const id = modelId().trim();
    if (!id || readOnly()) return;
    if (!manualModels().includes(id)) manualModels.update(previous => [id, ...previous]);
    toggle(id, true);
    closeManual();
    search.set("");
  }

  async function save() {
    const input = draft("save");
    if (!input) return;
    const declaredContexts: ModelContextHint[] = selected().flatMap(id => {
      const declared = declarations().get(id);
      const tokens = declared?.contextWindowTokens && declared.contextWindowTokens > 0
        ? declared.contextWindowTokens
        : declared?.maxInputTokens;
      return tokens != null && Number.isSafeInteger(tokens) && tokens > 0 && tokens <= 2_147_483_647
        ? [{ model: id, contextWindowTokens: tokens }]
        : [];
    });
    saving.set(true);
    try {
      const saved = await props.save(input, selected(), declaredContexts, issue => {
        if (active) failure.set(issue ?? "channels.saveFailed");
        return active;
      });
      if (!active) return;
      if (saved) props.close(true);
      else if (!failure()) failure.set("channels.saveFailed");
    } finally {
      if (active) saving.set(false);
    }
  }

  return (<>
    <Dialog
      accessibilityLabel={title()}
      animation="fade"
      backdropTestID="channels-backdrop"
      backdropClass="bg-black/45"
      closeOnBackdropPress={!saving()}
      closeOnEscape={!saving()}
      closeOnSwipe={false}
      onOpenChange={() => { if (!saving()) props.close(false); }}
      class="m-auto h-[82%] max-h-[500px] w-[90%] max-w-[820px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl"
    >
      <View class="shrink-0 flex-row items-center gap-3 border-b border-border bg-muted/50 px-[18px] py-2.5">
        <Text role="header" class="min-w-0 flex-1 text-sm font-semibold text-foreground">{title()}</Text>
        <Text class="text-xs font-medium text-muted-foreground">{t("models.protocol")}</Text>
        <ProtocolSelector value={protocol()} select={changeProtocol} disabled={readOnly()} />
        <Button testID="channels-close" style={{ userSelect: "none" }} accessibilityLabel={t("channels.close")} disabled={saving()} onPress={() => props.close(false)}
          class="size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Image src={closeIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
        </Button>
      </View>
      <View selectable class="min-h-0 flex-1 flex-row">
        <Scroll class="min-h-0 w-[47%] border-r border-border" contentClass="gap-2.5 px-[18px] py-3">
          <If when={protocol() === "gemini"}>
            <Text testID="models-gemini-limit" role="text" class="text-xs text-muted-foreground">{t("models.geminiLimit")}</Text>
          </If>
          <View class="gap-1">
            <Text class="text-xs font-medium text-foreground">{t("models.url")}</Text>
            <Input testID="models-url" ref={input => { addressInput = input; }} value={baseUrl()} disabled={readOnly()}
              accessibilityLabel={t("models.url")} accessibilityState={{ invalid: !!attempted() && invalidUrl() }}
              autoFocus={!channel} autoComplete="off" autoCorrect={false} autoCapitalize="none" keyboardType="url"
              placeholder="https://api.example.com" returnKeyType="next" onSubmit={() => focusFirstKeyInput()}
              onChange={({ value }) => changeUrl(value)} class={`${fieldClass} ${!!attempted() && invalidUrl() ? "border-destructive" : ""}`} />
          </View>
          <View class="gap-1.5">
            <View class="flex-row items-center justify-between gap-2">
              <View class="min-w-0 flex-1 flex-row items-center gap-1.5">
                <Text class="text-xs font-medium text-foreground">{t("models.apiKey")}</Text>
                <If when={keyEntries().length > 1}>
                  <Text testID="channels-keys-summary" class="truncate rounded-full border border-border bg-muted/60 px-1.5 py-0.5 text-[10px] font-medium tabular-nums text-muted-foreground">
                    {t("channels.keysRoundRobin", {
                      enabled: String(keyEntries().filter(entry => entry.enabled).length),
                      total: String(keyEntries().length),
                    })}
                  </Text>
                </If>
              </View>
              <Button
                testID="channels-key-add"
                style={{ userSelect: "none" }}
                disabled={readOnly() || loadingKey()}
                accessibilityLabel={t("channels.addKey")}
                onPress={addKeyRow}
                class="h-6 shrink-0 cursor-pointer flex-row items-center gap-0.5 rounded-md px-1.5 transition-colors duration-150 hover:bg-foreground/[0.08] active:bg-foreground/[0.14] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
              >
                <Image src={addIcon} class="size-3" style={{ tintColor: token("primary") }} />
                <Text class="text-xs font-medium text-primary">{t("channels.addKey")}</Text>
              </Button>
            </View>
            <View class="gap-1.5">
              <Each of={indexedKeys()} key={row => row.entry.localId}>
                {row => {
                  const entry = () => row().entry;
                  const index = () => row().index;
                  const labelId = () => index() === 0 ? "models-api-key-label" : `models-api-key-label-${index()}`;
                  const inputId = () => index() === 0 ? "models-api-key" : `models-api-key-${index()}`;
                  const toggleId = () => index() === 0 ? "models-api-key-toggle" : `models-api-key-toggle-${index()}`;
                  const placeholder = () => isKeyReusable(entry())
                    ? t("channels.keepKey")
                    : index() > 0 ? t("channels.keyPlaceholder", { index: String(index() + 1) }) : "";
                  return (
                    <View class="flex-row items-center gap-1.5">
                      <If when={showRowControls()}>
                        <Checkbox
                          testID={`models-api-key-enabled-${index()}`}
                          style={{ userSelect: "none" }}
                          accessibilityLabel={t("channels.enableKey")}
                          checked={entry().enabled}
                          disabled={readOnly() || loadingKey()}
                          onChange={({ checked }) => toggleKeyEnabled(entry().localId, checked)}
                          class="size-6 shrink-0 cursor-pointer items-center justify-center rounded-md transition-colors duration-150 hover:bg-foreground/[0.08] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                          indicatorClass="size-3.5 items-center justify-center rounded border border-input checked:border-action checked:bg-action"
                          indicator={<If when={entry().enabled}><Text class="text-[10px] font-semibold text-primary-foreground">✓</Text></If>}
                        />
                      </If>
                      <Input
                        testID={labelId()}
                        value={entry().label}
                        disabled={readOnly() || loadingKey()}
                        accessibilityLabel={t("channels.keyName")}
                        autoComplete="off"
                        autoCorrect={false}
                        autoCapitalize="none"
                        placeholder={t("channels.keyNameHint")}
                        onChange={({ value }) => changeKeyLabel(entry().localId, value)}
                        class={`h-8 w-[84px] shrink-0 rounded-lg border border-input bg-background px-2 text-xs text-foreground placeholder:text-muted-foreground focus:border-primary disabled:opacity-50 ${
                          entry().enabled ? "" : "opacity-60"
                        }`}
                      />
                      <View class={`h-8 min-w-0 flex-1 flex-row items-center gap-1 rounded-lg border bg-background pl-2.5 pr-1 focus-within:border-primary ${
                        !!attempted() && missingKey() ? "border-destructive" : "border-input"
                      } ${entry().enabled ? "" : "opacity-60"}`}>
                        <Input
                          testID={inputId()}
                          ref={input => {
                            const id = entry().localId;
                            keyInputs.set(id, input);
                            if (id === pendingFocusLocalId) {
                              pendingFocusLocalId = undefined;
                              input.focus();
                            }
                          }}
                          value={entry().secret}
                          disabled={readOnly() || loadingKey()}
                          accessibilityLabel={t("models.apiKey")}
                          accessibilityState={{ invalid: !!attempted() && missingKey() }}
                          masked={!entry().visible}
                          autoComplete="off"
                          autoCorrect={false}
                          autoCapitalize="none"
                          placeholder={placeholder()}
                          onChange={({ value }) => changeKeySecret(entry().localId, value)}
                          class="h-7 min-w-0 flex-1 text-[13px] text-foreground placeholder:text-muted-foreground disabled:opacity-50"
                        />
                        <Button
                          testID={toggleId()}
                          style={{ userSelect: "none" }}
                          disabled={readOnly() || loadingKey()}
                          accessibilityLabel={entry().visible ? t("channels.hideKey") : t("channels.showKey")}
                          onPress={() => toggleKeyVisible(entry().localId)}
                          class="size-6 shrink-0 cursor-pointer items-center justify-center rounded-md transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                        >
                          <Image src={entry().visible ? eyeOffIcon : eyeIcon} class="size-4" style={{ tintColor: token("muted-foreground") }} />
                        </Button>
                      </View>
                      <If when={showRowControls()}>
                        <Button
                          testID={`models-api-key-remove-${index()}`}
                          style={{ userSelect: "none" }}
                          disabled={readOnly() || loadingKey()}
                          accessibilityLabel={t("channels.removeKey")}
                          onPress={() => removeKeyRow(entry().localId)}
                          class="size-7 shrink-0 cursor-pointer items-center justify-center rounded-md transition-colors duration-150 hover:bg-destructive/15 active:bg-destructive/20 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                        >
                          <Image src={closeIcon} class="size-3.5" style={{ tintColor: token("muted-foreground") }} />
                        </Button>
                      </If>
                    </View>
                  );
                }}
              </Each>
            </View>
          </View>
          <View class="gap-1">
            <Text class="text-xs font-medium text-foreground">{t("channels.name")}</Text>
            <Input testID="channels-name" value={name()} disabled={readOnly()} accessibilityLabel={t("channels.name")}
              placeholder={address()?.host || t("channels.nameHint")} autoCorrect={false} autoCapitalize="none"
              onChange={({ value }) => { name.set(value); if (fetching()) invalidate(true); }} class={fieldClass} />
          </View>
          <View class="flex-row items-center gap-2.5 pt-1">
            <Text class="min-w-0 flex-1 text-xs text-muted-foreground">{t("channels.fetchNote")}</Text>
            <Button testID="channels-fetch" style={{ userSelect: "none" }} disabled={readOnly() || fetching() || loadingKey()} onPress={fetchModels}
              class="h-8 shrink-0 cursor-pointer justify-center rounded-lg bg-accent px-3 transition-colors duration-150 hover:opacity-80 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-[13px] font-semibold text-primary">{fetching() ? t("channels.loading") : t("channels.fetch")}</Text>
            </Button>
          </View>
        </Scroll>
        <View class="min-w-0 flex-1 gap-2 px-4 py-3">
          <View class="shrink-0 flex-row items-center gap-2">
            <Text role="header" class="shrink-0 text-[13px] font-semibold text-foreground">{t("channels.models")}</Text>
            <Button
              testID="channels-count"
              style={{ userSelect: "none" }}
              disabled={!selectedOnly() && selected().length === 0}
              accessibilityLabel={selectedOnly() ? t("channels.showAllModels") : t("channels.filterSelected")}
              accessibilityState={{ checked: selectedOnly() }}
              onPress={toggleSelectedOnly}
              tooltip={
                <Tooltip class="max-w-[260px] rounded-md border border-border bg-card px-2 py-1 shadow-sm">
                  <Text class="text-xs text-foreground">{selectedOnly() ? t("channels.showAllModels") : t("channels.filterSelected")}</Text>
                </Tooltip>
              }
              class={`h-6 shrink-0 flex-row items-center gap-1 rounded-full border px-2 transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary disabled:cursor-default disabled:opacity-60 ${
                selectedOnly()
                  ? "cursor-pointer border-primary/40 bg-accent"
                  : "cursor-pointer border-border bg-muted/50 hover:border-foreground/25 hover:bg-foreground/[0.08] active:bg-foreground/[0.14]"
              }`}
            >
              <Text class={`text-xs font-medium tabular-nums ${selectedOnly() ? "text-primary" : "text-muted-foreground"}`}>
                {t("channels.selected", { count: String(selected().length) })}
              </Text>
            </Button>
            <View class="min-w-0 flex-1" />
            <Button testID="channels-manual" style={{ userSelect: "none" }} disabled={readOnly()} onPress={() => manual() ? closeManual() : manual.set(true)}
              class="h-6 shrink-0 cursor-pointer justify-center rounded-lg px-2 transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-xs font-medium text-primary">{manual() ? t("models.cancel") : t("channels.manual")}</Text>
            </Button>
          </View>
          <If when={manual()} else={
            <If when={hasCatalog()}>
              <Input testID="channels-search" value={search()} placeholder={t("channels.search")} accessibilityLabel={t("channels.search")}
                autoCorrect={false} autoCapitalize="none" onChange={({ value }) => search.set(value)} class={fieldClass} />
            </If>
          }>
            <View class="shrink-0 flex-row items-center gap-2">
              <Input testID="channels-manual-id" ref={input => { manualInput = input; }} value={modelId()} disabled={readOnly()} autoFocus placeholder={t("models.model")}
                accessibilityState={{ invalid: manualError() }}
                accessibilityLabel={t("models.model")} autoCorrect={false} autoCapitalize="none"
                onChange={({ value }) => modelId.set(value)} onSubmit={addManual} class={`${fieldClass} flex-1 ${manualError() ? "border-destructive" : ""}`} />
              <Button testID="channels-manual-add" style={{ userSelect: "none" }} disabled={readOnly() || !modelId().trim()} onPress={addManual} class={buttonClass}>
                <Text class="text-xs font-medium text-foreground">{t("channels.addId")}</Text>
              </Button>
            </View>
          </If>
          <If when={discovery() === "empty"}>
            <Text accessibilityLiveRegion="polite" class="text-xs text-muted-foreground">{t("channels.empty")}</Text>
          </If>
          <If when={catalogItems().length > 0} else={
            <View class="min-h-0 flex-1 items-center justify-center gap-2 px-4">
              <Text class="text-center text-[13px] text-muted-foreground">{fetching() ? t("channels.loading") : hasCatalog() ? t("models.noResults") : discovery() === "idle" && !failure() ? t("channels.start") : ""}</Text>
              <If when={selectedOnly()}>
                <Button testID="channels-show-all" style={{ userSelect: "none" }} onPress={toggleSelectedOnly}
                  class="h-7 cursor-pointer justify-center rounded-lg px-2.5 transition-colors duration-150 hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary">
                  <Text class="text-xs font-medium text-primary">{t("channels.showAllModels")}</Text>
                </Button>
              </If>
            </View>
          }>
            <List each={catalogItems()} keyExtractor={(item: CatalogItem) => item.key} estimatedItemSize={32} class="min-h-0 flex-1">
              {item => {
                const currentItem = () => item();
                const isHeader = () => currentItem().kind === "header";
                const isError = () => currentItem().kind === "error";
                const isEmpty = () => currentItem().kind === "empty";
                const header = () => currentItem() as Extract<CatalogItem, { kind: "header" }>;
                const model = () => {
                  const value = currentItem();
                  return value.kind === "model" ? value.model : "";
                };
                const testId = () => {
                  const value = currentItem();
                  return value.kind === "model" ? value.testId : "";
                };
                const checked = () => selected().includes(model());
                const isDefault = () => model() === channel?.defaultModel;
                return (
                  <If when={isHeader()} else={
                    <If when={isError()} else={
                      <If when={isEmpty()} else={
                        <View class="h-8 flex-row items-center gap-1">
                          <Checkbox testID={testId()} style={{ userSelect: "none" }} accessibilityLabel={model()} checked={checked()} disabled={readOnly()}
                            onChange={({ checked }) => toggle(model(), checked)}
                            class="h-8 min-w-0 flex-1 cursor-pointer flex-row items-center gap-2 rounded-lg px-2 transition-colors duration-150 hover:bg-foreground/[0.10] active:bg-foreground/[0.16] disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
                            indicatorClass="size-3.5 items-center justify-center rounded border border-input checked:border-action checked:bg-action"
                            indicator={<If when={checked()}><Text class="text-[10px] font-semibold text-primary-foreground">✓</Text></If>}>
                            <Text class="min-w-0 flex-1 truncate text-[13px] text-foreground" tooltip={
                              <Tooltip class="max-w-[380px] rounded-md border border-border bg-card px-2 py-1 shadow-sm">
                                <Text class="text-xs text-foreground">{model()}</Text>
                              </Tooltip>
                            }>{model()}</Text>
                            <If when={isDefault()}><Text class="text-xs font-semibold text-primary">{t("models.defaultModel")}</Text></If>
                          </Checkbox>
                          <If when={declarations().has(model())}>
                            <Button testID={`channels-specs-${model()}`} style={{ userSelect: "none" }} hasPopup disabled={readOnly()} onPress={() => inspecting.set(model())}
                              accessibilityLabel={t("channels.specsNote")} accessibilityDescription={model()}
                              class="h-6 shrink-0 cursor-pointer justify-center rounded-md bg-accent px-2 transition-colors duration-150 hover:opacity-80 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
                              <Text class="text-xs font-medium text-primary">{t("channels.specs")}</Text>
                            </Button>
                          </If>
                        </View>
                      }>
                        <View class="h-7 justify-center px-2">
                          <Text class="truncate text-xs text-muted-foreground">{t("channels.groupEmpty")}</Text>
                        </View>
                      </If>
                    }>
                      <View testID={`channels-group-error-${currentItem().kind === "error" ? (currentItem() as Extract<CatalogItem, { kind: "error" }>).groupId : ""}`} class="px-2 py-1">
                        <Text class="text-xs text-destructive" tooltip={
                          <Tooltip class="max-w-[320px] rounded-md border border-border bg-card px-2 py-1 shadow-sm">
                            <Text class="text-xs text-destructive">{currentItem().kind === "error" ? (currentItem() as Extract<CatalogItem, { kind: "error" }>).message : ""}</Text>
                          </Tooltip>
                        }>{currentItem().kind === "error" ? (currentItem() as Extract<CatalogItem, { kind: "error" }>).message : ""}</Text>
                      </View>
                    </If>
                  }>
                    <View class={header().first ? "pt-0.5 pb-0.5" : "mt-1.5 border-t border-border/70 pt-1.5 pb-0.5"}>
                      <Button
                        testID={`channels-group-header-${header().groupId}`}
                        style={{ userSelect: "none" }}
                        disabled={!header().collapsible}
                        accessibilityLabel={t("channels.toggleGroupNamed", { name: header().title })}
                        accessibilityState={{ expanded: !header().collapsed }}
                        onPress={() => { if (header().collapsible) toggleGroupCollapsed(header().groupId); }}
                        class={`h-6 flex-row items-center gap-1.5 rounded-md px-1 transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary ${
                          header().collapsible
                            ? "cursor-pointer hover:bg-foreground/[0.06] active:bg-foreground/[0.10]"
                            : "cursor-default"
                        }`}
                      >
                        <Image
                          src={header().collapsed ? chevronRightIcon : chevronDownIcon}
                          class="size-3.5 shrink-0"
                          style={{ tintColor: token("muted-foreground") }}
                        />
                        <Text class="min-w-0 shrink truncate text-[11px] font-semibold text-foreground/85">
                          {header().title}
                        </Text>
                        <Text class={`shrink-0 rounded-full border px-1.5 py-0.5 text-[10px] font-medium tabular-nums ${
                          header().hasError
                            ? "border-destructive/30 bg-destructive/10 text-destructive"
                            : header().selectedCount > 0
                              ? "border-primary/30 bg-accent text-primary"
                              : "border-border bg-muted/60 text-muted-foreground"
                        }`}>
                          {header().hasError
                            ? t("channels.groupFailed")
                            : header().selectedCount > 0
                              ? `${header().selectedCount}/${header().count}`
                              : String(header().count)}
                        </Text>
                      </Button>
                    </View>
                  </If>
                );
              }}
            </List>
          </If>
          <If when={channel}>
            <Text class="shrink-0 text-xs text-muted-foreground">{t("channels.disableNote")}</Text>
          </If>
        </View>
      </View>
      <View class="shrink-0 flex-row items-center gap-2 border-t border-border px-[18px] py-3">
        <View selectable class="min-w-0 flex-1">
          <Text testID="channels-key-note" role="text" class="text-xs text-muted-foreground">{stale() ? "" : scopeNote()}</Text>
        </View>
        <Button
          testID="models-cancel"
          disabled={saving()}
          onPress={() => props.close(false)}
          class={buttonClass}
        >
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button
          testID="models-save"
          disabled={readOnly() || fetching() || loadingKey()}
          onPress={save}
          class="h-8 shrink-0 cursor-pointer justify-center rounded-lg bg-action px-3 hover:opacity-90 active:opacity-75 disabled:cursor-default disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary"
        >
          <Text class="text-[13px] font-medium text-primary-foreground">{saving() ? t("models.saving") : t("models.save")}</Text>
        </Button>
      </View>
      <ToastViewport inDialog />
    </Dialog>
    <If when={details()}>{model => <ChannelSpecs model={model()} close={() => inspecting.set(undefined)} />}</If>
  </>);
}
