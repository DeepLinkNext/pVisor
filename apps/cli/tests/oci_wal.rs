//! Linux/KVM acceptance for the product's implicit kernel and stage choice.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::{fs, path::PathBuf, process::Command};

#[test]
#[ignore = "requires KVM, embedded RNGK and PVISOR_DOCKER_TEST_ROOTFS containing /bin/sh and /bin/cat"]
fn configured_rngk_session_uses_workspace_wal_without_an_oci_bind() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("input"), "before").unwrap();
    let config = root.join("vm.toml");
    fs::write(&config, "[run]\nexecutor='vm'\nstdio='capture'\n").unwrap();
    let image = PathBuf::from(std::env::var_os("PVISOR_DOCKER_TEST_ROOTFS").unwrap())
        .canonicalize()
        .unwrap();
    for (name, native, ring) in [
        ("default", false, None),
        ("orphan-ring", false, Some("0")),
        ("native", true, None),
    ] {
        let stage = root.join(name);
        let invoke = || {
            let mut cmd = Command::new("timeout");
            cmd.args(["60", env!("CARGO_BIN_EXE_pvisor")])
                .current_dir(&project)
                .env("HOME", &root)
                .env("PVISOR_RUN_HOME", root.join("runs"))
                .env("PVISOR_DOCKER_HOME", root.join("docker"))
                .env("PVISOR_GUEST_KERNEL", "rust-native")
                .env_remove("PVISOR_DIAG_NATIVE_DIRECT_INET")
                .env_remove("PVISOR_DIAG_NATIVE_DIRECT_RING")
                .env_remove("PVISOR_STAGE_BACKEND");
            if let Some(path) = ring {
                cmd.env("PVISOR_DIAG_NATIVE_DIRECT_RING", path);
            }
            if native {
                cmd.env("PVISOR_STAGE_BACKEND", "native");
            }
            cmd
        };
        let result = invoke()
            .args(["run", "--config"])
            .arg(&config)
            .arg("--stage")
            .arg(&stage)
            .arg("--rootfs")
            .arg(&image)
            .args([
                "--",
                "/bin/sh",
                "-ec",
                "/bin/cat /proc/mounts; echo edit >input",
            ])
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let receipt: serde_json::Value =
            serde_json::from_slice(&fs::read(stage.join("completion.json")).unwrap()).unwrap();
        let mounts = receipt["result"]["output"]["stdout"].as_str().unwrap();
        let kind = if native { "virtiofs" } else { "overlay" };
        assert!(
            mounts.contains(&format!(" {} {kind} ", project.display())),
            "{mounts}"
        );
        assert_eq!(stage.join("work/workspace-wal/reported").exists(), !native);
        assert_eq!(fs::read(project.join("input")).unwrap(), b"before");
        let apply = invoke()
            .arg("apply")
            .arg(&stage)
            .arg("--path=input")
            .output()
            .unwrap();
        assert!(apply.status.success(), "{apply:?}");
        assert_eq!(fs::read(project.join("input")).unwrap(), b"edit\n");
        fs::write(project.join("input"), "before").unwrap();
    }
}

#[test]
#[ignore = "requires KVM, the RNGK bundle and PVISOR_DOCKER_TEST_ROOTFS containing sh and cat"]
fn image_run_selects_workspace_wal_and_preserves_native_escape_hatch() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("store");
    let work = tmp.path().join("project");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("source"), "before").unwrap();
    let run = |args: &[&str], native: bool, code: i32| {
        let mut cmd = Command::new("timeout");
        cmd.args(["60", env!("CARGO_BIN_EXE_pvisor")])
            .args(args)
            .current_dir(tmp.path())
            .env("HOME", tmp.path())
            .env("PVISOR_DOCKER_HOME", &home)
            .env("PVISOR_IMAGE_STORE", home.join("images"))
            .env("PVISOR_RUN_HOME", tmp.path().join("runs"))
            .env_remove("PVISOR_GUEST_KERNEL")
            .env_remove("PVISOR_STAGE_BACKEND");
        if native {
            cmd.env("PVISOR_STAGE_BACKEND", "native");
        }
        let output = cmd.output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let root = PathBuf::from(std::env::var_os("PVISOR_DOCKER_TEST_ROOTFS").unwrap())
        .canonicalize()
        .unwrap();
    fs::write(tmp.path().join("Dockerfile"), "FROM scratch\nCOPY . /\n").unwrap();
    run(
        &[
            "build",
            "-f",
            tmp.path().join("Dockerfile").to_str().unwrap(),
            "-t",
            "wal:local",
            root.to_str().unwrap(),
        ],
        false,
        0,
    );
    for (name, native, device, code) in [
        ("wal", false, "overlay /work overlay ", 0),
        ("user125", false, "overlay /work overlay ", 125),
        ("native", true, "pvisor-volume-0 /work virtiofs ", 0),
    ] {
        let mounts = run(
            &[
                "run",
                "--name",
                name,
                "--network",
                "none",
                "-v",
                "./project:/work:stage",
                "wal:local",
                "/bin/sh",
                "-ec",
                &format!(
                    "cat /proc/mounts; echo edit >/work/source; echo ignore >/work/tmp; exit {code}"
                ),
            ],
            native,
            code,
        );
        assert!(
            mounts.lines().any(|line| line.starts_with(device)),
            "{mounts}"
        );
        assert_eq!(fs::read(work.join("source")).unwrap(), b"before");
        run(&["apply", name, "--path", "source"], false, 0);
        assert_eq!(fs::read(work.join("source")).unwrap(), b"edit\n");
        let review: serde_json::Value =
            serde_json::from_str(&run(&["review", name, "--json"], false, 0)).unwrap();
        let id = review["review_context"]["review_id"].as_str().unwrap();
        run(&["drop", name, "--reviewed", id], false, 0);
        assert!(!work.join("tmp").exists());
        fs::write(work.join("source"), "before").unwrap();
    }
}
