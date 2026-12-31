//! Protocol conversion and usage regression tests driven by agentgateway LLM fixtures.
//!
//! Source and license: `tests/fixtures/README.md`.

mod support;

use std::collections::BTreeMap;

use pvisor_gateway::conversion::{
    ProtocolBridge, StreamTranslator, translate_request_for_bridge, translate_response_for_bridge,
};
use pvisor_gateway::llm::{LlmContentPart, LlmRequest, LlmRole};
use pvisor_gateway::protocol::ProtocolKind;
use pvisor_gateway::understanding::understand_request;
use pvisor_gateway::usage::{extract_usage_from_response, extract_usage_from_sse};
use serde_json::Value;
use support::ag_fixtures::{
    COMPLETIONS_TO_GEMINI, COMPLETIONS_TO_MESSAGES, GEMINI_TO_COMPLETIONS, MESSAGES_TO_COMPLETIONS,
    RESPONSES_TO_COMPLETIONS, ag_snap_request, ag_snap_response, assert_json_eq,
    assert_messages_response_eq, client_model_from_completions_fixture, completions_messages_snap,
    fixture_exists, for_each_existing, for_each_existing_case, load_json_fixture,
    messages_completions_snap, parse_ag_sse_snap, parse_sse_events, read_fixture,
    read_fixture_bytes, sse_event_names, translate_openai_sse_fixture,
    upstream_model_from_messages_fixture,
};

// --- conversion: messages ↔ completions ---

#[test]
fn ag_messages_request_matches_completions_snap() {
    let report = for_each_existing_case(
        MESSAGES_TO_COMPLETIONS,
        "requests/messages/",
        ".completions.snap",
        |case| {
            let snap_path = messages_completions_snap(case);
            let body = read_fixture_bytes(&format!("requests/messages/{case}.json"));
            let upstream = upstream_model_from_messages_fixture(case);
            let parsed = understand_request(ProtocolKind::Messages, &body).unwrap();
            let out = translate_request_for_bridge(
                ProtocolBridge::MessagesToCompletions,
                &parsed,
                &upstream,
                None,
            )
            .unwrap();
            let actual: Value = serde_json::from_slice(&out).unwrap();
            let expected = ag_snap_request(&snap_path);
            assert_json_eq(&actual, &expected, case);
        },
    );
    report.assert_min_ran(3, "messages→completions snap");
}

#[test]
fn ag_messages_tool_history_survives_without_tool_declarations() {
    let body = read_fixture_bytes("requests/messages/tool_history_without_tools.json");
    let parsed = understand_request(ProtocolKind::Messages, &body).unwrap();
    let out = translate_request_for_bridge(
        ProtocolBridge::MessagesToCompletions,
        &parsed,
        "upstream-model",
        None,
    )
    .unwrap();
    let value: Value = serde_json::from_slice(&out).unwrap();
    assert!(value.get("tools").is_none());
    assert_eq!(value["messages"][0]["role"], "assistant");
    assert_eq!(value["messages"][0]["tool_calls"][0]["id"], "call_1");
    assert_eq!(
        value["messages"][0]["tool_calls"][0]["function"]["name"],
        "get_weather"
    );
    assert_eq!(value["messages"][1]["role"], "tool");
    assert_eq!(value["messages"][1]["tool_call_id"], "call_1");
}

#[test]
fn ag_completions_response_matches_messages_snap() {
    let report = for_each_existing_case(
        COMPLETIONS_TO_MESSAGES,
        "response/completions/",
        ".completions-messages.snap",
        |case| {
            let snap_path = completions_messages_snap(case);
            let body = read_fixture_bytes(&format!("response/completions/{case}.json"));
            let client_model = client_model_from_completions_fixture(case);
            let out = translate_response_for_bridge(
                ProtocolBridge::MessagesToCompletions,
                &body,
                ProtocolKind::Messages,
                &client_model,
            )
            .unwrap()
            .body;
            let actual: Value = serde_json::from_slice(&out).unwrap();
            let mut expected = ag_snap_response(&snap_path);
            // Reasoning is rendered before the text response. Compare every
            // golden field and the additional thinking block, including order.
            if case == "openrouter_reasoning" {
                expected["content"].as_array_mut().unwrap().insert(
                    0,
                    serde_json::json!({
                        "type":"thinking",
                        "thinking":"Okay, the user wants me to write a story"
                    }),
                );
            }
            assert_messages_response_eq(&actual, &expected, case);
        },
    );
    report.assert_min_ran(5, "completions→messages snap");
}

// --- conversion: responses → completions ---

#[test]
fn ag_responses_request_to_completions() {
    let report = for_each_existing_case(
        RESPONSES_TO_COMPLETIONS,
        "requests/responses/",
        ".json",
        |case| {
            let body = read_fixture_bytes(&format!("requests/responses/{case}.json"));
            let parsed = understand_request(ProtocolKind::Responses, &body).unwrap();
            let out = translate_request_for_bridge(
                ProtocolBridge::ResponsesToCompletions,
                &parsed,
                "upstream-model",
                None,
            )
            .unwrap();
            let v: Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(v["model"], "upstream-model", "{case}");
            assert!(
                v.get("messages")
                    .and_then(|m| m.as_array())
                    .is_some_and(|a| !a.is_empty()),
                "{case}: expected non-empty messages"
            );
        },
    );
    report.assert_min_ran(5, "responses→completions");
}

// --- conversion: chat completions ↔ Gemini native ---

#[test]
fn ag_completions_request_matches_gemini_native_goldens() {
    let report = for_each_existing_case(
        COMPLETIONS_TO_GEMINI,
        "requests/completions/",
        ".vertex-gemini.snap",
        |case| {
            let body = read_fixture_bytes(&format!("requests/completions/{case}.json"));
            let parsed = understand_request(ProtocolKind::ChatCompletions, &body).unwrap();
            let model = parsed.request.model.as_deref().unwrap_or("gemini-2.5-pro");
            let out = translate_request_for_bridge(
                ProtocolBridge::CompletionsToGemini,
                &parsed,
                model,
                None,
            )
            .unwrap();
            let actual: Value = serde_json::from_slice(&out).unwrap();
            let expected =
                ag_snap_request(&format!("requests/completions/{case}.vertex-gemini.snap"));
            assert_json_eq(&actual, &expected, case);
        },
    );
    report.assert_min_ran(10, "completions→Gemini native snap");
}

#[test]
fn ag_gemini_native_response_matches_completions_goldens() {
    let report = for_each_existing_case(
        GEMINI_TO_COMPLETIONS,
        "response/vertex-gemini/",
        ".vertex-gemini-completions.snap",
        |case| {
            let body = read_fixture_bytes(&format!("response/vertex-gemini/{case}.json"));
            let out = translate_response_for_bridge(
                ProtocolBridge::CompletionsToGemini,
                &body,
                ProtocolKind::ChatCompletions,
                "gemini-2.5-pro",
            )
            .unwrap()
            .body;
            let mut actual: Value = serde_json::from_slice(&out).unwrap();
            actual["id"] = serde_json::json!("[id]");
            actual["created"] = serde_json::json!("[date]");
            let expected = ag_snap_response(&format!(
                "response/vertex-gemini/{case}.vertex-gemini-completions.snap"
            ));
            assert_json_eq(&actual, &expected, case);
        },
    );
    report.assert_min_ran(4, "Gemini native→completions snap");
}

#[test]
fn ag_gemini_native_stream_matches_completions_golden() {
    let input = read_fixture("response/vertex-gemini/stream_tool.json");
    let mut translator = StreamTranslator::new(
        ProtocolBridge::CompletionsToGemini,
        ProtocolKind::ChatCompletions,
        "gemini-2.5-pro",
    )
    .unwrap();
    let mut actual = Vec::new();
    for chunk in input.as_bytes().chunks(37) {
        actual.extend_from_slice(&translator.push_chunk(chunk).unwrap());
    }
    actual.extend_from_slice(&translator.finish_stream().unwrap());
    let actual = String::from_utf8(actual).unwrap();

    let expected = parse_ag_sse_snap(
        "response/vertex-gemini/stream_tool.vertex-gemini-completions-streaming.snap",
    );
    assert_eq!(fold_chat_sse(&actual), fold_chat_sse(&expected));
    assert_eq!(translator.metrics().usage.input_tokens, 15);
    assert_eq!(translator.metrics().usage.output_tokens, 12);
}

#[test]
fn gemini_native_stream_composes_with_messages_and_responses_bridges() {
    let input = read_fixture("response/vertex-gemini/stream_tool.json");

    let mut messages = StreamTranslator::new(
        ProtocolBridge::MessagesToGemini,
        ProtocolKind::Messages,
        "claude-gemini-client",
    )
    .unwrap();
    let mut messages_sse = messages.push_chunk(input.as_bytes()).unwrap().to_vec();
    messages_sse.extend_from_slice(&messages.finish_stream().unwrap());
    let messages_sse = String::from_utf8(messages_sse).unwrap();
    let message_events = sse_event_names(&messages_sse);
    assert!(message_events.contains(&"message_start"));
    assert!(message_events.contains(&"content_block_start"));
    assert!(message_events.contains(&"message_stop"));

    let mut responses = StreamTranslator::new(
        ProtocolBridge::ResponsesToGemini,
        ProtocolKind::Responses,
        "responses-gemini-client",
    )
    .unwrap();
    let mut responses_sse = responses.push_chunk(input.as_bytes()).unwrap().to_vec();
    responses_sse.extend_from_slice(&responses.finish_stream().unwrap());
    let responses_sse = String::from_utf8(responses_sse).unwrap();
    let response_events = sse_event_names(&responses_sse);
    assert!(response_events.contains(&"response.created"));
    assert!(response_events.contains(&"response.output_item.added"));
    assert!(response_events.contains(&"response.completed"));
}

// --- streaming translation ---

#[test]
fn ag_completions_stream_translates_to_messages_sse() {
    let path = "response/completions/stream.json";
    if !fixture_exists(path) {
        panic!("missing required fixture {path}");
    }
    let client_model = "claude-test";
    let mut translator = StreamTranslator::new(
        ProtocolBridge::MessagesToCompletions,
        ProtocolKind::Messages,
        client_model,
    )
    .unwrap();
    let out = translate_openai_sse_fixture(path, |chunk| translator.push_chunk(chunk));
    let events = sse_event_names(&out);
    assert!(events.contains(&"message_start"), "events: {events:?}");
    assert!(events.contains(&"content_block_delta"));
    let text: String = parse_sse_events(&out)
        .into_iter()
        .filter_map(|(_, event)| event["delta"]["text"].as_str().map(str::to_owned))
        .collect();
    assert!(text.contains("Hi"), "accumulated: {text}");
    assert!(text.contains("help"));
}

#[test]
fn ag_stream_snap_contains_expected_events() {
    let snap_path = "response/completions/stream.completions-messages-streaming.snap";
    if !fixture_exists(snap_path) {
        panic!("missing required fixture {snap_path}");
    }
    let snap = parse_ag_sse_snap(snap_path);
    let events = sse_event_names(&snap);
    assert!(events.contains(&"message_start"));
    assert!(events.contains(&"content_block_delta"));
}

#[test]
fn ag_completions_stream_matches_messages_golden() {
    for (case, model) in [
        ("stream", "gpt-5-nano-2025-08-07"),
        ("stream_tool_empty_content", "claude-opus-4-8"),
    ] {
        let input = format!("response/completions/{case}.json");
        let snapshot = format!("response/completions/{case}.completions-messages-streaming.snap");
        let mut translator = StreamTranslator::new(
            ProtocolBridge::MessagesToCompletions,
            ProtocolKind::Messages,
            model,
        )
        .unwrap();
        let mut actual = translate_openai_sse_fixture(&input, |chunk| translator.push_chunk(chunk));
        actual.push_str(std::str::from_utf8(&translator.finish_stream().unwrap()).unwrap());
        let expected = parse_ag_sse_snap(&snapshot);
        assert_eq!(
            normalized_message_events(&actual),
            normalized_message_events(&expected),
            "{case}"
        );
    }
}

#[test]
fn ag_local_stream_head_fixture() {
    let raw = read_fixture("local/response/completions/stream_head.txt");
    let out = completions_sse_prefix_to_messages(&raw, "claude-test");
    assert!(out.contains("message_start"));
    assert!(out.contains("content_block_delta"));
    let mut translator = StreamTranslator::new(
        ProtocolBridge::MessagesToCompletions,
        ProtocolKind::Messages,
        "claude-test",
    )
    .unwrap();
    translator.push_chunk(raw.as_bytes()).unwrap();
    assert!(translator.finish_stream().is_err());
}

fn user_parts(request: &LlmRequest) -> impl Iterator<Item = &LlmContentPart> {
    request
        .messages
        .iter()
        .filter(|message| message.role == LlmRole::User)
        .flat_map(|message| &message.parts)
}

fn has_user_text(request: &LlmRequest) -> bool {
    user_parts(request)
        .any(|part| matches!(part, LlmContentPart::Text { text, .. } if !text.trim().is_empty()))
}

#[test]
fn ag_messages_requests_include_user_input() {
    let report = for_each_existing_case(
        MESSAGES_TO_COMPLETIONS,
        "requests/messages/",
        ".json",
        |case| {
            let body = read_fixture_bytes(&format!("requests/messages/{case}.json"));
            let parsed = understand_request(ProtocolKind::Messages, &body).unwrap();
            if case == "cache_control" {
                assert!(user_parts(&parsed.request).any(|part| matches!(part,
                    LlmContentPart::Image { media_type: Some(mime), .. } if mime == "image/png"
                )));
            } else {
                assert!(has_user_text(&parsed.request), "{case}");
            }
        },
    );
    report.assert_min_ran(3, "messages request user extract");
}

#[test]
fn ag_responses_requests_include_user_input() {
    let report = for_each_existing_case(
        RESPONSES_TO_COMPLETIONS,
        "requests/responses/",
        ".json",
        |case| {
            let body = read_fixture_bytes(&format!("requests/responses/{case}.json"));
            let parsed = understand_request(ProtocolKind::Responses, &body).unwrap();
            assert!(has_user_text(&parsed.request), "{case}");
        },
    );
    report.assert_min_ran(5, "responses request user extract");
}

fn completions_sse_prefix_to_messages(raw: &str, model: &str) -> String {
    let mut translator = StreamTranslator::new(
        ProtocolBridge::MessagesToCompletions,
        ProtocolKind::Messages,
        model,
    )
    .unwrap();
    let mut output = Vec::new();
    for chunk in raw.as_bytes().chunks(512) {
        output.extend_from_slice(&translator.push_chunk(chunk).unwrap());
    }
    String::from_utf8(output).unwrap()
}

fn fold_chat_sse(sse: &str) -> Value {
    let mut id = None;
    let mut model = None;
    let mut role = None;
    let mut content = String::new();
    let mut finish_reason = None;
    let mut tools: BTreeMap<u64, (String, String, String)> = BTreeMap::new();
    let mut usage = None;
    for line in sse.lines().filter_map(|line| line.strip_prefix("data: ")) {
        if line == "[DONE]" {
            continue;
        }
        let value: Value = serde_json::from_str(line).unwrap();
        id = value
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or(id);
        model = value
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or(model);
        if let Some(choice) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        {
            let delta = choice.get("delta").unwrap_or(&Value::Null);
            role = delta
                .get("role")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(role);
            if let Some(text) = delta.get("content").and_then(Value::as_str) {
                content.push_str(text);
            }
            for call in delta
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                let tool = tools.entry(index).or_default();
                if let Some(call_id) = call.get("id").and_then(Value::as_str) {
                    tool.0 = call_id.to_string();
                }
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    tool.1 = name.to_string();
                }
                if let Some(arguments) = call.pointer("/function/arguments").and_then(Value::as_str)
                {
                    tool.2.push_str(arguments);
                }
            }
            finish_reason = choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(finish_reason);
        }
        if let Some(value_usage) = value.get("usage") {
            usage = Some(serde_json::json!({
                "prompt_tokens": value_usage.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0),
                "completion_tokens": value_usage.get("completion_tokens").and_then(Value::as_u64).unwrap_or(0),
                "total_tokens": value_usage.get("total_tokens").and_then(Value::as_u64).unwrap_or(0),
            }));
        }
    }
    serde_json::json!({
        "id": id,
        "model": model,
        "role": role,
        "content": content,
        "finish_reason": finish_reason,
        "tool_calls": tools.into_values().map(|(id, name, arguments)| serde_json::json!({"id":id,"name":name,"arguments":arguments})).collect::<Vec<_>>(),
        "usage": usage,
    })
}

fn normalized_message_events(sse: &str) -> Vec<(String, Value)> {
    let mut events = parse_sse_events(sse);
    for (_, value) in &mut events {
        let Some(usage) = value.get_mut("usage").and_then(Value::as_object_mut) else {
            continue;
        };
        for key in ["cache_read_input_tokens", "cache_creation_input_tokens"] {
            if usage.get(key).and_then(Value::as_u64) == Some(0) {
                usage.remove(key);
            }
        }
    }
    events
}

const USAGE_JSON_FIXTURES: &[&str] = &[
    "response/completions/basic.json",
    "response/completions/gemini_with_completion_tokens.json",
    "response/completions/gemini_zero_completion_tokens.json",
    "response/anthropic/basic.json",
    "response/anthropic/tool.json",
    "response/responses/basic.json",
];

#[test]
fn ag_usage_json_matrix() {
    let report = for_each_existing(USAGE_JSON_FIXTURES, |path| {
        let body = load_json_fixture(path);
        let usage = extract_usage_from_response(&body).unwrap();
        assert!(
            usage.total_tokens > 0 || usage.input_tokens + usage.output_tokens > 0,
            "{path}: expected non-zero usage, got {usage:?}"
        );
    });
    report.assert_min_ran(5, "usage JSON matrix");
}

#[test]
fn ag_usage_from_completions_stream() {
    let raw = read_fixture("local/response/completions/stream_tool_call.txt");
    let usage = extract_usage_from_sse(&raw).unwrap();
    assert!(usage.total_tokens > 0, "usage: {usage:?}");
}

#[test]
fn ag_usage_from_completions_response() {
    let body = load_json_fixture("response/completions/basic.json");
    let usage = extract_usage_from_response(&body).unwrap();
    assert!(usage.total_tokens > 0 || usage.input_tokens + usage.output_tokens > 0);
}

#[test]
fn ag_completions_full_fixture_includes_image_and_question() {
    let path = "requests/completions/full.json";
    if !fixture_exists(path) {
        panic!("missing required fixture {path}");
    }
    let body = read_fixture_bytes(path);
    let parsed = understand_request(ProtocolKind::ChatCompletions, &body).unwrap();
    assert!(user_parts(&parsed.request).any(|part| matches!(part,
        LlmContentPart::Text { text, .. } if text.contains("What's in this image?")
    )));
    assert!(user_parts(&parsed.request).any(|part| {
        matches!(part, LlmContentPart::Image { .. })
            && serde_json::to_string(part).unwrap().contains("image/png")
    }));
}

#[test]
fn ag_responses_stream_image_fixture_has_generation_events() {
    let path = "response/responses/stream-image.json";
    if !fixture_exists(path) {
        panic!("missing required fixture {path}");
    }
    let raw = read_fixture(path);
    assert!(raw.contains("image_generation_call"));
    let mut stream =
        StreamTranslator::new(ProtocolBridge::Passthrough, ProtocolKind::Responses, "m").unwrap();
    assert_eq!(stream.push_chunk(raw.as_bytes()).unwrap(), raw.as_bytes());
}
