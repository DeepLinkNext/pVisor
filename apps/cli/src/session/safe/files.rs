use pvisor::{FilesystemAccessLevel, FilesystemAccessRule};

pub(super) fn append(rules: &mut Vec<FilesystemAccessRule>) {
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
