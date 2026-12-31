//! Child-process proxy and SDK base URL injection.

use std::collections::HashMap;
use std::path::Path;

const PROXY_ENV_KEYS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "http_proxy",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// OpenAI-compatible gateway base (`http://127.0.0.1:PORT/v1`) for child LLM clients.
fn openai_v1_base(listen: &str) -> String {
    let base = if listen.starts_with("http://") || listen.starts_with("https://") {
        listen.to_string()
    } else {
        format!("http://{listen}")
    };
    format!("{}/v1", base.trim_end_matches('/'))
}

/// Extra CLI flags for clients that ignore `OPENAI_BASE_URL` and need explicit config overrides.
///
/// Codex reads `openai_base_url` from `config.toml` (via `-c`), not from `OPENAI_BASE_URL`.
pub fn client_gateway_config_args(program: &str, listen: &str) -> Vec<String> {
    let openai_v1 = openai_v1_base(listen);
    let name = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program);
    match name {
        "codex" => vec!["-c".to_string(), format!("openai_base_url=\"{openai_v1}\"")],
        _ => Vec::new(),
    }
}

/// Build proxy and SDK URLs. Only the Execution's local token may be projected.
pub fn proxy_environment(listen: &str, local_token: Option<&str>) -> HashMap<String, String> {
    let base = if listen.starts_with("http://") || listen.starts_with("https://") {
        listen.to_string()
    } else {
        format!("http://{listen}")
    };
    let base = base.trim_end_matches('/').to_string();
    let openai_v1 = openai_v1_base(listen);

    let mut env = HashMap::new();
    for key in PROXY_ENV_KEYS {
        env.insert(key.to_string(), base.clone());
    }
    // Loopback gateway requests must not be CONNECT-tunneled via HTTPS_PROXY.
    env.insert("NO_PROXY".to_string(), "127.0.0.1,localhost".to_string());
    env.insert("no_proxy".to_string(), "127.0.0.1,localhost".to_string());
    for key in [
        "OPENAI_BASE_URL",
        "OPENAI_API_BASE",
        "AZURE_OPENAI_ENDPOINT",
    ] {
        env.insert(key.to_string(), openai_v1.clone());
    }
    env.insert("ANTHROPIC_BASE_URL".to_string(), base.clone());
    env.insert("GEMINI_API_BASE".to_string(), format!("{base}/v1beta"));
    if let Some(token) = local_token {
        for key in [
            "OPENAI_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
        ] {
            env.insert(key.into(), token.to_owned());
        }
    }

    env
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_env_keys() {
        let env = proxy_environment("127.0.0.1:8080", None);
        assert_eq!(
            env.get("HTTP_PROXY").map(String::as_str),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            env.get("OPENAI_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:8080/v1")
        );
        assert_eq!(
            env.get("NO_PROXY").map(String::as_str),
            Some("127.0.0.1,localhost")
        );
        assert!(!env.keys().any(|key| key.starts_with("PVISOR_CAPTURE_")));
    }

    #[test]
    fn codex_gateway_config_args() {
        let args = client_gateway_config_args("codex", "127.0.0.1:19081");
        assert_eq!(args.len(), 2);
        assert_eq!(args[0], "-c");
        assert_eq!(args[1], "openai_base_url=\"http://127.0.0.1:19081/v1\"");
    }

    #[test]
    fn proxy_environment_never_projects_upstream_credentials() {
        unsafe { std::env::set_var("DEEPSEEK_API_KEY", "host-secret") };
        let env = proxy_environment("127.0.0.1:8080", None);
        assert!(!env.contains_key("DEEPSEEK_API_KEY"));
        assert!(!env.contains_key("ANTHROPIC_AUTH_TOKEN"));
        assert!(!env.contains_key("ANTHROPIC_API_KEY"));
        unsafe { std::env::remove_var("DEEPSEEK_API_KEY") };
    }

    #[test]
    fn local_auth_uses_run_scoped_placeholders_not_host_secrets() {
        unsafe { std::env::set_var("OPENAI_API_KEY", "host-secret") };
        let env = proxy_environment("127.0.0.1:8080", Some("pvisor-local-sess-1"));
        assert_eq!(
            env.get("OPENAI_API_KEY").map(String::as_str),
            Some("pvisor-local-sess-1")
        );
        assert_eq!(
            env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
            Some("pvisor-local-sess-1")
        );
        unsafe { std::env::remove_var("OPENAI_API_KEY") };
    }
}
