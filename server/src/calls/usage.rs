use crate::{
    model::{ProviderType, Usage},
    provider::CallRecorder,
    Result,
};

#[derive(Clone, Copy, Default)]
pub(crate) struct StreamUsage {
    reported: Usage,
    gemini_candidates: Option<u64>,
}

pub(crate) fn merge_report(current: &mut Usage, update: Usage) {
    let mut stream = StreamUsage {
        reported: *current,
        ..Default::default()
    };
    stream.merge_with(None, update);
    *current = stream.snapshot().unwrap_or_default();
}

fn corrected(previous: Option<u64>, incoming: Option<u64>) -> bool {
    matches!((previous, incoming), (Some(before), Some(after)) if before != after)
}

impl StreamUsage {
    pub(crate) fn merge(&mut self, protocol: ProviderType, update: Usage) {
        self.merge_with(Some(protocol), update);
    }

    fn merge_with(&mut self, protocol: Option<ProviderType>, update: Usage) {
        let current = &mut self.reported;
        let changed_input = corrected(current.input_tokens, update.input_tokens);
        let changed_context = match protocol {
            Some(ProviderType::Anthropic) => {
                corrected(current.cache_read_tokens, update.cache_read_tokens)
                    || corrected(current.cache_write_tokens, update.cache_write_tokens)
            }
            _ => corrected(current.context_input_tokens, update.context_input_tokens),
        };
        let changed_output = corrected(current.output_tokens, update.output_tokens);
        if protocol != Some(ProviderType::Gemini)
            && (changed_input || changed_context || changed_output)
        {
            current.total_tokens = None;
        }
        current.total_tokens = update.total_tokens.or(current.total_tokens);
        current.input_tokens = update.input_tokens.or(current.input_tokens);
        current.output_tokens = update.output_tokens.or(current.output_tokens);
        current.cache_read_tokens = update.cache_read_tokens.or(current.cache_read_tokens);
        current.cache_write_tokens = update.cache_write_tokens.or(current.cache_write_tokens);
        current.reasoning_tokens = update.reasoning_tokens.or(current.reasoning_tokens);
        current.context_input_tokens = match protocol {
            Some(ProviderType::Anthropic) => current.input_tokens.and_then(|input| {
                input
                    .checked_add(current.cache_read_tokens.unwrap_or_default())?
                    .checked_add(current.cache_write_tokens.unwrap_or_default())
            }),
            None if changed_input => update.context_input_tokens,
            None => update.context_input_tokens.or(current.context_input_tokens),
            Some(_) => update
                .context_input_tokens
                .or(update.input_tokens)
                .or(current.context_input_tokens),
        };
    }

    pub(crate) fn snapshot(&self) -> Option<Usage> {
        let mut measured = self.reported;
        if measured == Usage::default() {
            return None;
        }
        measured.total_tokens = measured.total_tokens.or_else(|| {
            let input = match (measured.cache_read_tokens, measured.cache_write_tokens) {
                (None, None) => measured.context_input_tokens.or(measured.input_tokens),
                _ => measured.context_input_tokens,
            };
            input?.checked_add(measured.output_tokens?)
        });
        Some(measured)
    }

    pub(crate) async fn observe(
        &mut self,
        recorder: Option<&CallRecorder>,
        protocol: ProviderType,
        update: Usage,
    ) -> Result<()> {
        if update == Usage::default() {
            return Ok(());
        }
        self.merge(protocol, update);
        self.record(recorder).await
    }

    pub(crate) async fn observe_gemini(
        &mut self,
        recorder: Option<&CallRecorder>,
        update: Usage,
        candidates: Option<u64>,
    ) -> Result<()> {
        self.gemini_candidates = candidates.or(self.gemini_candidates);
        self.merge(ProviderType::Gemini, update);
        self.reported.output_tokens = self
            .gemini_candidates
            .and_then(|output| output.checked_add(self.reported.reasoning_tokens?));
        self.record(recorder).await
    }

    async fn record(&self, recorder: Option<&CallRecorder>) -> Result<()> {
        if let Some(recorder) = recorder {
            recorder.usage_snapshot(*self).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::native_usage;
    use serde_json::json;

    #[test]
    fn partial_reports_replace_corrected_totals_without_reusing_outdated_context() {
        let mut usage = Usage {
            input_tokens: Some(7),
            context_input_tokens: Some(7),
            output_tokens: Some(2),
            total_tokens: Some(9),
            ..Default::default()
        };
        for (report, total) in [
            (json!({"completion_tokens":5}), Some(12)),
            (json!({"completion_tokens":0}), Some(7)),
            (json!({"completion_tokens":2,"total_tokens":0}), Some(0)),
            (json!({"completion_tokens":2}), Some(0)),
            (json!({"prompt_tokens":u64::MAX}), None),
            (json!({"prompt_tokens":8}), Some(10)),
        ] {
            merge_report(&mut usage, native_usage(ProviderType::OpenAiChat, &report));
            assert_eq!(usage.total_tokens, total);
        }
        merge_report(
            &mut usage,
            Usage {
                input_tokens: Some(9),
                cache_read_tokens: Some(3),
                ..Default::default()
            },
        );
        assert_eq!(usage.context_input_tokens, None);
        assert_eq!(usage.total_tokens, None);
        merge_report(
            &mut usage,
            Usage {
                context_input_tokens: Some(12),
                ..Default::default()
            },
        );
        assert_eq!(usage.total_tokens, Some(14));
    }

    #[tokio::test]
    async fn explicit_totals_survive_late_fields_until_a_known_component_is_corrected() {
        for protocol in [
            ProviderType::OpenAiChat,
            ProviderType::OpenAiResponses,
            ProviderType::Anthropic,
        ] {
            let mut stream = StreamUsage::default();
            for (input_tokens, output_tokens, total_tokens, expected) in [
                (None, None, Some(0), Some(0)),
                (Some(7), None, None, Some(0)),
                (Some(8), None, None, None),
                (None, Some(0), None, Some(8)),
                (Some(7), Some(2), Some(9), Some(9)),
                (None, Some(5), None, Some(12)),
                (None, Some(2), Some(16), Some(16)),
                (Some(7), Some(2), None, Some(16)),
                (Some(0), None, None, Some(2)),
                (None, Some(0), None, Some(0)),
            ] {
                let report = Usage {
                    input_tokens,
                    output_tokens,
                    total_tokens,
                    ..Default::default()
                };
                stream.observe(None, protocol, report).await.unwrap();
                assert_eq!(
                    stream.snapshot().unwrap().total_tokens,
                    expected,
                    "{protocol}"
                );
            }
        }
    }

    #[test]
    fn openai_cache_and_reasoning_breakdowns_never_change_explicit_totals() {
        for protocol in [ProviderType::OpenAiChat, ProviderType::OpenAiResponses] {
            let mut stream = StreamUsage::default();
            for (count, total_tokens) in [(Some(3), Some(19)), (Some(0), None)] {
                stream.merge(
                    protocol,
                    Usage {
                        cache_read_tokens: count,
                        reasoning_tokens: count,
                        total_tokens,
                        ..Default::default()
                    },
                );
                let usage = stream.snapshot().unwrap();
                assert_eq!(usage.total_tokens, Some(19));
                assert_eq!(usage.reasoning_tokens, count);
                assert_eq!(usage.cache_read_tokens, count);
                assert_eq!(usage.output_tokens, None);
            }
        }
    }

    #[test]
    fn anthropic_corrects_only_known_cache_components_and_checks_context_overflow() {
        let protocol = ProviderType::Anthropic;
        let mut stream = StreamUsage::default();
        for (report, context, total) in [
            (
                json!({"input_tokens":7,"output_tokens":2,"total_tokens":40}),
                Some(7),
                Some(40),
            ),
            (json!({"cache_read_input_tokens":3}), Some(10), Some(40)),
            (json!({"cache_creation_input_tokens":1}), Some(11), Some(40)),
            (json!({"input_tokens":7}), Some(11), Some(40)),
            (json!({"cache_read_input_tokens":0}), Some(8), Some(10)),
            (
                json!({"cache_read_input_tokens":3,"total_tokens":0}),
                Some(11),
                Some(0),
            ),
            (json!({"cache_creation_input_tokens":u64::MAX}), None, None),
            (json!({"cache_creation_input_tokens":0}), Some(10), Some(12)),
        ] {
            stream.merge(protocol, native_usage(protocol, &report));
            let measured = stream.snapshot().unwrap();
            assert_eq!(measured.context_input_tokens, context, "{report}");
            assert_eq!(measured.total_tokens, total, "{report}");
        }
    }

    #[tokio::test]
    async fn repeated_and_corrected_reports_replace_only_the_fields_they_contain() {
        let mut stream = StreamUsage::default();
        let input = Usage {
            input_tokens: Some(8),
            context_input_tokens: Some(8),
            cache_read_tokens: Some(1),
            ..Default::default()
        };
        let output = Usage {
            output_tokens: Some(9),
            reasoning_tokens: Some(2),
            ..Default::default()
        };
        for update in [input, output, output, Usage::default()] {
            stream
                .observe(None, ProviderType::OpenAiChat, update)
                .await
                .unwrap();
        }
        let first = stream.snapshot().unwrap();
        assert_eq!(first.total_tokens, Some(17));
        assert_eq!(first.reasoning_tokens, Some(2));
        stream
            .observe(
                None,
                ProviderType::OpenAiChat,
                Usage {
                    output_tokens: Some(7),
                    cache_read_tokens: Some(0),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let corrected = stream.snapshot().unwrap();
        assert_eq!(corrected.input_tokens, Some(8));
        assert_eq!(corrected.output_tokens, Some(7));
        assert_eq!(corrected.total_tokens, Some(15));
        assert_eq!(corrected.cache_read_tokens, Some(0));
        assert_eq!(corrected.cache_write_tokens, None);
        assert_eq!(corrected.reasoning_tokens, Some(2));
    }
}
