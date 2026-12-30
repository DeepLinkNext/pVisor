use pvisor::{FilesystemAccessLevel, FilesystemAccessRule, FilesystemMode, SessionConfig};

pub(super) fn apply(config: &mut SessionConfig) {
    config.filesystem = FilesystemMode::Sandbox;
    let rules = &mut config.overlayfs.get_or_insert_default().access;
    for pattern in [
        "**/.ssh",
        "**/.gnupg",
        "**/id_rsa",
        "**/id_dsa",
        "**/id_ecdsa",
        "**/id_ecdsa_sk",
        "**/id_ed25519",
        "**/id_ed25519_sk",
    ] {
        rules.push(FilesystemAccessRule {
            path: pattern.into(),
            level: FilesystemAccessLevel::Deny,
        });
    }
    for pattern in [
        "**/.env",
        "**/.env.*",
        "**/*.pem",
        "**/*.key",
        "**/*.pub",
        "**/*.p12",
        "**/*.pfx",
        "**/.aws/credentials",
        "**/.netrc",
        "**/.npmrc",
    ] {
        rules.push(FilesystemAccessRule {
            path: pattern.into(),
            level: FilesystemAccessLevel::Warn,
        });
    }
}
