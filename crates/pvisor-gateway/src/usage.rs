//! Checked token usage extraction and aggregation.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::conversion::{MAX_SSE_FRAME_BYTES, MAX_STREAM_ITEMS, sse_frame_data};
use crate::llm::LlmUsage;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
}

/// Streaming metrics (TTFT + incremental usage).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamMetrics {
    pub usage: TokenUsage,
    pub ttft_ms: Option<u64>,
}

impl TokenUsage {
    /// Convert provider counters to semantic usage; reject an overflowing total.
    pub fn semantic_usage(&self) -> Result<LlmUsage> {
        Ok(LlmUsage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            total_tokens: self.total_tokens.max(self.inferred_total()?),
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
            reasoning_tokens: self.reasoning_tokens,
        })
    }

    fn inferred_total(&self) -> Result<u64> {
        checked_token_add(self.input_tokens, self.output_tokens, "total_tokens")
    }

    /// Add every counter, leaving this value unchanged if any counter overflows.
    ///
    /// ```
    /// use pvisor_gateway::usage::TokenUsage;
    /// let mut usage = TokenUsage { output_tokens: u64::MAX, ..Default::default() };
    /// let before = usage.clone();
    /// let delta = TokenUsage { input_tokens: 1, output_tokens: 1, ..Default::default() };
    /// assert!(usage.merge(&delta).is_err());
    /// assert_eq!(usage, before);
    /// usage.merge(&TokenUsage { input_tokens: 2, ..Default::default() })?;
    /// assert_eq!(usage.input_tokens, 2);
    /// # Ok::<(), anyhow::Error>(())
    /// ```
    pub fn merge(&mut self, other: &TokenUsage) -> Result<()> {
        let merged = Self {
            input_tokens: checked_token_add(self.input_tokens, other.input_tokens, "input_tokens")?,
            output_tokens: checked_token_add(
                self.output_tokens,
                other.output_tokens,
                "output_tokens",
            )?,
            total_tokens: checked_token_add(self.total_tokens, other.total_tokens, "total_tokens")?,
            cache_read_tokens: checked_token_add(
                self.cache_read_tokens,
                other.cache_read_tokens,
                "cache_read_tokens",
            )?,
            cache_write_tokens: checked_token_add(
                self.cache_write_tokens,
                other.cache_write_tokens,
                "cache_write_tokens",
            )?,
            reasoning_tokens: checked_token_add(
                self.reasoning_tokens,
                other.reasoning_tokens,
                "reasoning_tokens",
            )?,
        };
        *self = merged;
        Ok(())
    }
}

fn checked_token_add(left: u64, right: u64, field: &str) -> Result<u64> {
    left.checked_add(right)
        .with_context(|| format!("token usage overflow in {field}"))
}

/// Extract counters from a single SSE stream. Messages replace supplied fields;
/// Chat, Responses and Gemini report snapshots. Untyped standalone usage
/// records represent independent amounts and are summed with checked arithmetic.
///
/// Empty, terminal and malformed JSON frames are ignored. Oversized frames
/// and counter overflow return an error, never a partial result.
pub fn extract_usage_from_sse(raw: &str) -> Result<TokenUsage> {
    let mut usage = TokenUsage::default();
    let mut fields = Map::new();
    let normalized;
    let raw = if raw.contains("\r\n") {
        normalized = raw.replace("\r\n", "\n");
        &normalized
    } else {
        raw
    };
    for frame in raw.split("\n\n") {
        anyhow::ensure!(
            frame.len() <= MAX_SSE_FRAME_BYTES,
            "provider SSE frame exceeds {MAX_SSE_FRAME_BYTES} bytes"
        );
        let Ok(event) = serde_json::from_str::<Value>(&sse_frame_data(frame)) else {
            continue;
        };
        let (body, partial) = match event.get("type").and_then(Value::as_str) {
            Some("message_start") => (event.get("message").unwrap_or(&event), Some(&mut fields)),
            Some("message_delta") => (&event, Some(&mut fields)),
            Some("response.completed" | "response.incomplete" | "response.failed") => {
                (event.get("response").unwrap_or(&event), None)
            }
            _ if event.get("choices").is_some() || event.get("usageMetadata").is_some() => {
                (&event, None)
            }
            _ => {
                usage.merge(&extract_usage_from_response(&event)?)?;
                if let Some(message) = event.get("message") {
                    usage.merge(&extract_usage_from_response(message)?)?;
                }
                continue;
            }
        };
        if let Some((snapshot, _)) = stream_usage(body, partial)? {
            usage = snapshot;
        }
    }
    Ok(usage)
}

pub(crate) fn stream_usage(
    body: &Value,
    partial: Option<&mut Map<String, Value>>,
) -> Result<Option<(TokenUsage, LlmUsage)>> {
    if let Some(previous) = partial {
        let mut fields = previous.clone();
        if let Some(update) = body.get("usage").and_then(Value::as_object) {
            fields.extend(update.clone());
            anyhow::ensure!(
                fields.len() <= MAX_STREAM_ITEMS
                    && serde_json::to_vec(&fields)?.len() <= MAX_SSE_FRAME_BYTES,
                "streaming usage exceeds one frame"
            );
        }
        let merged = Value::Object(fields);
        let result = stream_snapshot(&merged)?;
        // Commit only once both the raw and semantic totals have been checked.
        if let Value::Object(fields) = merged {
            *previous = fields;
        }
        return Ok(result);
    }
    match usage_object(body) {
        Some(value) => stream_snapshot(value),
        None => Ok(None),
    }
}

fn stream_snapshot(value: &Value) -> Result<Option<(TokenUsage, LlmUsage)>> {
    let Some(usage) = provider_counters(value)? else {
        return Ok(None);
    };
    let semantic = usage.semantic_usage()?;
    Ok(Some((usage, semantic)))
}

fn usage_object(body: &Value) -> Option<&Value> {
    body.get("usage")
        .or_else(|| body.get("Usage"))
        .or_else(|| body.get("usageMetadata"))
}

/// Extract provider counters, rejecting an unrepresentable inferred total.
///
/// Each counter uses the first valid u64 alias, including zero, or defaults
/// to zero. A missing or zero total is inferred from input plus output;
/// an explicit nonzero total is preserved.
///
/// ```
/// use pvisor_gateway::usage::extract_usage_from_response;
/// use serde_json::json;
/// let usage = extract_usage_from_response(&json!({
///     "usage": {"input_tokens": 7, "output_tokens": 3}
/// }))?;
/// assert_eq!(usage.total_tokens, 10);
/// assert!(extract_usage_from_response(&json!({
///     "usage": {"input_tokens": u64::MAX, "output_tokens": 1}
/// })).is_err());
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn extract_usage_from_response(body: &Value) -> Result<TokenUsage> {
    let Some(usage) = usage_object(body) else {
        return Ok(TokenUsage::default());
    };
    Ok(provider_counters(usage)?.unwrap_or_default())
}

pub(crate) fn parse_semantic_usage(usage: &Value) -> Result<LlmUsage> {
    provider_counters(usage)?
        .unwrap_or_default()
        .semantic_usage()
}

const CACHE_READ: &[&str] = &[
    "/cachedContentTokenCount",
    "/cache_read_input_tokens",
    "/prompt_tokens_details/cached_tokens",
    "/input_tokens_details/cached_tokens",
];
const CACHE_WRITE: &[&str] = &[
    "/cache_creation_input_tokens",
    "/cacheWriteTokenCount",
    "/prompt_tokens_details/cache_write_tokens",
];
const REASONING: &[&str] = &[
    "/thoughtsTokenCount",
    "/completion_tokens_details/reasoning_tokens",
    "/output_tokens_details/reasoning_tokens",
];

fn counter(usage: &Value, paths: &[&str]) -> Option<u64> {
    paths.iter().find_map(|path| usage.pointer(path)?.as_u64())
}

pub(crate) fn present_details(usage: &Value) -> impl Iterator<Item = &'static str> {
    [
        ("usage.cache_read_present", CACHE_READ),
        ("usage.cache_write_present", CACHE_WRITE),
        ("usage.reasoning_present", REASONING),
    ]
    .into_iter()
    .filter_map(|(name, paths)| counter(usage, paths).map(|_| name))
}

fn provider_counters(usage: &Value) -> Result<Option<TokenUsage>> {
    let mut present = false;
    let mut count = |paths: &[&str]| {
        let value = counter(usage, paths);
        present |= value.is_some();
        value.unwrap_or_default()
    };
    let mut counters = TokenUsage {
        input_tokens: count(&["/prompt_tokens", "/input_tokens", "/promptTokenCount"]),
        output_tokens: count(&[
            "/completion_tokens",
            "/output_tokens",
            "/candidatesTokenCount",
        ]),
        total_tokens: count(&["/total_tokens", "/totalTokenCount"]),
        cache_read_tokens: count(CACHE_READ),
        cache_write_tokens: count(CACHE_WRITE),
        reasoning_tokens: count(REASONING),
    };
    if counters.total_tokens == 0 {
        counters.total_tokens = counters.inferred_total()?;
    }
    Ok(present.then_some(counters))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn openai_usage() {
        let body = json!({
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 20,
                "total_tokens": 30
            }
        });
        let u = extract_usage_from_response(&body).unwrap();
        assert_eq!(u.input_tokens, 10);
        assert_eq!(u.output_tokens, 20);
    }

    #[test]
    fn anthropic_sse_usage() {
        let sse = "event: message_delta\n\
                   data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":12}}\n\n";
        let u = extract_usage_from_sse(sse).unwrap();
        assert_eq!(u.output_tokens, 12);
    }
}
