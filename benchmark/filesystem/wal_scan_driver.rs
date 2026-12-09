//! B-FS-ENG: run the first-scan fixture through ordinary virtio-fs.

use pvisor_vm::api::{RuntimeSupport, VmBuilder, VmConfiguration, VmPlatform, VmRuntime};
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [root, fixture, operation] = args.as_slice() else {
        return Err("expected ROOT FIXTURE OPERATION".into());
    };
    let root = Path::new(root).canonicalize()?;
    let fixture = Path::new(fixture).canonicalize()?;
    VmPlatform::init_logging("warn");
    let mut vm = VmBuilder::new(if cfg!(target_arch = "aarch64") { 1 } else { 2 }, 256)?;
    vm.filesystem("/dev/root", &root, 0)?;
    vm.filesystem("pvisor-wal-stage", &fixture, 0)?;
    vm.task_stdio(0, 1, 2)?;
    vm.virtual_file(
        "/dev/root",
        "/.pvisor-guest.json",
        serde_json::to_vec(&serde_json::json!({
            "argv": ["/probe", "vfs-control", operation],
            "cwd": "/",
            "env": {},
            "shares": [{
                "tag": "pvisor-wal-stage",
                "path": "/stage",
                "read_only": false
            }],
            "stdio_ports": [true, true, true]
        }))?,
        0o400,
        true,
    )?;
    vm.run(|_| Ok(()))?;
    Err("VM returned without an authenticated guest exit".into())
}
