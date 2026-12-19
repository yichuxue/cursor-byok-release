import type { CommitDraft, Gateway, Snapshot } from "cursor-byok/native";
import { cleanup, computed, locale, resource, signal, Text, View } from "nsh";
import { Button, Dialog, Input } from "nsh/base";
import { t } from "nsh/i18n";
import { AuxiliaryModelSelect, modelChoices, ModelLabel, type AuxiliaryOption } from "./AuxiliaryModelSelect";

export interface CommitActions {
  load: Gateway["commitSettings"];
  save: (draft: CommitDraft, dialogOpen: () => boolean) => Promise<boolean>;
}

const buttonClass = "h-8 shrink-0 justify-center rounded-lg border border-border px-3 hover:bg-muted disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary";
const fieldClass = "rounded-lg border border-input bg-background px-2.5 text-[13px] text-foreground disabled:opacity-50 focus:border-primary placeholder:text-muted-foreground";
const defaultLocale = () => /^zh(-|$)/i.test(locale()) ? "zh-CN" : "en-US";
const language = (value: string) => value === "zh-CN" ? "简体中文" : "English";

function CommitForm(props: { draft: CommitDraft; options: AuxiliaryOption[]; blocked: boolean; save: CommitActions["save"]; close: () => void }) {
  const modelId = signal(props.draft.modelId);
  const prompt = signal(props.draft.prompt);
  const promptLocale = signal(props.draft.locale);
  const limit = signal(String(props.draft.diffLimit));
  const saving = signal(false);
  const failed = signal(false);
  const invalid = computed(() => {
    const option = props.options.find(item => item.value === modelId());
    if (!option) return t("commit.missing");
    if (option.blocked) return t("channels.noKey");
    if (!/^[0-9]+$/.test(limit()) || Number(limit()) < 1000 || Number(limit()) > 40000) return t("commit.limitInvalid");
    if (prompt() && (!prompt().trim() || new TextEncoder().encode(prompt()).length > 65536)) return t("commit.promptInvalid");
    return "";
  });
  let active = true;
  cleanup(() => { active = false; });

  function changePrompt(value: string) {
    if (!value) promptLocale.set(defaultLocale());
    prompt.set(value);
    failed.set(false);
  }

  async function save() {
    if (!active || saving() || props.blocked || invalid()) return;
    saving.set(true);
    failed.set(false);
    const saved = await props.save({ modelId: modelId(), prompt: prompt(), locale: promptLocale(), diffLimit: Number(limit()) }, () => active);
    if (!active) return;
    if (saved) props.close();
    else {
      failed.set(true);
      saving.set(false);
    }
  }

  return (
    <Dialog accessibilityLabel={t("commit.title")} animation="fade" backdropClass="bg-black/45" onOpenChange={props.close}
      closeOnEscape={!saving()} closeOnBackdropPress={!saving()}
      class="m-auto w-[90%] max-w-[660px] overflow-hidden rounded-[14px] border border-border bg-card shadow-xl">
      <View class="border-b border-border bg-muted/50 px-[18px] py-3">
        <Text role="header" class="text-sm font-semibold text-foreground">{t("commit.title")}</Text>
      </View>
      <View class="gap-2.5 px-[18px] py-3.5">
        <Text class="text-xs text-muted-foreground">{t("commit.scope")}</Text>
        <View class="gap-1.5">
          <AuxiliaryModelSelect testID="commit-model" label={t("commit.model")} missing={t("commit.missing")}
            options={props.options} id={modelId()} disabled={saving()} select={value => { modelId.set(value); failed.set(false); }} />
          <Text class="text-xs text-muted-foreground">{t("commit.disclosure")}</Text>
        </View>
        <View class="gap-1">
          <View class="flex-row items-center justify-between gap-2">
            <Text class="text-xs font-medium text-foreground">{t("commit.prompt")}</Text>
            <Button testID="commit-reset" disabled={saving()} onPress={() => changePrompt("")}
              class="h-7 justify-center rounded-md px-2 hover:bg-accent disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
              <Text class="text-xs font-medium text-primary">{t("commit.reset", { language: language(defaultLocale()) })}</Text>
            </Button>
          </View>
          <Input testID="commit-prompt" accessibilityLabel={t("commit.prompt")} value={prompt()} disabled={saving()} multiline
            autoComplete="off" autoCorrect={false} autoCapitalize="none" placeholder={t("commit.builtIn", { language: language(promptLocale()) })}
            onChange={({ value }) => changePrompt(value)} class={`${fieldClass} h-24 py-2`} />
        </View>
        <View class="flex-row items-center gap-3">
          <View class="min-w-0 flex-1 gap-1">
            <Text class="text-xs font-medium text-foreground">{t("commit.limit")}</Text>
            <Text class="text-xs text-muted-foreground">{t("commit.limitHint")}</Text>
          </View>
          <Input testID="commit-limit" accessibilityLabel={t("commit.limit")} value={limit()} disabled={saving()} keyboardType="number-pad"
            autoComplete="off" autoCorrect={false} onChange={({ value }) => { limit.set(value); failed.set(false); }}
            class={`${fieldClass} h-8 w-24 tabular-nums`} />
        </View>
        <If when={invalid() || failed()}>
          <Text testID={invalid() ? "commit-invalid" : "commit-save-error"} role="alert" class="text-xs text-destructive">{invalid() || t("commit.saveFailed")}</Text>
        </If>
      </View>
      <View class="flex-row justify-end gap-2 border-t border-border px-[18px] py-3">
        <Button testID="commit-cancel" disabled={saving()} onPress={props.close} class={buttonClass}>
          <Text class="text-[13px] font-medium text-foreground">{t("models.cancel")}</Text>
        </Button>
        <Button testID="commit-save" disabled={saving() || props.blocked || !!invalid()} onPress={save}
          class="h-8 justify-center rounded-lg bg-action px-3 hover:opacity-90 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary">
          <Text class="text-[13px] font-medium text-primary-foreground">{saving() ? t("models.saving") : t("models.save")}</Text>
        </Button>
      </View>
    </Dialog>
  );
}

export function CommitSettings(props: { snapshot: Snapshot; actions: CommitActions; writing: boolean; blocked: boolean }) {
  const saved = resource(() => !props.writing, () => props.actions.load());
  const editing = signal(false);
  const options = computed(() => modelChoices(props.snapshot, t("commit.disabled")));
  const target = computed(() => options().find(option => option.value && option.value === saved()?.modelId));
  return (
    <View class="rounded-[14px] border border-border bg-card">
      <View class="h-11 justify-center rounded-t-[14px] border-b border-border bg-muted/50 px-[18px]">
        <Text role="header" class="text-sm font-semibold text-foreground">{t("commit.title")}</Text>
      </View>
      <View class="gap-2 px-[18px] py-3.5">
        <Text class="text-xs text-muted-foreground">{t("commit.scope")}</Text>
        <Text class="text-xs text-muted-foreground">{t("commit.disclosure")}</Text>
        <View class="flex-row items-center justify-between gap-3">
          <If when={saved.state() === "errored"} else={
            <If when={saved()} else={<Text class="text-xs text-muted-foreground">{t("commit.loading")}</Text>}>
              {draft => (
                <>
                  <ModelLabel id={draft().modelId} options={options()} missing={t("commit.missing")} testID="commit-current" />
                  <Button testID="commit-edit" disabled={props.blocked || saved.loading()} onPress={() => editing.set(true)} class={buttonClass}>
                    <Text class="text-xs font-medium text-foreground">{t("commit.edit")}</Text>
                  </Button>
                </>
              )}
            </If>
          }>
            <Text role="alert" testID="commit-load-error" class="min-w-0 flex-1 text-xs text-destructive">{t("commit.loadFailed")}</Text>
            <Button testID="commit-retry" onPress={saved.refetch} class={buttonClass}>
              <Text class="text-xs font-medium text-foreground">{t("nav.retry")}</Text>
            </Button>
          </If>
        </View>
        <If when={target()?.blocked}>
          <Text testID="commit-blocked" role="alert" class="text-xs text-destructive">{t("channels.noKey")}</Text>
        </If>
      </View>
      <If when={editing() ? saved() : undefined}>
        {draft => <CommitForm draft={draft()} options={options()} blocked={props.blocked} save={props.actions.save} close={() => editing.set(false)} />}
      </If>
    </View>
  );
}
