//! B-FS-ENG: private file-backed RAM for a direct-write transport probe.

use pvisor_vm::api::{RuntimeSupport, VmBuilder, VmConfiguration, VmPlatform, VmRuntime};
use std::{fs::File, path::Path};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [root, ram, mode, nonce, extra @ ..] = args.as_slice() else {
        return Err("expected ROOT RAM MODE NONCE [FIXTURE]".into());
    };
    let root = Path::new(root).canonicalize()?;
    VmPlatform::init_logging("warn");
    let mut vm = VmBuilder::new(if cfg!(target_arch = "aarch64") { 1 } else { 2 }, 256)?;
    if ram != "-" {
        let ram = Path::new(ram);
        let parent = ram
            .parent()
            .ok_or("RAM path needs a parent")?
            .canonicalize()?;
        if parent.starts_with(&root) || !ram.is_absolute() {
            return Err("RAM backing must be absolute and outside the guest share".into());
        }
        vm.ram_backing(File::create_new(ram)?)?;
    }
    vm.filesystem("/dev/root", &root, 0)?;
    let mut shares = Vec::new();
    if let [fixture] = extra {
        let fixture = Path::new(fixture).canonicalize()?;
        if mode == "vfs-wal" {
            if std::env::var_os("PVISOR_DIAG_NATIVE_WAL_STAGE").is_some() {
                vm.immutable_cached_filesystem("pvisor-wal-stage", &fixture)?;
            } else {
                vm.checkpoint_workspace(&fixture)?;
            }
        } else if mode == "vfs-control" {
            vm.filesystem("pvisor-wal-stage", &fixture, 0)?;
        } else {
            return Err("fixture requires a VFS probe mode".into());
        }
        shares.push(serde_json::json!({
            "tag": "pvisor-wal-stage",
            "path": "/stage",
            "read_only": false
        }));
    } else if !extra.is_empty() {
        return Err("expected at most one fixture".into());
    }
    vm.task_stdio(0, 1, 2)?;
    vm.virtual_file(
        "/dev/root",
        "/.pvisor-guest.json",
        serde_json::to_vec(&serde_json::json!({
            "argv": ["/probe", mode, nonce],
            "cwd": "/",
            "env": {},
            "shares": shares,
            "stdio_ports": [true, true, true]
        }))?,
        0o400,
        true,
    )?;
    vm.run(|_| Ok(()))?;
    Err("VM returned without an authenticated guest exit".into())
}
