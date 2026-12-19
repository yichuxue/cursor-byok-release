use crate::{cursor::protocol::proto::inference as pb, model::Usage};
use pb::inference_stream_response::Response;

fn count(value: Option<u64>) -> Option<i32> {
    i32::try_from(value?).ok()
}

fn basic(usage: Usage) -> Option<Response> {
    let context = usage.context_input_tokens.or_else(|| {
        if usage.cache_read_tokens.is_some() || usage.cache_write_tokens.is_some() {
            None
        } else {
            usage.input_tokens
        }
    });
    let prompt_tokens = count(context)?;
    let completion_tokens = count(usage.output_tokens)?;
    let total_tokens = match usage.total_tokens {
        Some(_) => count(usage.total_tokens),
        None => prompt_tokens.checked_add(completion_tokens),
    };
    Some(Response::Usage(pb::InferenceUsageInfo {
        prompt_tokens,
        completion_tokens,
        total_tokens,
    }))
}

fn extended(usage: Usage, context_window_tokens: Option<u64>) -> Option<Response> {
    Some(Response::ExtendedUsage(pb::InferenceExtendedUsageInfo {
        input_tokens: count(usage.input_tokens)?,
        output_tokens: count(usage.output_tokens)?,
        cache_read_tokens: count(usage.cache_read_tokens)?,
        cache_write_tokens: count(usage.cache_write_tokens)?,
        max_tokens: count(context_window_tokens)?,
        reasoning_tokens: count(usage.reasoning_tokens),
    }))
}

pub(super) fn responses(
    usage: Usage,
    context_window_tokens: Option<u64>,
) -> Vec<pb::InferenceStreamResponse> {
    [basic(usage), extended(usage, context_window_tokens)]
        .into_iter()
        .flatten()
        .map(|response| pb::InferenceStreamResponse {
            response: Some(response),
            ..Default::default()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_frame_requires_only_its_own_representable_fields() {
        let mut usage = Usage {
            input_tokens: Some(120),
            total_tokens: Some(135),
            cache_read_tokens: Some(80),
            ..Default::default()
        };
        assert!(responses(usage, Some(128_000)).is_empty());
        usage.output_tokens = Some(0);
        assert!(responses(usage, Some(128_000)).is_empty());
        usage.context_input_tokens = Some(120);
        let frames = responses(usage, Some(128_000));
        assert_eq!(frames.len(), 1);
        let Some(Response::Usage(basic)) = &frames[0].response else {
            panic!("expected basic usage");
        };
        assert_eq!(basic.completion_tokens, 0);
        assert_eq!(basic.total_tokens, Some(135));
        usage.cache_write_tokens = Some(0);
        assert_eq!(responses(usage, None).len(), 1);
        usage.context_input_tokens = None;
        let frames = responses(usage, Some(128_000));
        assert_eq!(frames.len(), 1);
        let Some(Response::ExtendedUsage(extended)) = &frames[0].response else {
            panic!("expected extended usage");
        };
        assert_eq!(extended.cache_write_tokens, 0);
        assert_eq!(extended.reasoning_tokens, None);
    }

    #[test]
    fn out_of_range_counts_are_never_clamped_or_replaced() {
        let mut usage = Usage {
            input_tokens: Some(2),
            output_tokens: Some(3),
            ..Default::default()
        };
        for (reported, expected) in [(None, Some(5)), (Some(0), Some(0)), (Some(u64::MAX), None)] {
            usage.total_tokens = reported;
            let Some(Response::Usage(info)) = basic(usage) else {
                panic!("expected basic usage");
            };
            assert_eq!(info.total_tokens, expected);
        }
        usage.input_tokens = Some(i32::MAX as u64);
        usage.total_tokens = None;
        let Some(Response::Usage(info)) = basic(usage) else {
            panic!("expected basic usage");
        };
        assert_eq!(info.total_tokens, None);
        usage.input_tokens = Some(u64::MAX);
        assert!(responses(usage, None).is_empty());
        usage.input_tokens = None;
        assert!(responses(usage, None).is_empty());
    }
}
