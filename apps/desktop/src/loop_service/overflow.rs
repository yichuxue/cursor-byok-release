//! Whether a provider failure means the prompt did not fit.

/// Recognises the overflow wording each provider family uses. Matching is on
/// lowercase substrings because the upstream sentence is the only signal a
/// provider gives for this condition: no status code or error type is reliable.
pub(crate) fn is_context_overflow(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    lowered.contains("prompt is too long")
        || lowered.contains("context window exceeded")
        || lowered.contains("model_context_window_exceeded")
        || lowered.contains("context_length_exceeded")
        || (lowered.contains("maximum context length") && lowered.contains("token"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_overflow_messages() {
        assert!(is_context_overflow(
            "prompt is too long: 200001 tokens > 200000 maximum"
        ));
        assert!(!is_context_overflow("401 Unauthorized: invalid api key"));
    }

    #[test]
    fn classifies_provider_codes_and_near_misses() {
        let cases = [
            ("OpenAI 400: CONTEXT_LENGTH_EXCEEDED", true),
            ("Anthropic error: Model_Context_Window_Exceeded", true),
            ("Request rejected: Context Window Exceeded", true),
            ("This model's Maximum Context Length is 128000 Tokens", true),
            ("429 Too Many Requests: token rate limit exceeded", false),
            (
                "Config error: maximum context length must be positive",
                false,
            ),
            ("Invalid parameter: max_tokens exceeds output limit", false),
            ("Context window usage reached 90% of budget", false),
            ("", false),
        ];
        for (message, expected) in cases {
            assert_eq!(is_context_overflow(message), expected, "{message:?}");
        }
    }
}
