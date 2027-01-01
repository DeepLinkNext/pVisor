//! Embed the Rust guest supervisor. Its build never needs a C cross-compiler.
use std::{env, fs, path::PathBuf, process::Command};

mod build_init;

fn embed_guest() {
    if env::var_os("CARGO_FEATURE_INIT_BLOB").is_none() {
        return;
    }
    println!("cargo:rerun-if-env-changed=PVISOR_BUILD_GUEST_INIT");
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let binary = match env::var_os("PVISOR_BUILD_GUEST_INIT") {
        Some(path) => {
            let path = PathBuf::from(path);
            assert!(
                path.is_absolute() && path.is_file(),
                "PVISOR_BUILD_GUEST_INIT must name an existing absolute file: {}",
                path.display()
            );
            println!("cargo:rerun-if-changed={}", path.display());
            path
        }
        None => build_guest(&arch),
    };

    let bytes = fs::read(&binary)
        .unwrap_or_else(|error| panic!("read guest init {}: {error}", binary.display()));
    build_init::validate(&bytes, &arch)
        .unwrap_or_else(|error| panic!("invalid guest init {}: {error}", binary.display()));
    // Embed the exact bytes we checked, even if another build replaces the input.
    let snapshot = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("pvisor-init");
    fs::write(&snapshot, bytes).expect("stage embedded guest supervisor");
    println!("cargo:rustc-env=PVISOR_GUEST_BINARY={}", snapshot.display());
}

fn build_guest(arch: &str) -> PathBuf {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    // Cargo may reuse this script across checkouts sharing CARGO_TARGET_DIR.
    // Relative watches resolve against the current package, not the previous
    // checkout whose absolute paths were recorded in cached script output.
    for source in [
        "../../Cargo.toml",
        "../../Cargo.lock",
        "../../guest/pvisor-init",
    ] {
        println!("cargo:rerun-if-changed={source}");
    }
    assert!(
        matches!(arch, "aarch64" | "x86_64"),
        "unsupported guest architecture {arch}"
    );
    let target = format!("{arch}-unknown-linux-musl");
    // A separate target directory avoids the outer Cargo build's artifact lock.
    let target_dir = root.join("target/pvisor-init");
    let status = Command::new(env::var_os("CARGO").unwrap())
        .current_dir(&root)
        .args([
            "build",
            "--locked",
            "--release",
            "-p",
            "pvisor-init",
            "--bin",
            "pvisor-init",
            "--target",
            &target,
        ])
        .arg("--target-dir")
        .arg(&target_dir)
        .arg("--config")
        // rustc resolves rust-lld from its own toolchain, including on macOS.
        .arg(format!("target.{target}.linker=\"rust-lld\""))
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .status()
        .expect("build Rust guest supervisor");
    assert!(
        status.success(),
        "guest build failed; install its stdlib with: rustup target add {target}"
    );
    println!("cargo:rerun-if-changed=../../target/pvisor-init/{target}/release/pvisor-init");
    target_dir.join(target).join("release/pvisor-init")
}

fn platform() {
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64")
        && std::env::var_os("CARGO_FEATURE_EFI").is_some()
    {
        let edk2_binary_path = std::env::var("KRUN_EDK2_BINARY_PATH").unwrap_or_else(|_| {
            format!(
                "{}/edk2/KRUN_EFI.silent.fd",
                std::env::var("CARGO_MANIFEST_DIR").unwrap()
            )
        });
        println!("cargo:rustc-env=KRUN_EDK2_BINARY_PATH={edk2_binary_path}");
        println!("cargo:rerun-if-env-changed=KRUN_EDK2_BINARY_PATH");
    }

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-lib=framework=Hypervisor");
    }
}

fn simd() {
    println!("cargo:rerun-if-changed=src/hvf/snapshot_simd.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
        && std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64")
    {
        cc::Build::new()
            .file("src/hvf/snapshot_simd.c")
            .compile("krun_snapshot_simd");
    }
}

#[path = "build_kernel.rs"]
mod kernel;

fn main() {
    kernel::embed_kernel();
    platform();
    simd();
    embed_guest();
}
