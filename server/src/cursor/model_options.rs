use crate::{
    model::{parse_token_count, ModelLatency, ModelSpec, ReasoningSpec},
    Error, Result,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Options {
    pub(super) reasoning: Option<ReasoningSpec>,
    pub(super) fast: Option<bool>,
    pub(super) context: Option<u64>,
}

impl Options {
    pub(super) fn from_parameters<'input>(
        thinking_default: bool,
        parameters: impl Iterator<Item = (&'input str, &'input str)>,
    ) -> Result<Self> {
        let mut options = Self::default();
        let mut thinking = None;
        let mut effort = None;
        for (id, raw) in parameters {
            let value = raw.trim();
            let boolean = || {
                value
                    .parse::<bool>()
                    .map_err(|_| Error::Protocol(format!("invalid Cursor boolean parameter: {id}")))
            };
            match id {
                "effort" | "reasoning" | "reasoning_effort" if !matches!(value, "" | "default") => {
                    effort = Some(value);
                }
                "thinking" => thinking = Some(boolean()?),
                "fast" => options.fast = Some(boolean()?),
                "context" => {
                    let count = parse_token_count(value)
                        .filter(|tokens| (1..=i32::MAX as u64).contains(tokens))
                        .ok_or_else(|| {
                            Error::Protocol("invalid Cursor context token count".into())
                        })?;
                    options.context = Some(count);
                }
                _ => {}
            }
        }
        if thinking == Some(false) || effort == Some("none") {
            options.reasoning = Some(ReasoningSpec::disabled());
        } else if thinking_default || thinking == Some(true) || effort.is_some() {
            options.reasoning = Some(ReasoningSpec {
                enabled: true,
                effort: effort.map(str::to_owned),
                ..Default::default()
            });
        }
        Ok(options)
    }

    pub(super) fn configure(self, model: &mut ModelSpec) {
        model.reasoning = self.reasoning.unwrap_or_default();
        model.latency = match self.fast {
            Some(true) => ModelLatency::Fast,
            Some(false) => ModelLatency::FastDisabled,
            None => ModelLatency::Standard,
        };
        model.context_window_tokens = self.context;
    }
}
