//! Disposable, offline RNGK + LSM probes. See the crate README for the guest builds.
#[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
fn main() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use pvisor_init::api::{CONFIG_PATH, GuestConfig};
    use pvisor_overlay_core::{OverlayCore, stage::lsm::LsmStage};
    use pvisor_vm::api::{
        GuestKernel, RuntimeSupport, VmBuilder, VmConfig, VmConfiguration, VmPlatform, VmRuntime,
        VmShape,
    };
    use std::{env, fs, os::unix::fs::symlink, path::PathBuf, process::Command, time::Instant};

    VmPlatform::init_logging("error,init_or_kernel=debug,native_panic=debug");
    let mut args = env::args_os().skip(1);
    let payload = args.next().context("expected a static guest executable")?;
    let mode = args.next().unwrap_or_default();
    let mode = mode.to_str().context("invalid mode")?;
    ensure!(
        matches!(
            mode,
            "" | "--check"
                | "--stress"
                | "--compat"
                | "compat"
                | "--fail-save"
                | "write"
                | "verify"
                | "original"
                | "fail-save"
        ),
        "invalid mode"
    );
    let child = matches!(
        mode,
        "write" | "verify" | "original" | "fail-save" | "compat"
    );
    let work = tempfile::tempdir()?;
    let store_dir = if child {
        PathBuf::from(args.next().context("missing private store")?)
    } else {
        work.path().to_owned()
    };
    let dir = store_dir.as_path();
    let compat = matches!(mode, "--compat" | "compat");
    let count = args
        .next()
        .map(|n| n.to_string_lossy().parse::<usize>())
        .transpose()?
        .unwrap_or(if compat { 1 } else { 128 });
    if compat {
        ensure!((1..=4).contains(&count), "expected 1..4 vCPUs");
    } else {
        ensure!((2..=2048).contains(&count), "expected 2..2048 files");
    }
    let filter = args.next();
    ensure!(
        (compat || filter.is_none()) && args.next().is_none(),
        "unexpected probe arguments"
    );
    let root = work.path().join("root");
    fs::create_dir_all(root.join("etc"))?;
    fs::write(root.join("etc/hosts"), b"127.0.0.1 localhost\n")?;
    fs::copy(&payload, root.join("probe"))?;
    let receipt = dir.join("receipt");
    let base_file = dir.join("base");
    let tip = if child {
        serde_json::from_slice(&fs::read(if mode == "verify" {
            &receipt
        } else {
            &base_file
        })?)?
    } else {
        let lower = dir.join("lower");
        let upper = dir.join("upper");
        fs::create_dir_all(lower.join("cache"))?;
        fs::create_dir(&upper)?;
        fs::write(lower.join("data"), [42; 8193])?;
        fs::hard_link(lower.join("data"), lower.join("alias"))?;
        fs::write(lower.join("removed"), b"private")?;
        fs::write(lower.join("cache/old"), b"private")?;
        symlink("version", lower.join("current"))?;
        let modified = std::time::UNIX_EPOCH + std::time::Duration::new(1_234_567_890, 6789);
        fs::File::open(&lower)?.set_modified(modified)?;
        fs::File::open(&upper)?.set_modified(modified)?;
        let core =
            OverlayCore::open_existing(vec![lower.clone()], upper.clone(), None, vec![], None)?;
        let mut store = LsmStage::create_segmented(dir)?;
        let genesis = store.head();
        let tree = store.capture_tree(&core)?;
        let base = store.compact_range(genesis, tree)?;
        fs::write(upper.join("version"), b"first")?;
        fs::write(upper.join(".wh.removed"), b"")?;
        let first = store.capture_delta(base, &core)?;
        drop(core);
        let next = dir.join("next");
        fs::create_dir_all(next.join("cache"))?;
        fs::write(next.join("cache/.wh..wh..opq"), b"")?;
        fs::write(next.join("cache/new"), b"fresh")?;
        fs::write(next.join("version"), b"second")?;
        let core =
            OverlayCore::open_existing(vec![lower.clone()], next.clone(), None, vec![], None)?;
        let tip = store.capture_delta(first, &core)?;
        drop(core);
        drop(store);
        for path in [lower, upper, next] {
            fs::remove_dir_all(path)?;
        }
        tip
    };
    if mode == "--compat" {
        use pvisor_overlay_core::stage::lsm::UpperEntry;
        use std::path::Path;
        let original = b"left:old:right";
        let base = {
            let mut store = LsmStage::open(dir, tip)?;
            let mut directory = store
                .metadata(tip, Path::new(""))?
                .context("missing root")?;
            directory.uid = 0;
            directory.gid = 0;
            directory.mode = 0o041777;
            let mut file = store
                .metadata(tip, Path::new("version"))?
                .context("missing file")?;
            file.uid = 123;
            file.gid = 456;
            file.mode = 0o100640;
            file.size = original.len() as u64;
            let entries = ["", "work", "image-tmp"].map(|name| UpperEntry {
                path: Path::new(name),
                metadata: Some(directory.clone()),
                data: &[],
                opaque: false,
            });
            store.publish_upper(
                tip,
                tip,
                entries.into_iter().chain([UpperEntry {
                    path: Path::new("copy-up-source"),
                    metadata: Some(file),
                    data: original,
                    opaque: false,
                }]),
            )?
        };
        fs::write(&base_file, serde_json::to_vec(&base)?)?;
        let private = tempfile::tempdir_in(dir)?;
        let result = Command::new(env::current_exe()?)
            .arg(payload)
            .arg("compat")
            .arg(dir)
            .arg(count.to_string())
            .args(filter.as_ref())
            .env("TMPDIR", private.path())
            .env("PVISOR_RNGK_SYSCALL_PROFILE", "1")
            .output()?;
        let output = std::str::from_utf8(&result.stdout)?;
        print!("{output}");
        if !result.status.success() {
            eprint!("{}", String::from_utf8_lossy(&result.stderr));
        }
        ensure!(
            result.status.success() && output.lines().last() == Some("LINUX_COMPAT_OK"),
            "compat VM: {}",
            result.status
        );
        let last = serde_json::from_slice(&fs::read(&receipt).context("missing compat receipt")?)?;
        let store = LsmStage::open(dir, last)?;
        ensure!(
            store.latest() == last && store.parent(last)? == Some(base),
            "invalid compat receipt"
        );
        let source = Path::new("copy-up-source");
        ensure!(
            store.read(base, source)?.as_deref() == Some(original),
            "base changed"
        );
        if output.lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .is_ok_and(|row| row["id"] == "virtiofs/root/copy-up-file")
        }) {
            ensure!(
                store.read(last, source)?.as_deref() == Some(b"left:NEW:right"),
                "copy-up not recovered"
            );
        }
        eprintln!("compat recovered={} base={}", last.number(), base.number());
        return Ok(());
    }
    if mode == "--stress" || mode == "--fail-save" {
        fs::write(&base_file, serde_json::to_vec(&tip)?)?;
        let steps: &[&str] = if mode == "--stress" {
            &["write", "verify", "original"]
        } else {
            &["fail-save", "original"]
        };
        for &step in steps {
            let private = tempfile::tempdir_in(dir)?;
            let now = Instant::now();
            let result = Command::new(env::current_exe()?)
                .arg(&payload)
                .arg(step)
                .arg(dir)
                .arg(count.to_string())
                .env("TMPDIR", private.path())
                .output()?;
            let elapsed = now.elapsed();
            if step == "fail-save" {
                ensure!(
                    result.status.code() == Some(125)
                        && String::from_utf8_lossy(&result.stderr)
                            .contains("injected-save-failure"),
                    "did not fail closed: {} {}",
                    result.status,
                    String::from_utf8_lossy(&result.stderr)
                );
                ensure!(!receipt.try_exists()?, "unexpected acknowledgement");
                continue;
            }
            if !result.status.success() {
                eprint!("{}", String::from_utf8_lossy(&result.stderr));
            }
            let output = String::from_utf8_lossy(&result.stdout);
            ensure!(
                result.status.success() && output.contains("rngk-stage-ok"),
                "{step}: {} {output}",
                result.status
            );
            println!(
                "{step} elapsed_us={} {}",
                elapsed.as_micros(),
                output.trim()
            );
        }
        if mode == "--fail-save" {
            let store = LsmStage::open(dir, tip)?;
            ensure!(
                store.latest().number() > tip.number()
                    && store.parent(store.latest())? == Some(tip),
                "expected durable but unacknowledged revision"
            );
            println!("rngk-save-failure-ok");
            return Ok(());
        }
        let last = serde_json::from_slice(&fs::read(&receipt)?)?;
        let store = LsmStage::open(dir, last)?;
        ensure!(
            store.latest() == last && store.parent(last)? == Some(tip),
            "receipt mismatch"
        );
        println!(
            "recovered={} base={} segment_bytes={}",
            last.number(),
            tip.number(),
            fs::metadata(dir.join("workspace/1.seg"))?.len()
        );
        return Ok(());
    }

    let mut vm = VmBuilder::from_config(VmConfig {
        kernel: GuestKernel::RustNative,
        shape: VmShape {
            cpus: if compat { count as u8 } else { 1 },
            memory_mib: 256,
        },
    })?;
    vm.filesystem("/dev/root", &root, 0)?;
    vm.task_stdio(-1, 1, 2)?;
    let fail = mode == "fail-save";
    let mut guest = GuestConfig {
        argv: vec![
            "/probe".into(),
            if fail { "write" } else { mode }.into(),
            count.to_string(),
        ],
        cwd: "/".into(),
        stdio_ports: Some([false, true, true]),
        ..Default::default()
    };
    if compat {
        for name in ["work", "image-tmp", "copy-up-source"] {
            symlink(format!("/pvisor-stage/{name}"), root.join(name))?;
        }
        for name in ["dev", "proc", "sys", "tmp", "readonly"] {
            fs::create_dir(root.join(name))?;
        }
        let readonly = work.path().join("readonly");
        fs::create_dir(&readonly)?;
        vm.read_only_filesystem("readonly", &readonly)?;
        guest.shares.push(pvisor_init::api::GuestShare {
            tag: "readonly".into(),
            path: "/readonly".into(),
            read_only: true,
        });
        guest.argv = ["/probe", "probe", "rngk", "--staged", "--verify"]
            .map(String::from)
            .into();
        if let Some(filter) = filter {
            guest.argv.extend([
                "--filter".into(),
                filter
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("invalid filter"))?,
            ]);
        }
    }
    let writable = mode == "write" || fail || compat;
    if writable {
        pvisor::attach_writable_stage(
            &mut vm,
            &mut guest,
            dir,
            tip,
            tip,
            work.path(),
            move |revision| {
                if fail {
                    eprintln!("injected-save-failure");
                    return Err(std::io::Error::other("injected receipt failure"));
                }
                pvisor_core::persistence::Persistence::atomic_write(
                    &receipt,
                    &serde_json::to_vec(&revision)?,
                    0o600,
                )
                .map_err(std::io::Error::other)
            },
        )?;
    } else {
        pvisor::attach_stage_pack(&mut vm, &mut guest, pvisor::StagePack::open(dir, tip)?, dir)?;
    }
    ensure!(guest.mounts.len() == 1 && guest.mounts[0].read_only != writable);
    vm.virtual_file(
        "/dev/root",
        CONFIG_PATH,
        serde_json::to_vec(&guest)?,
        0o400,
        true,
    )?;
    if mode == "--check" {
        println!("rngk-stage-configured revision={}", tip.number());
        return Ok(());
    }
    vm.on_exit(Box::new(move || drop(work)))?;
    vm.run(|_| Ok(()))?;
    anyhow::bail!("VM returned without an authenticated exit")
}

#[cfg(not(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64")))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("requires Linux x86-64 with --features lsm-stage")
}
