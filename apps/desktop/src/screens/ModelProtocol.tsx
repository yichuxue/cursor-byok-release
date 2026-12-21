import { Text } from "nsh";
import { Radio, RadioGroup } from "nsh/base";
import { t } from "nsh/i18n";

export const protocols = [
  { value: "openai-chat", label: "OpenAI Chat" },
  { value: "openai-responses", label: "OpenAI Responses" },
  { value: "anthropic", label: "Anthropic" },
  { value: "gemini", label: "Gemini" },
];

export function protocolLabel(value: string) {
  switch (value) {
    case "cursor-run-sse": return "Cursor RunInference";
    case "cursor-agent-sse": return "Cursor Agent";
    default: return protocols.find(option => option.value === value)?.label ?? value;
  }
}

export function ProtocolSelector(props: {
  value: string;
  select: (value: string) => void;
  disabled?: boolean;
}) {
  return (
    <RadioGroup
      axis="horizontal"
      accessibilityLabel={t("models.protocol")}
      style={{ userSelect: "none" }}
      class="shrink-0 flex-row gap-0.5 rounded-[9px] border border-foreground/[0.08] bg-background p-0.5"
    >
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
              class={`group h-6 flex-row items-center justify-center rounded-[7px] border px-2.5 transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-primary disabled:cursor-default disabled:opacity-50 ${
                selected()
                  ? "cursor-default border-foreground/[0.16] bg-selected shadow-sm"
                  : "cursor-pointer border-transparent bg-transparent hover:bg-foreground/[0.07] active:bg-foreground/[0.12]"
              }`}
            >
              <Text class={`text-xs font-medium transition-colors duration-150 ${
                selected() ? "text-foreground" : "text-muted-foreground group-hover:text-foreground"
              }`}>{option().label}</Text>
            </Radio>
          );
        }}
      </Each>
    </RadioGroup>
  );
}
