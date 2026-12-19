import { Text } from "nsh";
import { Radio, RadioGroup } from "nsh/base";
import { t } from "nsh/i18n";

export const protocols = [
  { value: "openai-chat", label: "OpenAI Chat", path: "/chat/completions" },
  { value: "openai-responses", label: "OpenAI Responses", path: "/responses" },
  { value: "anthropic", label: "Anthropic", path: "/messages" },
  { value: "gemini", label: "Gemini", path: "/models" },
];

export function protocolLabel(value: string) {
  return protocols.find(option => option.value === value)?.label ?? value;
}

export function ProtocolSelector(props: {
  value: string;
  select: (value: string) => void;
  disabled?: boolean;
}) {
  return (
    <RadioGroup axis="horizontal" accessibilityLabel={t("models.protocol")} class="shrink-0 flex-row gap-0.5 rounded-[9px] border border-border bg-capsule p-0.5">
      <Each of={protocols}>
        {option => {
          const selected = () => props.value === option().value;
          return (
            <Radio
              testID={`models-protocol-${option().value}`}
              accessibilityLabel={option().label}
              checked={selected()}
              disabled={props.disabled}
              onChange={({ checked }) => { if (checked) props.select(option().value); }}
              class={`h-6 flex-row items-center justify-center gap-1.5 rounded-[7px] px-[9px] focus-visible:ring-2 focus-visible:ring-primary disabled:opacity-50 ${
                selected() ? "bg-selected shadow-sm" : "hover:bg-muted"
              }`}
            >
              <Text class={selected() ? "text-xs font-semibold text-foreground" : "text-xs font-medium text-muted-foreground"}>{option().label}</Text>
            </Radio>
          );
        }}
      </Each>
    </RadioGroup>
  );
}
