//! Model routing records, independent of protocol conversion.
use serde::{Deserialize, Serialize};

/// The shared routing/policy grammar: exact name, leading/trailing `*`, or `*`.
pub fn model_matches(pattern: &str, model: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return !prefix.is_empty() && model.starts_with(prefix);
    }
    if let Some(suffix) = pattern.strip_prefix('*') {
        return !suffix.is_empty() && model.ends_with(suffix);
    }
    pattern == model
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRoute {
    /// Match pattern (exact, `prefix*`, `*suffix`, `*`) or target model id.
    pub name: String,
    /// `openai` | `anthropic` | `gemini` | `vertex` | `bedrock` | `azure` | `copilot` | `custom`
    #[serde(default)]
    pub provider: Option<String>,
    /// OpenAI-compatible upstream base (include API prefix, e.g. `https://api.deepseek.com/v1`).
    #[serde(default)]
    pub upstream: Option<String>,
    /// Anthropic-compatible upstream (e.g. `https://api.deepseek.com/anthropic/v1`). Falls back to `upstream`.
    #[serde(default)]
    pub upstream_anthropic: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Forward to another `models[].name` (exact id): use its upstream and rewrite request `model`.
    #[serde(default)]
    pub forward: Option<String>,
}
