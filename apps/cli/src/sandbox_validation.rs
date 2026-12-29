use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
pub(crate) const ENVD_TOKEN_ENV: &str = "PVISOR_ENVD_ACCESS_TOKEN";
const MIB: u64 = 1024 * 1024;

pub(crate) fn validate_id(id: &str) -> Result<()> {
    let value = id
        .strip_prefix("sb-")
        .context("sandbox ID must start with sb-")?;
    let uuid = uuid::Uuid::parse_str(value).context("invalid sandbox UUID")?;
    ensure!(
        !uuid.is_nil() && uuid.to_string() == value,
        "sandbox UUID must be canonical lowercase and nonnil"
    );
    Ok(())
}

pub(crate) fn validate_argv_env(argv: &[String], env: &BTreeMap<String, String>) -> Result<()> {
    ensure!(
        argv.first().is_none_or(|s| !s.is_empty()),
        "empty guest executable"
    );
    let mut size = 0usize;
    for arg in argv {
        ensure!(!arg.contains('\0'), "guest argv contains NUL");
        size = size
            .checked_add(arg.len() + 1)
            .context("argv size overflow")?;
    }
    for (key, value) in env {
        ensure!(
            !key.is_empty()
                && key.bytes().enumerate().all(|(i, b)| b == b'_'
                    || b.is_ascii_alphabetic()
                    || (i > 0 && b.is_ascii_digit())),
            "invalid guest environment key"
        );
        ensure!(
            (!key.starts_with("PVISOR_")
                || matches!(key.as_str(), "PVISOR_EXECD_ACCESS_TOKEN" | ENVD_TOKEN_ENV))
                && !key.starts_with("AGENTCTL_"),
            "reserved native control environment key"
        );
        ensure!(!value.contains('\0'), "guest environment contains NUL");
        size = size
            .checked_add(key.len() + value.len() + 2)
            .context("environment size overflow")?;
    }
    ensure!(size <= 64 * 1024, "guest argv/environment exceeds 64 KiB");
    Ok(())
}

pub(crate) fn cpu_quota(millis: u64) -> Result<u64> {
    ensure!(millis > 0, "CPU quota must be positive");
    millis.checked_mul(100).context("CPU quota overflow")
}

pub(crate) fn validate_resources(cpu_millis: u64, memory_bytes: u64) -> Result<()> {
    cpu_quota(cpu_millis)?;
    ensure!(
        cpu_millis >= 10,
        "native CPU quota must be at least 10 millicores (kernel minimum)"
    );
    ensure!(
        cpu_millis <= 8000,
        "native profile supports at most eight CPU quotas"
    );
    ensure!(
        memory_bytes >= 6 * MIB
            && memory_bytes / MIB <= u64::from(u32::MAX)
            && memory_bytes <= i64::MAX as u64,
        "native memory limit is not representable"
    );
    Ok(())
}
