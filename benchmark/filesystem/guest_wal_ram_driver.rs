//! B-FS-ENG: private file-backed RAM for a direct-write transport probe.

use pvisor_vm::api::{RuntimeSupport, VmBuilder, VmConfiguration, VmPlatform, VmRuntime};
use std::{fs::File, path::Path};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [root, ram, mode, nonce, extra @ ..] = args.as_slice() else {
        return Err(
            "expected ROOT RAM MODE NONCE [FIXTURE [--immutable-tools|--live-tools TREE [--private-repo TREE]]]".into(),
        );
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
    if let Some((fixture, tools)) = extra.split_first() {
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
        if let [policy, tree, repository @ ..] = tools {
            let tree = Path::new(tree).canonicalize()?;
            if tree.starts_with(&root)
                || root.starts_with(&tree)
                || tree.starts_with(&fixture)
                || fixture.starts_with(&tree)
            {
                return Err("tool tree must be separate from the guest root and stage".into());
            }
            let tool_dirs = [
                tree.join("usr").canonicalize()?,
                tree.join("lib").canonicalize()?,
            ];
            for (name, path) in ["usr", "lib"].into_iter().zip(&tool_dirs) {
                let tag = format!("pvisor-tools-{name}");
                if path.starts_with(&root)
                    || root.starts_with(path)
                    || path.starts_with(&fixture)
                    || fixture.starts_with(path)
                {
                    return Err("tool mount must be separate from the guest root and stage".into());
                }
                match policy.as_str() {
                    "--immutable-tools" => vm.immutable_cached_filesystem(&tag, path)?,
                    "--live-tools" => vm.read_only_filesystem(&tag, path)?,
                    _ => return Err("unknown tool share policy".into()),
                }
                shares.push(serde_json::json!({
                    "tag": tag, "path": format!("/{name}"), "read_only": true
                }));
            }
            if let [option, path] = repository {
                if option != "--private-repo" {
                    return Err("expected --private-repo TREE".into());
                }
                let path = Path::new(path).canonicalize()?;
                if path.starts_with(&root)
                    || root.starts_with(&path)
                    || path.starts_with(&fixture)
                    || fixture.starts_with(&path)
                    || tool_dirs
                        .iter()
                        .any(|dir| path.starts_with(dir) || dir.starts_with(&path))
                {
                    return Err(
                        "private repository must be separate from root, stage and tools".into(),
                    );
                }
                vm.filesystem_with_metadata_ttl(
                    "pvisor-git-metadata",
                    &path,
                    0,
                    std::time::Duration::from_secs(60),
                )?;
                shares.push(serde_json::json!({
                    "tag": "pvisor-git-metadata", "path": "/git-metadata", "read_only": false
                }));
            } else if !repository.is_empty() {
                return Err("expected --private-repo TREE".into());
            }
        } else if !tools.is_empty() {
            return Err("expected a tool share policy and directory".into());
        }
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
