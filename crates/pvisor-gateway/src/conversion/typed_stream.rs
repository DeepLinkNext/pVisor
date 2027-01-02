//! Provider SSE → typed stream events → client SSE.
//!
//! Decoding and rendering are deliberately separate. No client/provider wire
//! shape is used as an intermediate protocol.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use crate::llm::{LlmProtocol, LlmStreamEvent, LlmUsage};
use anyhow::{Context, Result};
use bytes::Bytes;
use serde_json::{Map, Value, json};

use super::{
    MAX_RESPONSE_BODY_BYTES, MAX_SSE_FRAME_BYTES, MAX_STREAM_ITEMS, ProtocolBridge, sse_frame_data,
};
use crate::gateway::{MAX_REASONING_BYTES, MAX_REASONING_TOOLS, MAX_TOOL_ID_BYTES};
use crate::protocol::ProtocolKind;
use crate::usage::{StreamMetrics, stream_usage};

pub struct TypedStreamTranslator {
    passthrough: bool,
    decoder: StreamDecoder,
    renderer: StreamRenderer,
}

impl TypedStreamTranslator {
    pub fn new(bridge: ProtocolBridge, client: ProtocolKind, client_model: &str) -> Option<Self> {
        let upstream = bridge.upstream_protocol(client);
        let upstream = llm_protocol(upstream)?;
        let target = llm_protocol(client)?;
        let mut decoder = StreamDecoder::new(upstream, client_model);
        if bridge == ProtocolBridge::ResponsesToCompletions {
            decoder.reasoning = Some(String::new());
        }
        Some(Self {
            passthrough: bridge == ProtocolBridge::Passthrough,
            decoder,
            renderer: StreamRenderer::new(target, client_model),
        })
    }

    pub fn push_chunk(&mut self, chunk: &[u8]) -> Result<Bytes> {
        self.forward_chunk(Bytes::copy_from_slice(chunk))
    }

    pub(crate) fn forward_chunk(&mut self, chunk: Bytes) -> Result<Bytes> {
        if self.passthrough {
            // Preserve wire bytes even on malformed input. Latch the error for EOF
            // and stop growing parser state after a failed frame.
            if !self.decoder.decode_failed && self.decoder.push_chunk(&chunk).is_err() {
                self.decoder.decode_failed = true;
                self.decoder.buffer = Vec::new();
            }
            return Ok(chunk);
        }
        let events = self.decoder.push_chunk(&chunk)?;
        let rendered = self.renderer.push_events(&events)?;
        Ok(Bytes::from(rendered))
    }

    pub fn finish_stream(&mut self) -> Result<Bytes> {
        let events = self.decoder.finish()?;
        if self.passthrough {
            return Ok(Bytes::new());
        }
        let rendered = self.renderer.finish(&events, &self.decoder.protocol)?;
        Ok(Bytes::from(rendered))
    }

    pub fn metrics(&self) -> &StreamMetrics {
        self.decoder.metrics()
    }

    pub(crate) fn drain_reasoning_snapshot(&mut self) -> (Vec<String>, String) {
        let reasoning = self.decoder.reasoning.take().unwrap_or_default();
        let ids = std::mem::take(&mut self.decoder.reasoning_ids);
        (ids, reasoning)
    }
}

fn llm_protocol(protocol: ProtocolKind) -> Option<LlmProtocol> {
    match protocol {
        ProtocolKind::ChatCompletions => Some(LlmProtocol::ChatCompletions),
        ProtocolKind::Messages => Some(LlmProtocol::Messages),
        ProtocolKind::Responses => Some(LlmProtocol::Responses),
        ProtocolKind::Gemini => Some(LlmProtocol::Gemini),
        _ => None,
    }
}

struct StreamDecoder {
    protocol: LlmProtocol,
    fallback_model: String,
    buffer: Vec<u8>,
    started: Instant,
    emitted_start: bool,
    finished: bool,
    terminal_observed: bool,
    candidate_terminals: BTreeMap<u64, bool>,
    decode_failed: bool,
    metrics: StreamMetrics,
    tool_ids: HashMap<(usize, usize), String>,
    gemini_calls: std::collections::HashSet<String>,
    response_call_ids: HashMap<String, String>,
    message_usage: Map<String, Value>,
    reasoning: Option<String>,
    reasoning_ids: Vec<String>,
}

impl StreamDecoder {
    fn new(protocol: LlmProtocol, fallback_model: &str) -> Self {
        Self {
            protocol,
            fallback_model: fallback_model.into(),
            buffer: Vec::new(),
            started: Instant::now(),
            emitted_start: false,
            finished: false,
            terminal_observed: false,
            candidate_terminals: BTreeMap::new(),
            decode_failed: false,
            metrics: StreamMetrics::default(),
            tool_ids: HashMap::new(),
            gemini_calls: Default::default(),
            response_call_ids: HashMap::new(),
            message_usage: Map::new(),
            reasoning: None,
            reasoning_ids: Vec::new(),
        }
    }

    fn push_chunk(&mut self, chunk: &[u8]) -> Result<Vec<LlmStreamEvent>> {
        // A failed batch emits no events or partial counters.
        let previous = self.metrics.usage.clone();
        self.decode_chunk(chunk).inspect_err(|_| {
            self.metrics.usage = previous;
        })
    }

    fn decode_chunk(&mut self, chunk: &[u8]) -> Result<Vec<LlmStreamEvent>> {
        let mut events = Vec::new();
        // Only scan new bytes. A delimiter can straddle any transport boundary.
        for line in chunk.split_inclusive(|byte| *byte == b'\n') {
            anyhow::ensure!(
                self.buffer.len().saturating_add(line.len()) <= MAX_SSE_FRAME_BYTES + 4,
                "provider SSE frame exceeds {MAX_SSE_FRAME_BYTES} bytes"
            );
            self.buffer.extend_from_slice(line);
            let Some(frame) = self
                .buffer
                .strip_suffix(b"\n\n")
                .or_else(|| self.buffer.strip_suffix(b"\r\n\r\n"))
            else {
                continue;
            };
            check_frame_size(frame.len())?;
            let frame = std::str::from_utf8(frame).context("provider SSE frame is not UTF-8")?;
            let data = sse_frame_data(frame);
            self.buffer.clear();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                continue;
            }
            let value: Value = serde_json::from_str(&data).context("parse provider SSE data")?;
            anyhow::ensure!(
                value.get("error").is_none()
                    && value.get("type").and_then(Value::as_str) != Some("error"),
                "provider stream reported an error"
            );
            self.terminal_observed |= match self.protocol {
                LlmProtocol::Messages => {
                    value.get("type").and_then(Value::as_str) == Some("message_stop")
                }
                LlmProtocol::Responses => matches!(
                    value.get("type").and_then(Value::as_str),
                    Some("response.completed" | "response.incomplete" | "response.failed")
                ),
                LlmProtocol::ChatCompletions | LlmProtocol::Gemini => {
                    let (candidates, finish) = if self.protocol == LlmProtocol::ChatCompletions {
                        ("choices", "finish_reason")
                    } else {
                        ("candidates", "finishReason")
                    };
                    if let Some(candidates) = value.get(candidates).and_then(Value::as_array) {
                        for (position, candidate) in candidates.iter().enumerate() {
                            let index = candidate
                                .get("index")
                                .and_then(Value::as_u64)
                                .unwrap_or(position as u64);
                            anyhow::ensure!(
                                self.candidate_terminals.len() < MAX_STREAM_ITEMS
                                    || self.candidate_terminals.contains_key(&index),
                                "too many streaming candidates"
                            );
                            let terminal = self.candidate_terminals.entry(index).or_default();
                            *terminal |= candidate
                                .get(finish)
                                .and_then(Value::as_str)
                                .is_some_and(|reason| !reason.trim().is_empty());
                        }
                    }
                    !self.candidate_terminals.is_empty()
                        && self.candidate_terminals.values().all(|terminal| *terminal)
                }
                LlmProtocol::Unknown => false,
            };
            match self.protocol {
                LlmProtocol::Gemini => self.decode_gemini(&value, &mut events)?,
                LlmProtocol::ChatCompletions => self.decode_chat(&value, &mut events)?,
                LlmProtocol::Messages => self.decode_messages(&value, &mut events)?,
                LlmProtocol::Responses => self.decode_responses(&value, &mut events)?,
                LlmProtocol::Unknown => {}
            }
        }
        // The next chunk may complete a split LF or CRLF delimiter.
        let pending = [b"\r\n\r".as_slice(), b"\r\n", b"\r", b"\n"]
            .into_iter()
            .find_map(|prefix| self.buffer.strip_suffix(prefix))
            .unwrap_or(&self.buffer);
        check_frame_size(pending.len())?;
        self.observe(&events);
        Ok(events)
    }

    fn finish(&mut self) -> Result<Vec<LlmStreamEvent>> {
        if self.finished {
            return Ok(Vec::new());
        }
        anyhow::ensure!(
            !self.decode_failed,
            "provider semantic stream decode failed"
        );
        anyhow::ensure!(
            self.buffer.iter().all(u8::is_ascii_whitespace),
            "provider stream ended inside an SSE frame"
        );
        anyhow::ensure!(
            self.terminal_observed && self.candidate_terminals.values().all(|terminal| *terminal),
            "provider stream ended without a protocol terminal event for every candidate"
        );
        self.finished = true;
        Ok(Vec::new())
    }

    fn decode_chat(&mut self, value: &Value, events: &mut Vec<LlmStreamEvent>) -> Result<()> {
        self.start_from(
            value.get("id").and_then(Value::as_str),
            value.get("model").and_then(Value::as_str),
            events,
        );
        for (position, choice) in value
            .get("choices")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let candidate = choice
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok())
                .unwrap_or(position);
            let delta = choice.get("delta").unwrap_or(choice);
            if let Some(text) = delta
                .get("content")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                events.push(LlmStreamEvent::TextDelta {
                    candidate,
                    text: text.into(),
                });
            }
            if let Some(text) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                events.push(LlmStreamEvent::ReasoningDelta {
                    candidate,
                    text: text.into(),
                });
            }
            for (tool_position, tool) in delta
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                let index = tool
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|index| usize::try_from(index).ok())
                    .unwrap_or(tool_position);
                let function = tool.get("function").unwrap_or(tool);
                let id = tool
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
                    .or_else(|| self.tool_ids.get(&(candidate, index)).cloned())
                    .unwrap_or_else(|| format!("call_stream_{candidate}_{index}"));
                let name = function
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                check_tool_id(&id)?;
                let count = self.tool_ids.len();
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.tool_ids.entry((candidate, index))
                {
                    anyhow::ensure!(count < MAX_STREAM_ITEMS, "too many streaming tools");
                    entry.insert(id.clone());
                    events.push(LlmStreamEvent::ToolCallStart {
                        candidate,
                        id: id.clone(),
                        name: name.into(),
                        signature: None,
                    });
                }
                if let Some(delta) = function
                    .get("arguments")
                    .and_then(Value::as_str)
                    .filter(|delta| !delta.is_empty())
                {
                    events.push(LlmStreamEvent::ToolArgumentsDelta {
                        candidate,
                        id,
                        delta: super::decode_stream_arguments_delta(delta),
                    });
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                events.push(LlmStreamEvent::Finish {
                    candidate,
                    reason: Some(reason.into()),
                });
            }
        }
        self.usage_from(value, events)
    }

    fn decode_gemini(&mut self, value: &Value, events: &mut Vec<LlmStreamEvent>) -> Result<()> {
        self.start_from(
            value.get("responseId").and_then(Value::as_str),
            value.get("modelVersion").and_then(Value::as_str),
            events,
        );
        for (position, candidate_value) in value
            .get("candidates")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let candidate = candidate_value
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok())
                .unwrap_or(position);
            for part in candidate_value
                .get("content")
                .and_then(|content| content.get("parts"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(text) = part
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if part
                        .get("thought")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        events.push(LlmStreamEvent::ReasoningDelta {
                            candidate,
                            text: text.into(),
                        });
                    } else {
                        events.push(LlmStreamEvent::TextDelta {
                            candidate,
                            text: text.into(),
                        });
                    }
                }
                if let Some(call) = part.get("functionCall") {
                    let id = call
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            format!("call_gemini_{candidate}_{}", self.gemini_calls.len())
                        });
                    check_tool_id(&id)?;
                    anyhow::ensure!(
                        self.gemini_calls.len() < MAX_STREAM_ITEMS
                            && self.gemini_calls.insert(id.clone()),
                        "duplicate or excessive Gemini function calls"
                    );
                    events.push(LlmStreamEvent::ToolCallStart {
                        candidate,
                        id: id.clone(),
                        name: call
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        signature: part
                            .get("thoughtSignature")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    });
                    events.push(LlmStreamEvent::ToolArgumentsDelta {
                        candidate,
                        id,
                        delta: serde_json::to_string(call.get("args").unwrap_or(&json!({})))
                            .unwrap_or_else(|_| "{}".into()),
                    });
                }
            }
            if let Some(reason) = candidate_value.get("finishReason").and_then(Value::as_str) {
                events.push(LlmStreamEvent::Finish {
                    candidate,
                    reason: Some(reason.into()),
                });
            }
        }
        self.usage_from(value, events)
    }

    fn decode_messages(&mut self, value: &Value, events: &mut Vec<LlmStreamEvent>) -> Result<()> {
        match value.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                let message = value.get("message").unwrap_or(value);
                self.start_from(
                    message.get("id").and_then(Value::as_str),
                    message.get("model").and_then(Value::as_str),
                    events,
                );
                self.usage_from(message, events)?;
            }
            Some("content_block_start") => {
                let block = value.get("content_block").unwrap_or(value);
                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let block_index = value
                        .get("index")
                        .and_then(Value::as_u64)
                        .and_then(|index| usize::try_from(index).ok())
                        .unwrap_or(0);
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("call_stream")
                        .to_string();
                    check_tool_id(&id)?;
                    anyhow::ensure!(
                        self.tool_ids.len() < MAX_STREAM_ITEMS
                            || self.tool_ids.contains_key(&(0, block_index)),
                        "too many streaming tools"
                    );
                    self.tool_ids.insert((0, block_index), id.clone());
                    events.push(LlmStreamEvent::ToolCallStart {
                        candidate: 0,
                        id,
                        name: block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        signature: None,
                    });
                }
            }
            Some("content_block_delta") => {
                let delta = value.get("delta").unwrap_or(value);
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            events.push(LlmStreamEvent::TextDelta {
                                candidate: 0,
                                text: text.into(),
                            });
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                            events.push(LlmStreamEvent::ReasoningDelta {
                                candidate: 0,
                                text: text.into(),
                            });
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(arguments) = delta.get("partial_json").and_then(Value::as_str) {
                            let block_index = value
                                .get("index")
                                .and_then(Value::as_u64)
                                .and_then(|index| usize::try_from(index).ok())
                                .unwrap_or(0);
                            let id = self
                                .tool_ids
                                .get(&(0, block_index))
                                .cloned()
                                .unwrap_or_else(|| "call_stream".into());
                            events.push(LlmStreamEvent::ToolArgumentsDelta {
                                candidate: 0,
                                id,
                                delta: arguments.into(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            Some("message_delta") => {
                let delta = value.get("delta").unwrap_or(value);
                if let Some(reason) = delta.get("stop_reason").and_then(Value::as_str) {
                    events.push(LlmStreamEvent::Finish {
                        candidate: 0,
                        reason: Some(reason.into()),
                    });
                }
                self.usage_from(value, events)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn decode_responses(&mut self, value: &Value, events: &mut Vec<LlmStreamEvent>) -> Result<()> {
        let event_type = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !self.emitted_start {
            let response = value.get("response").unwrap_or(value);
            self.start_from(
                response.get("id").and_then(Value::as_str),
                response.get("model").and_then(Value::as_str),
                events,
            );
        }
        match event_type {
            "response.output_text.delta" => {
                if let Some(text) = value.get("delta").and_then(Value::as_str) {
                    events.push(LlmStreamEvent::TextDelta {
                        candidate: 0,
                        text: text.into(),
                    });
                }
            }
            "response.reasoning_summary_text.delta" => {
                if let Some(text) = value.get("delta").and_then(Value::as_str) {
                    events.push(LlmStreamEvent::ReasoningDelta {
                        candidate: 0,
                        text: text.into(),
                    });
                }
            }
            "response.output_item.added" => {
                let item = value.get("item").unwrap_or(value);
                if matches!(
                    item.get("type").and_then(Value::as_str),
                    Some("function_call" | "custom_tool_call")
                ) {
                    let id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("call_stream");
                    if let Some(item_id) = item.get("id").and_then(Value::as_str) {
                        check_tool_id(id)?;
                        check_tool_id(item_id)?;
                        anyhow::ensure!(
                            self.response_call_ids.len() < MAX_STREAM_ITEMS
                                || self.response_call_ids.contains_key(item_id),
                            "too many streaming tools"
                        );
                        self.response_call_ids.insert(item_id.into(), id.into());
                    }
                    events.push(LlmStreamEvent::ToolCallStart {
                        candidate: 0,
                        id: id.into(),
                        name: item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        signature: None,
                    });
                }
            }
            "response.function_call_arguments.delta" | "response.custom_tool_call_input.delta" => {
                let id = value
                    .get("call_id")
                    .or_else(|| value.get("item_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("call_stream");
                let id = self
                    .response_call_ids
                    .get(id)
                    .map(String::as_str)
                    .unwrap_or(id);
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    events.push(LlmStreamEvent::ToolArgumentsDelta {
                        candidate: 0,
                        id: id.into(),
                        delta: delta.into(),
                    });
                }
            }
            "response.completed" | "response.incomplete" | "response.failed" => {
                let response = value.get("response").unwrap_or(value);
                self.usage_from(response, events)?;
                events.push(LlmStreamEvent::Finish {
                    candidate: 0,
                    reason: response
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn start_from(
        &mut self,
        id: Option<&str>,
        model: Option<&str>,
        events: &mut Vec<LlmStreamEvent>,
    ) {
        if self.emitted_start {
            return;
        }
        self.emitted_start = true;
        let id = id.map(str::to_string);
        let model = model
            .map(str::to_string)
            .or_else(|| Some(self.fallback_model.clone()));
        events.push(LlmStreamEvent::Start { id, model });
    }

    fn usage_from(&mut self, value: &Value, events: &mut Vec<LlmStreamEvent>) -> Result<()> {
        let partial = (self.protocol == LlmProtocol::Messages).then_some(&mut self.message_usage);
        if let Some((usage, semantic)) =
            stream_usage(value, partial).inspect_err(|_| self.decode_failed = true)?
        {
            self.metrics.usage = usage;
            events.push(LlmStreamEvent::Usage { usage: semantic });
        }
        Ok(())
    }

    fn observe(&mut self, events: &[LlmStreamEvent]) {
        if self.metrics.ttft_ms.is_none()
            && events.iter().any(|event| {
                matches!(
                    event,
                    LlmStreamEvent::TextDelta { .. }
                        | LlmStreamEvent::ReasoningDelta { .. }
                        | LlmStreamEvent::ToolCallStart { .. }
                )
            })
        {
            self.metrics.ttft_ms = Some(self.started.elapsed().as_millis() as u64);
        }
        for event in events {
            match event {
                LlmStreamEvent::ReasoningDelta { text, .. } => {
                    if let Some(reasoning) = &mut self.reasoning {
                        if reasoning.len().saturating_add(text.len()) > MAX_REASONING_BYTES {
                            self.reasoning = None;
                        } else {
                            reasoning.push_str(text);
                        }
                    }
                }
                LlmStreamEvent::ToolCallStart { id, .. }
                    if self.reasoning.is_some()
                        && self.reasoning_ids.len() < MAX_REASONING_TOOLS
                        && id.len() <= MAX_TOOL_ID_BYTES =>
                {
                    self.reasoning_ids.push(id.clone());
                }
                _ => {}
            }
        }
    }

    fn metrics(&self) -> &StreamMetrics {
        &self.metrics
    }
}

fn check_tool_id(id: &str) -> Result<()> {
    anyhow::ensure!(id.len() <= MAX_TOOL_ID_BYTES, "streaming tool id too long");
    Ok(())
}

struct StreamRenderer {
    protocol: LlmProtocol,
    model: String,
    id: String,
    created: i64,
    sequence: u64,
    started: bool,
    finished: bool,
    usage: LlmUsage,
    finish_reason: Option<String>,
    responses_status: super::semantic::ResponsesStatus,
    blocks: HashMap<String, usize>,
    tool_names: HashMap<String, String>,
    tool_arguments: HashMap<String, String>,
    accumulated_text: String,
    terminal_bytes: usize,
    text_block: Option<usize>,
    reasoning_block: Option<usize>,
    next_block: usize,
}

impl StreamRenderer {
    fn new(protocol: LlmProtocol, model: &str) -> Self {
        let timestamp = chrono::Utc::now().timestamp_millis();
        Self {
            protocol,
            model: model.into(),
            id: format!("stream_{timestamp}"),
            created: timestamp / 1000,
            sequence: 0,
            started: false,
            finished: false,
            usage: LlmUsage::default(),
            finish_reason: None,
            responses_status: Default::default(),
            blocks: HashMap::new(),
            tool_names: HashMap::new(),
            tool_arguments: HashMap::new(),
            accumulated_text: String::new(),
            terminal_bytes: 0,
            text_block: None,
            reasoning_block: None,
            next_block: 0,
        }
    }

    fn push_events(&mut self, events: &[LlmStreamEvent]) -> Result<String> {
        let mut output = String::new();
        for event in events {
            if let LlmStreamEvent::ToolCallStart { id, .. }
            | LlmStreamEvent::ToolArgumentsDelta { id, .. } = event
            {
                check_tool_id(id)?;
                anyhow::ensure!(
                    self.blocks.len() < MAX_STREAM_ITEMS || self.blocks.contains_key(id),
                    "too many streaming tools"
                );
            }
            match self.protocol {
                LlmProtocol::ChatCompletions => self.render_chat(event, &mut output)?,
                LlmProtocol::Messages => self.render_messages(event, &mut output)?,
                LlmProtocol::Responses => self.render_responses(event, &mut output)?,
                LlmProtocol::Gemini => self.render_gemini(event, &mut output)?,
                LlmProtocol::Unknown => {}
            }
        }
        Ok(output)
    }

    fn finish(&mut self, events: &[LlmStreamEvent], source: &LlmProtocol) -> Result<String> {
        let mut output = self.push_events(events)?;
        if self.finished {
            return Ok(output);
        }
        self.finished = true;
        match self.protocol {
            LlmProtocol::ChatCompletions => output.push_str("data: [DONE]\n\n"),
            LlmProtocol::Messages => self.finish_messages(&mut output, source)?,
            LlmProtocol::Responses => self.finish_responses(&mut output)?,
            LlmProtocol::Gemini | LlmProtocol::Unknown => {}
        }
        Ok(output)
    }

    fn render_chat(&mut self, event: &LlmStreamEvent, output: &mut String) -> Result<()> {
        let mut choice = None;
        match event {
            LlmStreamEvent::Start { id, .. } => {
                if let Some(id) = id {
                    self.id = id.clone();
                }
                choice = Some(json!({"index":0,"delta":{"role":"assistant"},"finish_reason":null}));
            }
            LlmStreamEvent::TextDelta { candidate, text } => {
                choice =
                    Some(json!({"index":candidate,"delta":{"content":text},"finish_reason":null}))
            }
            LlmStreamEvent::ReasoningDelta { candidate, text } => {
                choice = Some(
                    json!({"index":candidate,"delta":{"reasoning_content":text},"finish_reason":null}),
                )
            }
            LlmStreamEvent::ToolCallStart {
                candidate,
                id,
                name,
                signature,
            } => {
                let wire_id = signature
                    .as_ref()
                    .map(|signature| format!("{id}__thought__{signature}"))
                    .unwrap_or_else(|| id.clone());
                let index = self.ensure_chat_tool_index(id);
                choice = Some(
                    json!({"index":candidate,"delta":{"tool_calls":[{"index":index,"id":wire_id,"type":"function","function":{"name":name,"arguments":""}}]},"finish_reason":null}),
                );
            }
            LlmStreamEvent::ToolArgumentsDelta {
                candidate,
                id,
                delta,
            } => {
                let index = self.ensure_chat_tool_index(id);
                choice = Some(
                    json!({"index":candidate,"delta":{"tool_calls":[{"index":index,"function":{"arguments":delta}}]},"finish_reason":null}),
                );
            }
            LlmStreamEvent::Usage { usage } => self.usage = usage.clone(),
            LlmStreamEvent::Finish { candidate, reason } => {
                self.finish_reason = reason.clone();
                choice = Some(
                    json!({"index":candidate,"delta":{},"finish_reason":super::semantic::chat_finish_reason(reason.as_deref(), !self.blocks.is_empty())}),
                );
            }
            LlmStreamEvent::Error { message, code } => {
                output.push_str(&format_sse(
                    None,
                    &json!({"error":{"message":message,"code":code}}),
                )?);
                return Ok(());
            }
        }
        let mut value = json!({
            "id":self.id,"object":"chat.completion.chunk","created":self.created,"model":self.model,
            "choices":choice.into_iter().collect::<Vec<_>>(),
        });
        if matches!(event, LlmStreamEvent::Usage { .. }) {
            value["usage"] = Value::Object(super::semantic::render_chat_usage(&self.usage));
        }
        output.push_str(&format_sse(None, &value)?);
        Ok(())
    }

    fn render_messages(&mut self, event: &LlmStreamEvent, output: &mut String) -> Result<()> {
        self.ensure_messages_start(event, output)?;
        match event {
            LlmStreamEvent::TextDelta { text, .. } => {
                let index = self.ensure_message_block("text", None, output)?;
                output.push_str(&format_sse(Some("content_block_delta"), &json!({"type":"content_block_delta","index":index,"delta":{"type":"text_delta","text":text}}))?);
            }
            LlmStreamEvent::ReasoningDelta { text, .. } => {
                let index = self.ensure_message_block("thinking", None, output)?;
                output.push_str(&format_sse(Some("content_block_delta"), &json!({"type":"content_block_delta","index":index,"delta":{"type":"thinking_delta","thinking":text}}))?);
            }
            LlmStreamEvent::ToolCallStart { id, name, .. } => {
                self.ensure_message_block("tool_use", Some((id, name)), output)?;
            }
            LlmStreamEvent::ToolArgumentsDelta { id, delta, .. } => {
                let empty_name = String::new();
                let index =
                    self.ensure_message_block("tool_use", Some((id, &empty_name)), output)?;
                output.push_str(&format_sse(Some("content_block_delta"), &json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":delta}}))?);
            }
            LlmStreamEvent::Usage { usage } => self.usage = usage.clone(),
            LlmStreamEvent::Finish { reason, .. } => self.finish_reason = reason.clone(),
            _ => {}
        }
        Ok(())
    }

    fn ensure_messages_start(&mut self, event: &LlmStreamEvent, output: &mut String) -> Result<()> {
        if let LlmStreamEvent::Start { id: Some(id), .. } = event {
            self.id = id.clone();
        }
        if !self.started {
            self.started = true;
            output.push_str(&format_sse(Some("message_start"), &json!({"type":"message_start","message":{"id":self.id,"type":"message","role":"assistant","model":self.model,"content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":0,"output_tokens":0}}}))?);
        }
        Ok(())
    }

    fn ensure_message_block(
        &mut self,
        kind: &str,
        tool: Option<(&String, &String)>,
        output: &mut String,
    ) -> Result<usize> {
        let existing = match kind {
            "text" => self.text_block,
            "thinking" => self.reasoning_block,
            _ => tool.and_then(|(id, _)| self.blocks.get(id).copied()),
        };
        if let Some(index) = existing {
            return Ok(index);
        }
        let index = self.next_block;
        self.next_block += 1;
        let block = match (kind, tool) {
            ("tool_use", Some((id, name))) => {
                self.blocks.insert(id.clone(), index);
                json!({"type":"tool_use","id":id,"name":name,"input":{}})
            }
            ("thinking", _) => {
                self.reasoning_block = Some(index);
                json!({"type":"thinking","thinking":""})
            }
            _ => {
                self.text_block = Some(index);
                json!({"type":"text","text":""})
            }
        };
        output.push_str(&format_sse(
            Some("content_block_start"),
            &json!({"type":"content_block_start","index":index,"content_block":block}),
        )?);
        Ok(index)
    }

    fn ensure_chat_tool_index(&mut self, id: &str) -> usize {
        if let Some(index) = self.blocks.get(id) {
            return *index;
        }
        let index = self.blocks.len();
        self.blocks.insert(id.to_string(), index);
        index
    }

    fn finish_messages(&mut self, output: &mut String, source: &LlmProtocol) -> Result<()> {
        for index in 0..self.next_block {
            output.push_str(&format_sse(
                Some("content_block_stop"),
                &json!({"type":"content_block_stop","index":index}),
            )?);
        }
        let mut usage = json!({
            "input_tokens": super::semantic::messages_input_tokens(&self.usage, source),
            "output_tokens": self.usage.output_tokens,
            "cache_read_input_tokens": self.usage.cache_read_tokens,
        });
        if self.usage.cache_write_tokens > 0 {
            usage["cache_creation_input_tokens"] = json!(self.usage.cache_write_tokens);
        }
        output.push_str(&format_sse(Some("message_delta"), &json!({"type":"message_delta","delta":{"stop_reason":super::semantic::anthropic_finish_reason(self.finish_reason.as_deref(), !self.blocks.is_empty()),"stop_sequence":null},"usage":usage}))?);
        output.push_str(&format_sse(
            Some("message_stop"),
            &json!({"type":"message_stop"}),
        )?);
        Ok(())
    }

    fn render_responses(&mut self, event: &LlmStreamEvent, output: &mut String) -> Result<()> {
        // The Responses protocol repeats text and function arguments in its terminal event.
        let added = match event {
            LlmStreamEvent::TextDelta { text, .. } => text.len(),
            LlmStreamEvent::ToolCallStart { name, .. } => name.len(),
            LlmStreamEvent::ToolArgumentsDelta { delta, .. } => delta.len(),
            _ => 0,
        };
        self.terminal_bytes = self.terminal_bytes.saturating_add(added);
        anyhow::ensure!(
            self.terminal_bytes <= MAX_RESPONSE_BODY_BYTES,
            "Responses terminal content exceeds {MAX_RESPONSE_BODY_BYTES} bytes"
        );
        if let LlmStreamEvent::Start { id: Some(id), .. } = event {
            self.id = format!("resp_{}", super::semantic::safe_id_suffix(id));
        }
        if !self.started {
            self.started = true;
            self.emit_response_event("response.created", json!({"type":"response.created","response":{"id":self.id,"object":"response","status":"in_progress","model":self.model,"output":[]}}), output)?;
        }
        match event {
            LlmStreamEvent::TextDelta { text, .. } => {
                self.accumulated_text.push_str(text);
                if self.text_block.is_none() {
                    let index = self.next_block;
                    self.next_block += 1;
                    self.text_block = Some(index);
                    self.emit_response_event("response.output_item.added", json!({"type":"response.output_item.added","output_index":index,"item":{"type":"message","id":format!("msg_{}",self.id),"role":"assistant","status":"in_progress","content":[]}}), output)?;
                    self.emit_response_event("response.content_part.added", json!({"type":"response.content_part.added","item_id":format!("msg_{}",self.id),"output_index":index,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}), output)?;
                }
                let index = self.text_block.unwrap_or(0);
                self.emit_response_event("response.output_text.delta", json!({"type":"response.output_text.delta","item_id":format!("msg_{}",self.id),"output_index":index,"content_index":0,"delta":text,"logprobs":[]}), output)?;
            }
            LlmStreamEvent::ToolCallStart { id, name, .. } => {
                self.tool_names.insert(id.clone(), name.clone());
                self.tool_arguments.entry(id.clone()).or_default();
                if !self.blocks.contains_key(id) {
                    self.start_response_tool(id, name, output)?;
                }
            }
            LlmStreamEvent::ToolArgumentsDelta { id, delta, .. } => {
                let index = match self.blocks.get(id).copied() {
                    Some(index) => index,
                    None => self.start_response_tool(id, "", output)?,
                };
                self.tool_arguments
                    .entry(id.clone())
                    .or_default()
                    .push_str(delta);
                self.emit_response_event("response.function_call_arguments.delta", json!({"type":"response.function_call_arguments.delta","item_id":format!("fc_{id}"),"output_index":index,"delta":delta}), output)?;
            }
            LlmStreamEvent::ReasoningDelta { .. } => {}
            LlmStreamEvent::Usage { usage } => self.usage = usage.clone(),
            LlmStreamEvent::Finish { reason, .. } => {
                self.responses_status.observe(reason.as_deref())
            }
            _ => {}
        }
        Ok(())
    }

    fn start_response_tool(&mut self, id: &str, name: &str, output: &mut String) -> Result<usize> {
        let index = self.next_block;
        self.next_block += 1;
        self.blocks.insert(id.to_string(), index);
        self.tool_names
            .entry(id.to_string())
            .or_insert_with(|| name.to_string());
        self.tool_arguments.entry(id.to_string()).or_default();
        self.emit_response_event("response.output_item.added", json!({"type":"response.output_item.added","output_index":index,"item":{"type":"function_call","id":format!("fc_{id}"),"call_id":id,"name":name,"arguments":"","status":"in_progress"}}), output)?;
        Ok(index)
    }

    fn emit_response_event(
        &mut self,
        name: &str,
        mut value: Value,
        output: &mut String,
    ) -> Result<()> {
        self.sequence += 1;
        value["sequence_number"] = json!(self.sequence);
        output.push_str(&format_sse(Some(name), &value)?);
        Ok(())
    }

    fn finish_responses(&mut self, output: &mut String) -> Result<()> {
        let mut completed_output = Vec::new();
        if let Some(index) = self.text_block {
            let item_id = format!("msg_{}", self.id);
            let text = self.accumulated_text.clone();
            let item = json!({"type":"message","id":item_id,"role":"assistant","status":"completed","content":[{"type":"output_text","text":text,"annotations":[],"logprobs":[]}]});
            self.emit_response_event("response.output_text.done", json!({"type":"response.output_text.done","item_id":item_id,"output_index":index,"content_index":0,"text":text,"logprobs":[]}), output)?;
            self.emit_response_event("response.content_part.done", json!({"type":"response.content_part.done","item_id":item_id,"output_index":index,"content_index":0,"part":{"type":"output_text","text":text,"annotations":[]}}), output)?;
            self.emit_response_event(
                "response.output_item.done",
                json!({"type":"response.output_item.done","output_index":index,"item":item}),
                output,
            )?;
            completed_output.push((index, item));
        }
        let mut tools = self
            .blocks
            .iter()
            .map(|(id, index)| {
                (
                    *index,
                    id.clone(),
                    self.tool_names.get(id).cloned().unwrap_or_default(),
                    self.tool_arguments.get(id).cloned().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>();
        tools.sort_by_key(|(index, ..)| *index);
        for (index, id, name, arguments) in tools {
            let item_id = format!("fc_{id}");
            let item = json!({"type":"function_call","id":item_id,"call_id":id,"name":name,"arguments":arguments,"status":"completed"});
            self.emit_response_event("response.function_call_arguments.done", json!({"type":"response.function_call_arguments.done","item_id":item_id,"output_index":index,"arguments":arguments}), output)?;
            self.emit_response_event(
                "response.output_item.done",
                json!({"type":"response.output_item.done","output_index":index,"item":item}),
                output,
            )?;
            completed_output.push((index, item));
        }
        completed_output.sort_by_key(|(index, _)| *index);
        let completed_output = completed_output
            .into_iter()
            .map(|(_, item)| item)
            .collect::<Vec<_>>();
        let status = self.responses_status.as_str();
        let usage = super::semantic::render_responses_usage(&self.usage);
        let event_type = format!("response.{status}");
        self.emit_response_event(&event_type, json!({"type":event_type,"response":{"id":self.id,"object":"response","status":status,"model":self.model,"output":completed_output,"usage":usage}}), output)
    }

    fn render_gemini(&mut self, event: &LlmStreamEvent, output: &mut String) -> Result<()> {
        if let LlmStreamEvent::Start { id: Some(id), .. } = event {
            self.id = id.clone();
        }
        let mut parts = Vec::new();
        let mut finish = None;
        match event {
            LlmStreamEvent::TextDelta { text, .. } => parts.push(json!({"text":text})),
            LlmStreamEvent::ReasoningDelta { text, .. } => {
                parts.push(json!({"text":text,"thought":true}))
            }
            LlmStreamEvent::ToolCallStart {
                id,
                name,
                signature,
                ..
            } => {
                let mut p = json!({"functionCall":{"id":id,"name":name,"args":{}}});
                if let Some(signature) = signature {
                    p["thoughtSignature"] = json!(signature);
                }
                parts.push(p);
            }
            LlmStreamEvent::Usage { usage } => self.usage = usage.clone(),
            LlmStreamEvent::Finish { reason, .. } => {
                finish = Some(super::semantic::gemini_finish_reason(reason.as_deref()))
            }
            _ => {}
        }
        if !parts.is_empty() || finish.is_some() || matches!(event, LlmStreamEvent::Usage { .. }) {
            let mut value = json!({"responseId":self.id,"modelVersion":self.model,"candidates":[]});
            if !parts.is_empty() || finish.is_some() {
                value["candidates"] = json!([{"index":0,"content":{"role":"model","parts":parts},"finishReason":finish}]);
            }
            if matches!(event, LlmStreamEvent::Usage { .. }) {
                value["usageMetadata"] = json!({"promptTokenCount":self.usage.input_tokens,"candidatesTokenCount":self.usage.output_tokens,"totalTokenCount":self.usage.total_tokens});
            }
            output.push_str(&format_sse(None, &value)?);
        }
        Ok(())
    }
}

fn check_frame_size(len: usize) -> Result<()> {
    anyhow::ensure!(
        len <= MAX_SSE_FRAME_BYTES,
        "provider SSE frame exceeds {MAX_SSE_FRAME_BYTES} bytes"
    );
    Ok(())
}

fn format_sse(event: Option<&str>, value: &Value) -> Result<String> {
    let data = serde_json::to_string(value)?;
    Ok(match event {
        Some(event) => format!("event: {event}\ndata: {data}\n\n"),
        None => format!("data: {data}\n\n"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    fn gemini_calls_at_same_part_position_have_distinct_ids() {
        let mut decoder = StreamDecoder::new(LlmProtocol::Gemini, "model");
        let mut events = Vec::new();
        for name in ["one", "two"] {
            decoder
                .decode_gemini(
                    &json!({"candidates":[{"content":{"parts":[
                        {"functionCall":{"name":name,"args":{}}}
                    ]}}]}),
                    &mut events,
                )
                .unwrap();
        }
        let ids: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                LlmStreamEvent::ToolCallStart { id, .. } => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
    }

    #[rstest::rstest]
    fn messages_usage_overflow_preserves_state_and_latches_failure() {
        let mut decoder = StreamDecoder::new(LlmProtocol::Messages, "client");
        let mut events = Vec::new();
        decoder
            .usage_from(
                &json!({"usage": {
                    "input_tokens": u64::MAX, "output_tokens": 0, "opaque": "retained"
                }}),
                &mut events,
            )
            .unwrap();
        decoder.observe(&events);
        events.clear();
        let before = decoder.message_usage.clone();
        let metrics = decoder.metrics.clone();
        assert!(
            decoder
                .usage_from(&json!({"usage": {"output_tokens": 1}}), &mut events)
                .is_err()
        );
        assert_eq!(decoder.message_usage, before);
        assert_eq!(decoder.metrics, metrics);
        assert!(events.is_empty());
        decoder
            .usage_from(&json!({"usage": {"output_tokens": 0}}), &mut events)
            .unwrap();
        decoder.terminal_observed = true;
        assert!(decoder.finish().is_err());
    }

    #[rstest::rstest]
    #[case::omitted(json!({}), 10, 2, 2, false)]
    #[case::null(json!({"usage": null}), 10, 2, 2, false)]
    #[case::array(json!({"usage": []}), 10, 2, 2, false)]
    #[case::scalar(json!({"usage": "unknown"}), 10, 2, 2, false)]
    #[case::output_delta(json!({"usage": {"output_tokens": 7}}), 10, 7, 2, false)]
    #[case::explicit_zero(json!({"usage": {"output_tokens": 0}}), 10, 0, 2, false)]
    #[case::input_delta(json!({"usage": {"input_tokens": 20}}), 20, 2, 2, false)]
    #[case::nested_replace(json!({"usage": {"completion_tokens_details": {"reasoning_tokens": 0}}}), 10, 2, 0, true)]
    fn messages_usage_updates_keep_existing_shallow_merge_rules(
        #[case] frame: Value,
        #[case] input: u64,
        #[case] output: u64,
        #[case] reasoning: u64,
        #[case] replaced_nested: bool,
    ) {
        let mut decoder = StreamDecoder::new(LlmProtocol::Messages, "client");
        let mut events = Vec::new();
        decoder
            .usage_from(
                &json!({"usage": {
                    "input_tokens": 10, "output_tokens": 2, "total_tokens": 12,
                    "cache_read_input_tokens": 3, "cache_creation_input_tokens": 1,
                    "completion_tokens_details": {"reasoning_tokens": 2, "retained": "old"},
                    "opaque": {"preserved": true}
                }}),
                &mut events,
            )
            .unwrap();
        decoder.observe(&events);
        events.clear();
        decoder.usage_from(&frame, &mut events).unwrap();
        decoder.observe(&events);
        assert_eq!(decoder.metrics.usage.input_tokens, input);
        assert_eq!(decoder.metrics.usage.output_tokens, output);
        assert_eq!(decoder.metrics.usage.total_tokens, 12);
        assert_eq!(decoder.metrics.usage.cache_read_tokens, 3);
        assert_eq!(decoder.metrics.usage.cache_write_tokens, 1);
        assert_eq!(decoder.metrics.usage.reasoning_tokens, reasoning);
        assert_eq!(
            decoder.message_usage.get("opaque"),
            Some(&json!({"preserved": true}))
        );
        assert_eq!(
            decoder
                .message_usage
                .get("completion_tokens_details")
                .unwrap()
                .get("retained")
                .is_none(),
            replaced_nested
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, LlmStreamEvent::Usage { .. }))
        );
    }

    #[test]
    fn native_messages_input_is_not_discounted_twice() {
        let usage = LlmUsage {
            input_tokens: 70,
            output_tokens: 5,
            cache_read_tokens: 20,
            cache_write_tokens: 10,
            ..Default::default()
        };
        let mut renderer = StreamRenderer::new(LlmProtocol::Messages, "client");
        let output = renderer
            .finish(&[LlmStreamEvent::Usage { usage }], &LlmProtocol::Messages)
            .unwrap();
        let delta = output
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|event| event["type"] == "message_delta")
            .unwrap();
        assert_eq!(delta["usage"]["input_tokens"], 70);
        assert_eq!(delta["usage"]["cache_read_input_tokens"], 20);
        assert_eq!(delta["usage"]["cache_creation_input_tokens"], 10);
    }

    #[test]
    fn responses_tool_identity_and_messages_usage_survive_deltas() {
        let mut response = StreamDecoder::new(LlmProtocol::Responses, "m");
        let events = response.push_chunk(b"data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"shell\"}}\n\ndata: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"delta\":\"{}\"}\n\n").unwrap();
        assert!(matches!(events.as_slice(), [
            LlmStreamEvent::Start { .. },
            LlmStreamEvent::ToolCallStart { id, name, .. },
            LlmStreamEvent::ToolArgumentsDelta { id: next, delta, .. }
        ] if id == "call_1" && next == id && name == "shell" && delta == "{}"));
        let mut messages = StreamDecoder::new(LlmProtocol::Messages, "m");
        messages.push_chunk(b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100,\"output_tokens\":0,\"cache_read_input_tokens\":20}}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":5}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":7}}\n\n").unwrap();
        assert_eq!(messages.metrics.usage.input_tokens, 100);
        assert_eq!(messages.metrics.usage.output_tokens, 7);
        assert_eq!(messages.metrics.usage.cache_read_tokens, 20);
    }

    #[test]
    fn repeated_text_does_not_accumulate_outside_responses_terminal_rendering() {
        let frame = format!(
            "data: {}\n\n",
            json!({"choices":[{"delta":{"content":"x".repeat(4096)}}]})
        );
        for (bridge, protocol) in [
            (
                ProtocolBridge::MessagesToCompletions,
                ProtocolKind::Messages,
            ),
            (ProtocolBridge::Passthrough, ProtocolKind::ChatCompletions),
        ] {
            let mut stream = TypedStreamTranslator::new(bridge, protocol, "m").unwrap();
            for _ in 0..128 {
                let output = stream.push_chunk(frame.as_bytes()).unwrap();
                assert!(!output.is_empty());
                assert!(stream.decoder.buffer.is_empty());
                assert!(stream.renderer.accumulated_text.is_empty());
                assert!(stream.renderer.tool_arguments.is_empty());
                assert!(stream.decoder.reasoning.is_none());
            }
        }
    }

    #[test]
    fn responses_terminal_budget_tracks_content_not_sse_framing() {
        let mut renderer = StreamRenderer::new(LlmProtocol::Responses, "m");
        renderer.terminal_bytes = MAX_RESPONSE_BODY_BYTES - 1;
        let mut output = String::new();
        let delta = LlmStreamEvent::TextDelta {
            candidate: 0,
            text: "x".into(),
        };
        renderer.render_responses(&delta, &mut output).unwrap();
        assert_eq!(renderer.accumulated_text, "x");
        let error = renderer.render_responses(&delta, &mut output).unwrap_err();
        assert!(error.to_string().contains("terminal content exceeds"));
        assert_eq!(renderer.accumulated_text, "x");
    }

    #[test]
    fn oversized_reasoning_is_not_cached_as_a_truncated_tool_prefix() {
        let mut decoder = TypedStreamTranslator::new(
            ProtocolBridge::ResponsesToCompletions,
            ProtocolKind::Responses,
            "m",
        )
        .unwrap()
        .decoder;
        let frame = |text| {
            format!(
                "data: {}\n\n",
                json!({"choices":[{"delta":{"reasoning_content":text}}]})
            )
        };
        decoder
            .push_chunk(frame("x".repeat(MAX_REASONING_BYTES)).as_bytes())
            .unwrap();
        assert_eq!(
            decoder.reasoning.as_ref().unwrap().len(),
            MAX_REASONING_BYTES
        );
        decoder
            .push_chunk(frame("overflow".into()).as_bytes())
            .unwrap();
        decoder
            .push_chunk(frame("suffix".into()).as_bytes())
            .unwrap();
        assert!(decoder.reasoning.is_none());
    }

    #[test]
    fn frame_limit_is_independent_of_delimiter_fragmentation() {
        let n = MAX_SSE_FRAME_BYTES;
        for size in [n - 1, n, n + 1] {
            for delimiter in [b"\n\n".as_slice(), b"\r\n\r\n"] {
                let mut wire = br#"data: {"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]}"#.to_vec();
                wire.resize(size, b' ');
                wire.extend_from_slice(delimiter);
                for cut in size..=wire.len() {
                    let mut decoder = StreamDecoder::new(LlmProtocol::ChatCompletions, "client");
                    let result = decoder.push_chunk(&wire[..cut]).and_then(|mut events| {
                        events.extend(decoder.push_chunk(&wire[cut..])?);
                        events.extend(decoder.finish()?);
                        Ok(events)
                    });
                    if size <= n {
                        assert!(result.unwrap().iter().any(|event| matches!(event,
                            LlmStreamEvent::TextDelta { text, .. } if text == "ok"
                        )));
                    } else {
                        assert!(result.unwrap_err().to_string().contains("frame exceeds"));
                    }
                }
            }
        }
    }

    #[test]
    fn eof_requires_terminal_evidence_and_complete_framing() {
        for bridge in [
            ProtocolBridge::Passthrough,
            ProtocolBridge::MessagesToCompletions,
        ] {
            let client = if bridge == ProtocolBridge::Passthrough {
                ProtocolKind::ChatCompletions
            } else {
                ProtocolKind::Messages
            };
            for wire in [
                "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"all bytes arrived\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n",
                "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: {",
                "data: {\"error\":{\"message\":\"failed\"}}\n\n",
            ] {
                let mut translator = TypedStreamTranslator::new(bridge, client, "m").unwrap();
                let pushed = translator.push_chunk(wire.as_bytes());
                if pushed.is_ok() {
                    assert!(translator.finish_stream().is_err(), "{wire}");
                }
            }
            let mut translator = TypedStreamTranslator::new(bridge, client, "m").unwrap();
            translator.push_chunk(b"data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n").unwrap();
            assert!(translator.finish_stream().is_ok());
        }
    }
    #[test]
    fn eof_requires_a_nonempty_terminal_for_every_observed_candidate() {
        for (protocol, key, finish) in [
            (LlmProtocol::ChatCompletions, "choices", "finish_reason"),
            (LlmProtocol::Gemini, "candidates", "finishReason"),
        ] {
            for late_candidate in [false, true] {
                let mut decoder = StreamDecoder::new(protocol.clone(), "m");
                let mut first = json!({"index": 0});
                first[finish] = json!("stop");
                let mut second = json!({"index": 1});
                second[finish] = json!("");
                let frame = |candidates: Vec<Value>| {
                    let mut value = json!({});
                    value[key] = json!(candidates);
                    format!("data: {value}\n\n")
                };
                if late_candidate {
                    decoder.push_chunk(frame(vec![first]).as_bytes()).unwrap();
                    decoder.push_chunk(frame(vec![second]).as_bytes()).unwrap();
                } else {
                    decoder
                        .push_chunk(frame(vec![first, second]).as_bytes())
                        .unwrap();
                }
                decoder.push_chunk(b"data: [DONE]\n\n").unwrap();
                assert!(decoder.finish().is_err());
                let mut terminal = json!({"index": 1});
                terminal[finish] = json!("stop");
                decoder
                    .push_chunk(frame(vec![terminal]).as_bytes())
                    .unwrap();
                assert!(decoder.finish().is_ok());
            }
        }
    }

    #[test]
    fn tool_arguments_survive_every_fragment_boundary() {
        let arguments = r#"{"cmd":"pwd","note":"say \"hello\""}"#;
        // Every three-fragment partition includes complete quoted keys/values
        // as standalone deltas, not just incomplete JSON prefixes and suffixes.
        for first in 0..=arguments.len() {
            for second in first..=arguments.len() {
                let mut translator = TypedStreamTranslator::new(
                    ProtocolBridge::MessagesToCompletions,
                    ProtocolKind::Messages,
                    "test",
                )
                .unwrap();
                let mut rendered = Vec::new();
                for fragment in [
                    &arguments[..first],
                    &arguments[first..second],
                    &arguments[second..],
                ] {
                    let frame = json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                        "index":0,"id":"call-1","type":"function",
                        "function":{"name":"shell","arguments":fragment}
                    }]}}]});
                    rendered.extend_from_slice(
                        &translator
                            .push_chunk(format!("data: {frame}\n\n").as_bytes())
                            .unwrap(),
                    );
                }
                rendered.extend_from_slice(&translator.push_chunk(b"data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n").unwrap());
                rendered.extend_from_slice(&translator.finish_stream().unwrap());
                let emitted: String = std::str::from_utf8(&rendered)
                    .unwrap()
                    .lines()
                    .filter_map(|line| line.strip_prefix("data: "))
                    .map(|data| serde_json::from_str::<Value>(data).unwrap())
                    .filter_map(|value| value["delta"]["partial_json"].as_str().map(str::to_owned))
                    .collect();
                assert_eq!(emitted, arguments, "split at {first}, {second}");
                assert_eq!(
                    serde_json::from_str::<Value>(&emitted).unwrap(),
                    serde_json::from_str::<Value>(arguments).unwrap()
                );
            }
        }
    }

    #[test]
    fn chat_stream_roundtrips_through_typed_events() {
        let mut translator = TypedStreamTranslator::new(
            ProtocolBridge::MessagesToCompletions,
            ProtocolKind::Messages,
            "client-model",
        )
        .unwrap();
        let output = translator.push_chunk(b"data: {\"id\":\"x\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n").unwrap();
        let tail = translator.finish_stream().unwrap();
        assert!(
            std::str::from_utf8(&output)
                .unwrap()
                .contains("content_block_delta")
        );
        assert!(std::str::from_utf8(&tail).unwrap().contains("message_stop"));
        assert!(
            std::str::from_utf8(&output)
                .unwrap()
                .contains(r#""text":"hi""#)
        );
        assert!(translator.renderer.accumulated_text.is_empty());
        assert_eq!(translator.metrics().usage.total_tokens, 2);
    }

    #[test]
    fn passthrough_preserves_unicode_split_at_every_byte_boundary() {
        let input = "data: {\"choices\":[{\"delta\":{\"content\":\"你好🌍\"},\"finish_reason\":\"stop\"}]}\n\n".as_bytes();
        for split in 0..=input.len() {
            let mut translator = TypedStreamTranslator::new(
                ProtocolBridge::Passthrough,
                ProtocolKind::ChatCompletions,
                "client-model",
            )
            .unwrap();
            let mut output = Vec::new();
            output.extend_from_slice(&translator.push_chunk(&input[..split]).unwrap());
            output.extend_from_slice(&translator.push_chunk(&input[split..]).unwrap());
            output.extend_from_slice(&translator.finish_stream().unwrap());
            assert_eq!(output, input, "split at byte {split}");
            assert!(translator.decoder.buffer.is_empty());
        }
    }

    #[test]
    fn translated_stream_decodes_unicode_only_after_complete_frame() {
        let input = "data: {\"id\":\"x\",\"choices\":[{\"delta\":{\"content\":\"你好🌍\"}}]}\n\n";
        let split = input.find('好').unwrap() + 1;
        let mut translator = TypedStreamTranslator::new(
            ProtocolBridge::MessagesToCompletions,
            ProtocolKind::Messages,
            "client-model",
        )
        .unwrap();
        assert!(
            translator
                .push_chunk(&input.as_bytes()[..split])
                .unwrap()
                .is_empty()
        );
        let output = translator.push_chunk(&input.as_bytes()[split..]).unwrap();
        assert!(std::str::from_utf8(&output).unwrap().contains("你好🌍"));
        assert!(translator.decoder.buffer.is_empty());
    }

    #[test]
    fn passthrough_preserves_malformed_and_non_utf8_provider_bytes() {
        let input = b"data: \xff\xfe\n\ndata: not-json\n\n";
        let mut translator = TypedStreamTranslator::new(
            ProtocolBridge::Passthrough,
            ProtocolKind::ChatCompletions,
            "client-model",
        )
        .unwrap();
        let output = translator.push_chunk(input).unwrap();
        assert_eq!(output.as_ref(), input);
        assert!(translator.decoder.buffer.is_empty());
        assert!(translator.finish_stream().is_err());
    }

    #[test]
    fn responses_text_events_include_required_logprobs_fields() {
        let input = b"data: {\"id\":\"x\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
        let mut translator = TypedStreamTranslator::new(
            ProtocolBridge::ResponsesToCompletions,
            ProtocolKind::Responses,
            "client-model",
        )
        .unwrap();
        let output = translator.push_chunk(input).unwrap();
        let tail = translator.finish_stream().unwrap();
        let output = std::str::from_utf8(&output).unwrap();
        assert!(
            output.contains(r#""type":"response.output_text.delta""#),
            "{output}"
        );
        assert!(output.contains(r#""logprobs":[]"#));
        let tail = std::str::from_utf8(&tail).unwrap();
        assert!(tail.contains(r#""type":"response.output_text.done""#));
        assert!(tail.contains(r#""logprobs":[]"#));
        let completed = tail
            .split("\n\n")
            .find_map(|frame| {
                let data = frame.lines().find_map(|line| line.strip_prefix("data: "))?;
                let value: Value = serde_json::from_str(data).ok()?;
                (value["type"] == "response.completed").then_some(value)
            })
            .expect("response.completed event");
        assert_eq!(completed["response"]["output"][0]["type"], "message");
        assert_eq!(
            completed["response"]["output"][0]["content"][0]["text"],
            "hi"
        );
    }

    #[test]
    fn orphan_tool_delta_reserves_a_unique_responses_output_index() {
        let mut renderer = StreamRenderer::new(LlmProtocol::Responses, "client-model");
        let orphan = renderer
            .push_events(&[LlmStreamEvent::ToolArgumentsDelta {
                candidate: 0,
                id: "call-orphan".into(),
                delta: "{\"city\":".into(),
            }])
            .unwrap();
        assert!(orphan.contains("response.output_item.added"));
        assert!(orphan.contains("\"output_index\":0"));

        let text = renderer
            .push_events(&[LlmStreamEvent::TextDelta {
                candidate: 0,
                text: "hello".into(),
            }])
            .unwrap();
        assert!(text.contains("\"output_index\":1"));

        let late_start = renderer
            .push_events(&[LlmStreamEvent::ToolCallStart {
                candidate: 0,
                id: "call-orphan".into(),
                name: "weather".into(),
                signature: None,
            }])
            .unwrap();
        assert!(!late_start.contains("response.output_item.added"));

        let finished = renderer.finish(&[], &LlmProtocol::Responses).unwrap();
        assert!(finished.contains("\"output_index\":0"));
        assert!(finished.contains("\"name\":\"weather\""));
        let completed = finished
            .split("\n\n")
            .find_map(|frame| {
                let data = frame.lines().find_map(|line| line.strip_prefix("data: "))?;
                let value: Value = serde_json::from_str(data).ok()?;
                (value["type"] == "response.completed").then_some(value)
            })
            .expect("response.completed event");
        assert_eq!(completed["response"]["output"].as_array().unwrap().len(), 2);
        assert_eq!(completed["response"]["output"][0]["type"], "function_call");
        assert_eq!(completed["response"]["output"][1]["type"], "message");
    }
}
