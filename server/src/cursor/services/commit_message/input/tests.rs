use super::*;
use crate::store::DEFAULT_COMMIT_DIFF_LIMIT as DIFF_TOTAL_LIMIT;

fn request(diffs: Vec<String>) -> ai::WriteGitCommitMessageRequest {
    ai::WriteGitCommitMessageRequest {
        diffs,
        ..Default::default()
    }
}

fn settings() -> CommitSettings {
    CommitSettings {
        prompt: "生成提交信息 🚀".into(),
        ..Default::default()
    }
}

#[test]
fn output_respects_the_model_or_plugin_limit_and_never_exceeds_the_window_share() {
    let request = request(vec!["+change".into()]);
    for (window, maximum, expected) in [
        (None, None, 30_000),
        (None, Some(33_000), 30_000),
        (None, Some(100), 100),
        (Some(4_096), Some(128), 128),
        (Some(4_096), Some(8_192), 512),
        (Some(4_096), None, 512),
    ] {
        let input = CommitInput::prepare(&request, &settings(), window, maximum).unwrap();
        assert_eq!(input.max_output_tokens, expected);
        assert!(!input.truncated);
    }
    for (window, maximum) in [(None, Some(0)), (Some(7), None), (Some(300), Some(8))] {
        assert!(matches!(
            CommitInput::prepare(&request, &settings(), window, maximum),
            Err(Error::Config(_))
        ));
    }
}

#[test]
fn prompt_and_one_unicode_change_must_fit_alongside_output_and_envelopes() {
    let settings = settings();
    let request = request(vec!["   ".into(), "🚀变更".into()]);
    let expected = format!("{INTRO}{DIFFS}--- Diff 1 ---\n🚀");
    let window = (settings.effective_prompt().len() + expected.len()) as u64 + MESSAGE_RESERVE + 16;
    assert!(matches!(
        CommitInput::prepare(&request, &settings, Some(window - 1), Some(16)),
        Err(Error::Config(_))
    ));
    let input = CommitInput::prepare(&request, &settings, Some(window), Some(16)).unwrap();
    assert_eq!(input.text, expected);
    assert_eq!((input.included_diffs, input.total_diffs), (1, 1));
    assert_eq!(input.diff_chars, "--- Diff 1 ---\n🚀".chars().count());
    assert!(input.truncated);
}

#[test]
fn diffs_have_priority_and_preview_counts_only_included_context() {
    let settings = settings();
    let mut request = request(vec!["变".repeat(2_000), "not included".into()]);
    request.previous_commit_messages = vec!["first".into(), "second".into()];
    request.explicit_context = Some(ai::ExplicitContext {
        context: "\"🚀\n".repeat(2_000),
        repo_context: None,
    });
    let input = CommitInput::prepare(&request, &settings, Some(1_024), Some(64)).unwrap();
    assert!(input
        .text
        .starts_with(&format!("{INTRO}{DIFFS}--- Diff 1 ---\n变")));
    assert!(input.text.ends_with(NOTICE));
    assert_eq!((input.included_diffs, input.total_diffs), (1, 2));
    assert_eq!(input.previous_commits, 0);
    assert!(input.truncated && !input.has_context);
    assert!(input.text.len() + settings.effective_prompt().len() + 64 + 256 <= 1_024);

    request.diffs = vec!["+change".into()];
    let input = CommitInput::prepare(&request, &settings, Some(1_024), Some(64)).unwrap();
    assert_eq!(input.previous_commits, 2);
    assert!(input.has_context && input.truncated);
    assert!(input.text.len() + settings.effective_prompt().len() + 64 + 256 <= 1_024);
    let (_, tail) = input.text.split_once(CONTEXT).unwrap();
    let (encoded, diff) = tail.split_once(DIFFS).unwrap();
    assert_eq!(diff, "--- Diff 1 ---\n+change");
    let value: serde_json::Value = serde_json::from_str(encoded).unwrap();
    assert!(value["context"].as_str().unwrap().ends_with(NOTICE));
}

#[test]
fn truncation_limits_apply_per_diff_and_in_total() {
    let request = request(vec![
        "变".repeat(20_000),
        "b".repeat(20_000),
        "c".repeat(20_000),
    ]);
    let input = CommitInput::prepare(&request, &settings(), None, None).unwrap();
    let (_, rendered) = input.text.split_once(DIFFS).unwrap();
    assert_eq!((input.included_diffs, input.total_diffs), (3, 3));
    for diff in rendered.split("\n\n") {
        assert!(diff.ends_with(NOTICE));
        assert!(diff.chars().count() <= DIFF_SINGLE_LIMIT);
    }
    assert!(input.truncated);
    assert_eq!(input.diff_chars, rendered.chars().count());
    assert!(input.diff_chars <= DIFF_TOTAL_LIMIT);
}

#[test]
fn many_small_diffs_cannot_exceed_the_budget_with_headings() {
    let request = request(vec!["改".to_owned(); 3_000]);
    let input = CommitInput::prepare(&request, &settings(), None, None).unwrap();
    let (_, rendered) = input.text.split_once(DIFFS).unwrap();
    assert!(rendered.starts_with("--- Diff 1 ---\n改\n\n--- Diff 2 ---\n改"));
    assert!(rendered.ends_with('改'));
    assert_eq!(rendered.chars().count(), input.diff_chars);
    assert!(input.diff_chars <= DIFF_TOTAL_LIMIT);
    assert!(input.included_diffs < input.total_diffs && input.truncated);
}

#[test]
fn tiny_text_budgets_keep_a_utf8_prefix_instead_of_an_oversized_notice() {
    assert_eq!(truncate_text("🚀变更", 0, usize::MAX), "");
    assert_eq!(truncate_text("🚀变更", 2, usize::MAX), "🚀变");
    assert_eq!(truncate_text("🚀变更", 3, usize::MAX), "🚀变更");
    assert_eq!(truncate_text("🚀变更", 3, 6), "🚀");
    assert_eq!(truncate_text("🚀变更", 3, 3), "");
    assert_eq!(
        truncate_text(&"🚀".repeat(30), 30, NOTICE.len() + 1),
        "🚀".repeat(4)
    );
}

#[test]
fn recent_commit_count_and_each_message_are_bounded() {
    let mut request = request(vec!["+change".into()]);
    request.previous_commit_messages = vec!["   ".into(), "  fix: 修复  ".into()];
    request
        .previous_commit_messages
        .extend(vec!["🚀".repeat(1_100); PREVIOUS_COMMIT_LIMIT]);
    let input = CommitInput::prepare(&request, &settings(), None, None).unwrap();
    assert!(input.truncated);
    let (_, tail) = input.text.split_once(HISTORY).unwrap();
    let (history, _) = tail.split_once(DIFFS).unwrap();
    let previous: Vec<_> = history.split("\n- ").collect();
    assert_eq!(previous.len(), PREVIOUS_COMMIT_LIMIT);
    assert_eq!(input.previous_commits, previous.len());
    assert_eq!(previous[0], "- fix: 修复");
    for message in &previous[1..] {
        assert_eq!(message.chars().count(), 1_000);
        assert!(message.ends_with(NOTICE));
    }
}

#[test]
fn explicit_context_drops_empty_fields_and_never_sends_an_empty_object() {
    let mut context = ai::ExplicitContext {
        context: "  ".into(),
        repo_context: None,
    };
    assert_eq!(
        explicit_context_json(&context, usize::MAX),
        (String::new(), false)
    );
    context.context = "背景".into();
    context.repo_context = Some("repo".into());
    assert_eq!(explicit_context_json(&context, 13), (String::new(), true));
    assert_eq!(
        explicit_context_json(&context, usize::MAX),
        (
            "{\"context\":\"背景\",\"repo_context\":\"repo\"}".into(),
            false
        )
    );
}

#[test]
fn explicit_context_stays_valid_json_after_escaping_and_truncation() {
    let (encoded, truncated) = explicit_context_json(
        &ai::ExplicitContext {
            context: "  背景  ".into(),
            repo_context: Some("变\"\\\n\u{0001}".repeat(8_000)),
        },
        usize::MAX,
    );
    assert!(truncated);
    assert!(encoded.chars().count() <= EXPLICIT_CONTEXT_LIMIT);
    let value: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(value["context"], "背景");
    let repo = value["repo_context"].as_str().unwrap();
    assert!(repo.starts_with("变\"\\\n\u{0001}"));
    assert!(repo.ends_with(NOTICE));
}
