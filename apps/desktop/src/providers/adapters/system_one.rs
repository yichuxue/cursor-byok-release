//! `OpenRouter` Decisions (`/api/alpha/decisions`) and `TypeSafe` System One
//! (`/api/v1/systemone`) request builder and response parser.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::{Error, Result, model::Usage};

/// Structured decision request evaluated in a single forward pass.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DecisionRequest {
    pub state: Value,
    pub questions: BTreeMap<String, DecisionQuestion>,
}

/// Optional truth/falsity definitions for a binary `noul` question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NoulCriteria {
    pub when_true: String,
    pub when_false: String,
}

/// Typed question primitive supported by System One / Decisions models.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DecisionQuestion {
    Noul {
        instructions: String,
        criteria: Option<NoulCriteria>,
    },
    Choice {
        instructions: String,
        criteria: BTreeMap<String, String>,
    },
}

/// Calibrated decision answer returned for one question key.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DecisionAnswer {
    Noul {
        probability: f64,
    },
    Choice {
        selected: String,
        probabilities: BTreeMap<String, f64>,
        confidence: Option<f64>,
    },
}

/// Parsed response from `/api/v1/systemone` or `/api/alpha/decisions`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DecisionResponse {
    pub answers: BTreeMap<String, DecisionAnswer>,
    pub usage: Option<Usage>,
}

/// Prepends per-model custom system instructions onto every question.
pub(crate) fn prepend_instructions(request: &mut DecisionRequest, prefix: &str) {
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return;
    }
    for question in request.questions.values_mut() {
        let instructions = match question {
            DecisionQuestion::Noul { instructions, .. }
            | DecisionQuestion::Choice { instructions, .. } => instructions,
        };
        let existing = instructions.trim();
        *instructions = if existing.is_empty() {
            trimmed.to_owned()
        } else {
            format!("{trimmed}\n\n{existing}")
        };
    }
}

/// Serializes a System One / Decisions API JSON request body.
pub(crate) fn build_body(model_name: &str, request: &DecisionRequest) -> Value {
    let mut questions = Map::new();
    for (key, question) in &request.questions {
        let encoded = match question {
            DecisionQuestion::Noul {
                instructions,
                criteria,
            } => {
                let mut obj = Map::new();
                obj.insert("type".into(), Value::String("noul".into()));
                obj.insert("instructions".into(), Value::String(instructions.clone()));
                if let Some(criteria) = criteria {
                    obj.insert(
                        "criteria".into(),
                        json!({
                            "true": criteria.when_true,
                            "false": criteria.when_false,
                        }),
                    );
                }
                Value::Object(obj)
            }
            DecisionQuestion::Choice {
                instructions,
                criteria,
            } => json!({
                "type": "choice",
                "instructions": instructions,
                "criteria": criteria,
            }),
        };
        questions.insert(key.clone(), encoded);
    }

    json!({
        "model": model_name,
        "state": request.state,
        "questions": Value::Object(questions),
    })
}

/// Minimal 1-question `noul` body used by model connection tests.
pub(crate) fn probe_body(model_name: &str) -> Value {
    let mut questions = BTreeMap::new();
    questions.insert(
        "ok".to_owned(),
        DecisionQuestion::Noul {
            instructions: "Does the state say ok?".to_owned(),
            criteria: Some(NoulCriteria {
                when_true: "The state says ok.".to_owned(),
                when_false: "The state does not say ok.".to_owned(),
            }),
        },
    );
    build_body(
        model_name,
        &DecisionRequest {
            state: Value::String("ok".to_owned()),
            questions,
        },
    )
}

/// Parses a System One / `OpenRouter` Decisions / Perplexity Decider JSON payload.
pub(crate) fn parse_response(bytes: &[u8]) -> Result<DecisionResponse> {
    let root: Value = serde_json::from_slice(bytes)
        .map_err(|error| Error::Protocol(format!("invalid System One JSON response: {error}")))?;
    let Some(object) = root.as_object() else {
        return Err(Error::Protocol(
            "System One response JSON must be an object".into(),
        ));
    };

    if let Some(error) = object.get("error").filter(|value| !value.is_null()) {
        return Err(Error::Provider(extract_error_message(error)));
    }

    let Some(answers_value) = object.get("answers").or_else(|| object.get("results")) else {
        return Err(Error::Protocol(
            "System One response is missing 'answers'".into(),
        ));
    };
    let Some(answers_obj) = answers_value.as_object() else {
        return Err(Error::Protocol(
            "System One response 'answers' must be an object".into(),
        ));
    };

    let mut answers = BTreeMap::new();
    for (key, value) in answers_obj {
        if let Some(parsed) = parse_answer(value)? {
            answers.insert(key.clone(), parsed);
        }
    }

    let usage = object.get("usage").and_then(parse_usage);
    Ok(DecisionResponse { answers, usage })
}

/// Validates a model-test response by requiring at least one parsed answer.
pub(crate) fn validate_probe_response(bytes: &[u8]) -> std::result::Result<(), String> {
    let parsed = parse_response(bytes).map_err(|error| error.to_string())?;
    if parsed.answers.is_empty() {
        return Err("System One response contained no recognized answers".into());
    }
    Ok(())
}

fn extract_error_message(error: &Value) -> String {
    if let Some(text) = error.as_str().map(str::trim).filter(|t| !t.is_empty()) {
        return text.to_owned();
    }
    for path in ["/message", "/msg", "/detail"] {
        if let Some(text) = error
            .pointer(path)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            return text.to_owned();
        }
    }
    error.to_string()
}

fn parse_answer(value: &Value) -> Result<Option<DecisionAnswer>> {
    let Some(obj) = value.as_object() else {
        return Err(Error::Protocol(
            "System One answer entry must be an object".into(),
        ));
    };
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);

    let has_choice_fields = obj.contains_key("choice")
        || obj.contains_key("selected")
        || obj.contains_key("prediction")
        || obj.contains_key("probabilities");
    let has_noul_fields = obj.get("noul").and_then(Value::as_f64).is_some()
        || obj.get("probability").and_then(Value::as_f64).is_some()
        || obj
            .get("probability_true")
            .and_then(Value::as_f64)
            .is_some();

    match kind.as_deref() {
        Some("noul") => parse_noul_answer(obj).map(Some),
        Some("choice") => parse_choice_answer(obj).map(Some),
        None if has_choice_fields => parse_choice_answer(obj).map(Some),
        None if has_noul_fields => parse_noul_answer(obj).map(Some),
        Some(_) | None => Ok(None),
    }
}

fn parse_noul_answer(obj: &Map<String, Value>) -> Result<DecisionAnswer> {
    let raw = ["noul", "probability", "probability_true"]
        .into_iter()
        .find_map(|key| obj.get(key).and_then(Value::as_f64))
        .ok_or_else(|| Error::Protocol("System One noul answer is missing probability".into()))?;
    let probability = validate_probability(raw, "noul")?;
    Ok(DecisionAnswer::Noul { probability })
}

fn parse_choice_answer(obj: &Map<String, Value>) -> Result<DecisionAnswer> {
    let probabilities = match obj.get("probabilities") {
        Some(value) if !value.is_null() => parse_probabilities(value)?,
        _ => BTreeMap::new(),
    };
    let selected = ["choice", "selected", "prediction"]
        .into_iter()
        .find_map(|key| trimmed_string(obj.get(key)))
        .or_else(|| best_probability_key(&probabilities))
        .ok_or_else(|| {
            Error::Protocol("System One choice answer is missing selected label".into())
        })?;
    let confidence = obj
        .get("confidence")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite());
    Ok(DecisionAnswer::Choice {
        selected,
        probabilities,
        confidence,
    })
}

fn parse_probabilities(value: &Value) -> Result<BTreeMap<String, f64>> {
    let mut out = BTreeMap::new();
    match value {
        Value::Object(map) => {
            for (key, prob) in map {
                let label = key.trim();
                if label.is_empty() {
                    continue;
                }
                if let Some(raw) = prob.as_f64() {
                    out.insert(label.to_owned(), validate_probability(raw, label)?);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let label = ["key", "value", "option", "label"]
                    .into_iter()
                    .find_map(|field| trimmed_string(obj.get(field)));
                let prob = obj.get("probability").and_then(Value::as_f64);
                if let (Some(label), Some(raw)) = (label, prob) {
                    out.insert(label.clone(), validate_probability(raw, &label)?);
                }
            }
        }
        _ => {
            return Err(Error::Protocol(
                "System One choice 'probabilities' must be an object or array".into(),
            ));
        }
    }
    Ok(out)
}

fn validate_probability(raw: f64, label: &str) -> Result<f64> {
    if !raw.is_finite() || !(-1e-6..=1.0 + 1e-6).contains(&raw) {
        return Err(Error::Protocol(format!(
            "System One probability for '{label}' out of range: {raw}"
        )));
    }
    Ok(raw.clamp(0.0, 1.0))
}

fn best_probability_key(probabilities: &BTreeMap<String, f64>) -> Option<String> {
    probabilities
        .iter()
        .max_by(|left, right| left.1.total_cmp(right.1))
        .map(|(key, _)| key.clone())
}

fn trimmed_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn parse_usage(value: &Value) -> Option<Usage> {
    let obj = value.as_object()?;
    let explicit_input = obj
        .get("prompt_tokens")
        .or_else(|| obj.get("input_tokens"))
        .and_then(Value::as_u64);
    let explicit_output = obj
        .get("completion_tokens")
        .or_else(|| obj.get("output_tokens"))
        .and_then(Value::as_u64);
    let total_tokens = obj.get("total_tokens").and_then(Value::as_u64);

    let output_tokens = explicit_output.or_else(|| explicit_input.map(|_| 0));
    let input_tokens = explicit_input
        .or_else(|| total_tokens.map(|total| total.saturating_sub(output_tokens.unwrap_or(0))));
    let total_tokens = total_tokens.or_else(|| {
        input_tokens
            .zip(output_tokens)
            .map(|(i, o)| i.saturating_add(o))
    });
    let cache_read = value
        .pointer("/prompt_tokens_details/cached_tokens")
        .or_else(|| obj.get("cache_read_tokens"))
        .and_then(Value::as_u64);
    let cache_write = obj.get("cache_write_tokens").and_then(Value::as_u64);

    if input_tokens.is_none()
        && output_tokens.is_none()
        && total_tokens.is_none()
        && cache_read.is_none()
        && cache_write.is_none()
    {
        return None;
    }

    Some(
        Usage::new(input_tokens, output_tokens, total_tokens)
            .with_cache_read(cache_read)
            .with_cache_write(cache_write),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_choice_and_noul_bodies_and_prepends_instructions() {
        let mut questions = BTreeMap::new();
        questions.insert(
            "safe".to_owned(),
            DecisionQuestion::Noul {
                instructions: "Is it safe?".to_owned(),
                criteria: Some(NoulCriteria {
                    when_true: "Safe".to_owned(),
                    when_false: "Unsafe".to_owned(),
                }),
            },
        );
        questions.insert(
            "verdict".to_owned(),
            DecisionQuestion::Choice {
                instructions: "Pick allow or block.".to_owned(),
                criteria: BTreeMap::from([
                    ("allow".to_owned(), "Safe to run".to_owned()),
                    ("block".to_owned(), "Needs approval".to_owned()),
                ]),
            },
        );
        let mut request = DecisionRequest {
            state: json!({ "command": "git status" }),
            questions,
        };
        prepend_instructions(&mut request, "Strict mode");

        let body = build_body("typesafe/jev-1.14", &request);
        assert_eq!(body["model"], "typesafe/jev-1.14");
        assert_eq!(body["state"]["command"], "git status");
        assert_eq!(body["questions"]["safe"]["type"], "noul");
        assert_eq!(
            body["questions"]["safe"]["instructions"],
            "Strict mode\n\nIs it safe?"
        );
        assert_eq!(body["questions"]["safe"]["criteria"]["true"], "Safe");
        assert_eq!(body["questions"]["safe"]["criteria"]["false"], "Unsafe");
        assert_eq!(body["questions"]["verdict"]["type"], "choice");
        assert_eq!(
            body["questions"]["verdict"]["instructions"],
            "Strict mode\n\nPick allow or block."
        );
        assert_eq!(
            body["questions"]["verdict"]["criteria"]["allow"],
            "Safe to run"
        );
    }

    #[test]
    fn parses_system_one_map_probabilities_noul_and_input_tokens() {
        let payload = br#"{
            "model": "typesafe/jev-1.14",
            "answers": {
                "safe": { "type": "noul", "noul": 0.96 },
                "verdict": {
                    "type": "choice",
                    "choice": "allow",
                    "probabilities": { "allow": 0.94, "block": 0.06 },
                    "confidence": 0.91
                }
            },
            "usage": { "input_tokens": 118, "output_tokens": 0 }
        }"#;
        let parsed = parse_response(payload).unwrap();
        assert_eq!(
            parsed.answers.get("safe"),
            Some(&DecisionAnswer::Noul { probability: 0.96 })
        );
        assert_eq!(
            parsed.answers.get("verdict"),
            Some(&DecisionAnswer::Choice {
                selected: "allow".to_owned(),
                probabilities: BTreeMap::from([
                    ("allow".to_owned(), 0.94),
                    ("block".to_owned(), 0.06),
                ]),
                confidence: Some(0.91),
            })
        );
        assert_eq!(
            parsed.usage,
            Some(Usage::new(Some(118), Some(0), Some(118)))
        );
    }

    #[test]
    fn parses_openrouter_decisions_array_probabilities_and_prompt_tokens() {
        let payload = br#"{
            "id": "dec_123",
            "model": "perplexity/pplx-decider-flash-v1.3:free",
            "answers": {
                "safe": { "type": "noul", "probability": 0.12 },
                "verdict": {
                    "type": "choice",
                    "choice": "block",
                    "probabilities": [
                        { "key": "allow", "probability": 0.08 },
                        { "value": "block", "probability": 0.92 }
                    ],
                    "confidence": 0.89
                }
            },
            "usage": { "prompt_tokens": 240, "completion_tokens": 0, "total_tokens": 240 }
        }"#;
        let parsed = parse_response(payload).unwrap();
        assert_eq!(
            parsed.answers.get("safe"),
            Some(&DecisionAnswer::Noul { probability: 0.12 })
        );
        assert_eq!(
            parsed.answers.get("verdict"),
            Some(&DecisionAnswer::Choice {
                selected: "block".to_owned(),
                probabilities: BTreeMap::from([
                    ("allow".to_owned(), 0.08),
                    ("block".to_owned(), 0.92),
                ]),
                confidence: Some(0.89),
            })
        );
        assert_eq!(
            parsed.usage,
            Some(Usage::new(Some(240), Some(0), Some(240)))
        );
    }

    #[test]
    fn parses_perplexity_direct_results_shape() {
        let payload = br#"{
            "id": "decider-resp-1",
            "model": "pplx-decider-flash-v1.3",
            "results": {
                "safe": { "probability_true": 0.85 },
                "verdict": {
                    "probabilities": { "allow": 0.88, "block": 0.12 },
                    "prediction": "allow"
                }
            },
            "usage": { "prompt_tokens": 42, "completion_tokens": 0 }
        }"#;
        let parsed = parse_response(payload).unwrap();
        assert_eq!(
            parsed.answers.get("safe"),
            Some(&DecisionAnswer::Noul { probability: 0.85 })
        );
        assert_eq!(
            parsed.answers.get("verdict"),
            Some(&DecisionAnswer::Choice {
                selected: "allow".to_owned(),
                probabilities: BTreeMap::from([
                    ("allow".to_owned(), 0.88),
                    ("block".to_owned(), 0.12),
                ]),
                confidence: None,
            })
        );
        assert_eq!(parsed.usage, Some(Usage::new(Some(42), Some(0), Some(42))));
    }

    #[test]
    fn rejects_top_level_error_and_malformed_json() {
        let err = parse_response(br#"{"error":{"message":"rate limit exceeded"}}"#).unwrap_err();
        assert!(matches!(err, Error::Provider(msg) if msg.contains("rate limit exceeded")));

        let err = parse_response(b"not-json").unwrap_err();
        assert!(matches!(err, Error::Protocol(_)));
    }

    #[test]
    fn aligns_object_and_array_probability_labels_and_choice_precedence() {
        let expected = DecisionAnswer::Choice {
            selected: "allow".to_owned(),
            probabilities: BTreeMap::from([("allow".to_owned(), 0.7), ("block".to_owned(), 0.3)]),
            confidence: None,
        };
        for payload in [
            br#"{"answers":{"verdict":{"type":"choice","choice":"   ","probabilities":{"":0.99,"   ":0.95," allow ":0.7," block ":0.3}}}}"#.as_slice(),
            br#"{"answers":{"verdict":{"type":"choice","probabilities":[{"key":"","probability":0.99},{"label":"   ","probability":0.95},{"key":" allow ","probability":0.7},{"value":" block ","probability":0.3}]}}}"#.as_slice(),
        ] {
            let parsed = parse_response(payload).unwrap();
            assert_eq!(parsed.answers.get("verdict"), Some(&expected));
        }

        let explicit = parse_response(
            br#"{"answers":{"verdict":{"type":"choice","choice":" block ","probabilities":{"":0.99," allow ":0.8}},"empty":{"type":"choice","choice":" allow ","probabilities":{"   ":0.9}}}}"#,
        )
        .unwrap();
        assert_eq!(
            explicit.answers.get("verdict"),
            Some(&DecisionAnswer::Choice {
                selected: "block".to_owned(),
                probabilities: BTreeMap::from([("allow".to_owned(), 0.8)]),
                confidence: None,
            })
        );
        assert_eq!(
            explicit.answers.get("empty"),
            Some(&DecisionAnswer::Choice {
                selected: "allow".to_owned(),
                probabilities: BTreeMap::new(),
                confidence: None,
            })
        );
    }

    #[test]
    fn rejects_blank_only_choice_probabilities_and_out_of_range_values() {
        for payload in [
            br#"{"answers":{"verdict":{"type":"choice","probabilities":{"":0.9,"   ":0.1}}}}"#.as_slice(),
            br#"{"answers":{"verdict":{"type":"choice","probabilities":[{"key":"","probability":0.9},{"label":"   ","probability":0.1}]}}}"#.as_slice(),
        ] {
            let err = parse_response(payload).unwrap_err();
            assert!(
                matches!(&err, Error::Protocol(msg) if msg.contains("missing selected label")),
                "{err:?}"
            );
        }

        for (payload, expected_msg) in [
            (
                br#"{"answers":{"verdict":{"type":"choice","choice":"block","probabilities":{" allow ":1.5}}}}"#.as_slice(),
                "for 'allow' out of range",
            ),
            (
                br#"{"answers":{"verdict":{"type":"choice","probabilities":[{"key":" block ","probability":-0.1}]}}}"#.as_slice(),
                "for 'block' out of range",
            ),
        ] {
            let err = parse_response(payload).unwrap_err();
            assert!(
                matches!(&err, Error::Protocol(msg) if msg.contains(expected_msg)),
                "{err:?}"
            );
        }
    }
}
