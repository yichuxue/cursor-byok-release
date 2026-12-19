use super::*;

fn assert_rejected<Output: std::fmt::Debug>(result: Result<Output>) {
    let Error::Provider(message) = result.unwrap_err() else {
        panic!("expected provider error");
    };
    assert!(!message.contains("private"));
}

fn with_lookup() -> ResponseOutput {
    ResponseOutput::new(&json!({"tools":[{"type":"function","name":"lookup"}]}))
}

#[test]
fn parallel_tools_wait_for_completion_and_use_the_original_output_index() {
    let mut output = with_lookup();
    for (kind, event) in [
        (
            "response.function_call_arguments.delta",
            json!({"output_index":3,"delta":"{"}),
        ),
        (
            "response.output_item.added",
            json!({"output_index":1,"item":{"type":"function_call","call_id":"first","name":"lookup"}}),
        ),
        (
            "response.output_item.added",
            json!({"output_index":3,"item":{"type":"function_call","call_id":"second","name":"lookup","arguments":""}}),
        ),
        (
            "response.function_call_arguments.delta",
            json!({"output_index":1,"delta":"{}"}),
        ),
        (
            "response.function_call_arguments.done",
            json!({"output_index":3,"arguments":""}),
        ),
        (
            "response.function_call_arguments.delta",
            json!({"output_index":3,"delta":"}"}),
        ),
    ] {
        assert!(output.observe(kind, &event).unwrap().is_empty());
    }
    let (events, reason) = output.finish(&json!({}), false).unwrap();
    assert_eq!(reason, FinishReason::ToolUse);
    assert_eq!(events.len(), 6);
    for (offset, index, id) in [(0, 1, "first"), (3, 3, "second")] {
        assert_eq!(
            &events[offset..offset + 3],
            &[
                ModelEvent::ToolCallStart {
                    index,
                    call_id: id.into(),
                    name: "lookup".into(),
                },
                ModelEvent::ToolCallArgumentsDelta {
                    index,
                    delta: "{}".into(),
                },
                ModelEvent::ToolCallEnd { index },
            ]
        );
    }
}

#[test]
fn invalid_or_duplicate_calls_reject_the_entire_batch() {
    let valid = json!({"type":"function_call","id":"fc_1","call_id":"first","name":"lookup","arguments":"{}"});
    let second = json!({"type":"function_call","id":"fc_2","call_id":"second","name":"lookup","arguments":"{}"});
    for (field, value) in [
        ("id", json!("fc_1")),
        ("call_id", json!("first")),
        ("call_id", json!(" ")),
        ("name", Value::Null),
        ("arguments", json!({})),
        ("arguments", json!("[\"private\"]")),
        ("arguments", json!("{\"private\":")),
        ("arguments", Value::Null),
    ] {
        let mut invalid = second.clone();
        invalid[field] = value;
        let snapshot = json!({"output":[valid,invalid]});
        assert_rejected(with_lookup().finish(&snapshot, false));
    }
}

#[test]
fn only_functions_declared_in_the_sent_request_can_be_delivered() {
    let snapshot = json!({"output":[{"type":"function_call","call_id":"private","name":"lookup","arguments":"{}"}]});
    for body in [
        json!({}),
        json!({"tools":[]}),
        json!({"tools":[{"type":"custom","name":"lookup"}]}),
        json!({"tools":[{"type":"function","name":"other"}]}),
    ] {
        assert_rejected(ResponseOutput::new(&body).finish(&snapshot, false));
    }
    let (_, reason) = with_lookup().finish(&snapshot, false).unwrap();
    assert_eq!(reason, FinishReason::ToolUse);
}

#[test]
fn nested_and_flattened_responses_must_keep_the_same_identity() {
    let mut output = ResponseOutput::default();
    let created = json!({"response":{"id":"first","status":"in_progress"}});
    output.check_envelope(&created, false).unwrap();
    output.check_envelope(&json!({"id":"item"}), false).unwrap();
    output.check_envelope(&json!({"id":"first"}), true).unwrap();
    assert_rejected(output.check_envelope(&json!({"id":"private"}), true));
    assert_rejected(output.check_envelope(&json!({"response":{"id":"private"}}), false));
}

#[test]
fn empty_content_parts_cannot_disappear_from_an_explicit_snapshot() {
    let mut output = ResponseOutput::default();
    let added = json!({"content_index":3,"part":{"type":"output_text","text":""}});
    output
        .observe("response.content_part.added", &added)
        .unwrap();
    let missing = json!({"output":[{"type":"message","content":[]}]});
    assert_rejected(output.finish(&missing, false));
}

#[test]
fn repeated_reasoning_replays_once_and_keeps_its_encrypted_content() {
    let mut output = ResponseOutput::default();
    let item = json!({"type":"reasoning","id":"rs_1","encrypted_content":"private","summary":[]});
    let done = json!({"output_index":0,"item":item});
    for _ in 0..2 {
        assert!(output
            .observe("response.output_item.done", &done)
            .unwrap()
            .is_empty());
    }
    let terminal = json!({"output":[{"type":"reasoning","id":"rs_1","summary":[]}]});
    let (events, reason) = output.finish(&terminal, false).unwrap();
    assert_eq!(reason, FinishReason::Stop);
    assert_eq!(
        events,
        [ModelEvent::ProviderReplayState(ProviderReplayState {
            provider_kind: "openai_responses".into(),
            value: json!({"items":[item]}),
        })]
    );
}

#[test]
fn text_and_item_identity_are_immutable_after_done() {
    for snapshot in [
        json!({"output_text":"visible-private"}),
        json!({"output":[{"type":"message","id":"private-other"}]}),
        json!({"output":[{"type":"reasoning","id":"msg"}]}),
        json!({"output":[{"type":"message","content":[{"type":"output_text","text":"private"}]}]}),
    ] {
        let mut output = ResponseOutput::default();
        let done = json!({"item_id":"msg","text":"visible"});
        output.observe("response.output_text.done", &done).unwrap();
        assert_rejected(output.finish(&snapshot, false));
    }
    let mut output = ResponseOutput::default();
    let delta = json!({"item_id":"msg","delta":"visible"});
    output
        .observe("response.output_text.delta", &delta)
        .unwrap();
    let changed = json!({"item_id":"msg","text":"private"});
    assert_rejected(output.observe("response.output_text.done", &changed));
}

#[test]
fn truncated_item_waits_for_the_terminal_and_never_completes_a_tool() {
    for incomplete in [false, true] {
        let mut output = ResponseOutput::default();
        let done = json!({"output_index":0,"item":{"type":"function_call","status":"incomplete"}});
        assert!(output
            .observe("response.output_item.done", &done)
            .unwrap()
            .is_empty());
        let result = output.finish(&json!({}), incomplete);
        if incomplete {
            assert_eq!(result.unwrap(), (Vec::new(), FinishReason::Length));
        } else {
            assert_rejected(result);
        }
    }
}

#[test]
fn accumulated_bytes_and_output_indices_are_bounded() {
    let mut output = ResponseOutput {
        bytes: MAX_BYTES - 2,
        ..Default::default()
    };
    let delta = json!({"output_index":0,"delta":"{}"});
    let kind = "response.function_call_arguments.delta";
    output.observe(kind, &delta).unwrap();
    assert_rejected(output.observe(kind, &delta));
    let mut output = ResponseOutput::default();
    let too_many = json!({"output_index":MAX_ITEMS,"delta":"private"});
    assert_rejected(output.observe("response.output_text.delta", &too_many));
}
