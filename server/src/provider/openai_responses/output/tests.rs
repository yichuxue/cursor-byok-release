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

#[test]
fn reasoning_content_parts_do_not_conflict_with_message_output_parts() {
    let mut output = ResponseOutput::default();
    let reasoning_item = json!({
        "type": "reasoning",
        "id": "rs_1",
        "status": "completed",
        "summary": [],
        "content": [{"type": "reasoning_text", "text": "Simple."}],
        "encrypted_content": null
    });
    let message_item = json!({
        "type": "message",
        "id": "msg_1",
        "role": "assistant",
        "status": "completed",
        "content": [{"type": "output_text", "text": "OK", "annotations": []}]
    });
    let mut emitted = Vec::new();
    for (kind, event) in [
        (
            "response.output_item.added",
            json!({"output_index":0,"item":{"type":"reasoning","id":"rs_1","status":"in_progress","content":[],"summary":[]}}),
        ),
        (
            "response.content_part.added",
            json!({"output_index":0,"content_index":0,"item_id":"rs_1","part":{"type":"reasoning_text","text":""}}),
        ),
        (
            "response.reasoning_text.delta",
            json!({"output_index":0,"content_index":0,"item_id":"rs_1","delta":"Simple."}),
        ),
        (
            "response.reasoning_text.done",
            json!({"output_index":0,"content_index":0,"item_id":"rs_1","text":"Simple."}),
        ),
        (
            "response.content_part.done",
            json!({"output_index":0,"content_index":0,"item_id":"rs_1","part":{"type":"reasoning_text","text":"Simple."}}),
        ),
        (
            "response.output_item.done",
            json!({"output_index":0,"item":reasoning_item}),
        ),
        (
            "response.output_item.added",
            json!({"output_index":1,"item":{"type":"message","id":"msg_1","role":"assistant","status":"in_progress","content":[]}}),
        ),
        (
            "response.content_part.added",
            json!({"output_index":1,"content_index":0,"item_id":"msg_1","part":{"type":"output_text","text":"","annotations":[]}}),
        ),
        (
            "response.output_text.delta",
            json!({"output_index":1,"content_index":0,"item_id":"msg_1","delta":"OK"}),
        ),
        (
            "response.output_text.done",
            json!({"output_index":1,"content_index":0,"item_id":"msg_1","text":"OK"}),
        ),
        (
            "response.content_part.done",
            json!({"output_index":1,"content_index":0,"item_id":"msg_1","part":{"type":"output_text","text":"OK","annotations":[]}}),
        ),
        (
            "response.output_item.done",
            json!({"output_index":1,"item":message_item}),
        ),
    ] {
        emitted.extend(output.observe(kind, &event).unwrap());
    }
    let (tail, reason) = output
        .finish(&json!({"output":[reasoning_item, message_item]}), false)
        .unwrap();
    emitted.extend(tail);
    assert_eq!(reason, FinishReason::Stop);
    assert_eq!(
        &emitted[..6],
        &[
            ModelEvent::ThinkingStart,
            ModelEvent::ThinkingDelta("Simple.".into()),
            ModelEvent::ThinkingEnd,
            ModelEvent::TextStart,
            ModelEvent::TextDelta("OK".into()),
            ModelEvent::TextEnd,
        ]
    );

    // A reasoning_text content part on an already-identified message item is still rejected.
    let mut mismatch = ResponseOutput::default();
    mismatch
        .observe(
            "response.output_item.added",
            &json!({"output_index":0,"item":{"type":"message","id":"msg_1","content":[]}}),
        )
        .unwrap();
    assert_rejected(mismatch.observe(
        "response.content_part.added",
        &json!({"output_index":0,"content_index":0,"item_id":"msg_1","part":{"type":"reasoning_text","text":""}}),
    ));
}

#[test]
fn terminal_snapshot_tolerates_relay_regenerated_item_ids_and_canonical_reasoning_summary() {
    let mut output = with_lookup();
    let mut emitted = Vec::new();
    for (kind, event) in [
        (
            "response.output_item.added",
            json!({"output_index":0,"item":{"type":"reasoning","id":"item_stream_rs","status":"in_progress","summary":[]}}),
        ),
        (
            "response.reasoning_summary_text.delta",
            json!({"output_index":0,"summary_index":0,"item_id":"item_stream_rs","delta":"Need OK."}),
        ),
        (
            "response.reasoning_summary_text.done",
            json!({"output_index":0,"summary_index":0,"item_id":"item_stream_rs","text":"Need OK."}),
        ),
        (
            "response.output_item.done",
            json!({"output_index":0,"item":{"type":"reasoning","id":"item_stream_rs","status":"completed","summary":[{"text":"Need OK."}]}}),
        ),
        (
            "response.output_item.added",
            json!({"output_index":1,"item":{"type":"message","id":"item_stream_msg","role":"assistant","status":"in_progress","content":[{"type":"output_text","text":"","annotations":[],"logprobs":[]}]}}),
        ),
        (
            "response.content_part.added",
            json!({"output_index":1,"content_index":0,"item_id":"item_stream_msg","part":{"type":"output_text","text":"","annotations":[],"logprobs":[]}}),
        ),
        (
            "response.output_text.delta",
            json!({"output_index":1,"content_index":0,"item_id":"item_stream_msg","delta":"OK"}),
        ),
        (
            "response.output_text.done",
            json!({"output_index":1,"content_index":0,"item_id":"item_stream_msg","text":"OK"}),
        ),
        (
            "response.output_item.done",
            json!({"output_index":1,"item":{"type":"message","id":"item_stream_msg","role":"assistant","status":"completed","content":[{"type":"output_text","text":"OK","annotations":[],"logprobs":[]}]}}),
        ),
        (
            "response.output_item.added",
            json!({"output_index":2,"item":{"type":"function_call","id":"item_stream_fc","call_id":"call_1","name":"lookup","arguments":""}}),
        ),
        (
            "response.function_call_arguments.delta",
            json!({"output_index":2,"item_id":"item_stream_fc","delta":"{}"}),
        ),
        (
            "response.output_item.done",
            json!({"output_index":2,"item":{"type":"function_call","id":"item_stream_fc","call_id":"call_1","name":"lookup","arguments":"{}","status":"completed"}}),
        ),
    ] {
        emitted.extend(output.observe(kind, &event).unwrap());
    }

    // Relay finalizes response.completed with freshly generated synthetic item_* IDs
    // and canonical {"type":"summary_text","text":...} summary packaging.
    let completed = json!({
        "id": "chatcmpl-relay-1",
        "status": "completed",
        "output": [
            {"type":"reasoning","id":"item_final_rs","status":"completed","summary":[{"type":"summary_text","text":"Need OK."}]},
            {"type":"message","id":"item_final_msg","role":"assistant","status":"completed","content":[{"type":"output_text","text":"OK"}]},
            {"type":"function_call","id":"item_final_fc","call_id":"call_1","name":"lookup","arguments":"{}","status":"completed"}
        ]
    });
    let (tail, reason) = output.finish(&completed, false).unwrap();
    emitted.extend(tail);
    assert_eq!(reason, FinishReason::ToolUse);
    assert_eq!(
        &emitted[..6],
        &[
            ModelEvent::ThinkingStart,
            ModelEvent::ThinkingDelta("Need OK.".into()),
            ModelEvent::ThinkingEnd,
            ModelEvent::TextStart,
            ModelEvent::TextDelta("OK".into()),
            ModelEvent::TextEnd,
        ]
    );
    assert!(matches!(
        emitted.last(),
        Some(ModelEvent::ProviderReplayState(state))
            if state.value == json!({"items":[{"type":"reasoning","id":"item_stream_rs","summary":[{"type":"summary_text","text":"Need OK."}]}]})
    ));

    // Security invariants remain enforced even after output_item.done:
    // 1) Duplicate item IDs across items in response.completed are rejected.
    let mut dup = ResponseOutput::default();
    dup.observe(
        "response.output_item.done",
        &json!({"output_index":0,"item":{"type":"reasoning","id":"rs_a","status":"completed","summary":[]}}),
    )
    .unwrap();
    dup.observe(
        "response.output_item.done",
        &json!({"output_index":1,"item":{"type":"message","id":"msg_a","status":"completed","content":[{"type":"output_text","text":"OK"}]}}),
    )
    .unwrap();
    assert_rejected(dup.finish(
        &json!({"output":[
            {"type":"reasoning","id":"same_id","status":"completed","summary":[]},
            {"type":"message","id":"same_id","status":"completed","content":[{"type":"output_text","text":"OK"}]}
        ]}),
        false,
    ));

    // 2) Conflicting reasoning summary text or conflicting message text is still rejected.
    let mut bad_summary = ResponseOutput::default();
    bad_summary
        .observe(
            "response.output_item.done",
            &json!({"output_index":0,"item":{"type":"reasoning","id":"rs_a","status":"completed","summary":[{"text":"Need OK."}]}}),
        )
        .unwrap();
    assert_rejected(bad_summary.finish(
        &json!({"output":[{"type":"reasoning","id":"rs_b","status":"completed","summary":[{"type":"summary_text","text":"private"}]}]}),
        false,
    ));

    let mut bad_text = ResponseOutput::default();
    bad_text
        .observe(
            "response.output_item.done",
            &json!({"output_index":0,"item":{"type":"message","id":"msg_a","status":"completed","content":[{"type":"output_text","text":"OK"}]}}),
        )
        .unwrap();
    assert_rejected(bad_text.finish(
        &json!({"output":[{"type":"message","id":"msg_b","status":"completed","content":[{"type":"output_text","text":"private"}]}]}),
        false,
    ));
}
