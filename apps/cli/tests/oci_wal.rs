//! Linux/KVM acceptance for the product's implicit kernel and stage choice.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::{fs, path::PathBuf, process::Command};

#[test]
fn workspace_preflight_and_strict_rejection_need_no_image() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("project");
    fs::create_dir(&source).unwrap();
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .current_dir(temp.path())
            .env("HOME", temp.path())
            .env("PVISOR_DOCKER_HOME", temp.path().join("store"))
            .args(args)
            .output()
            .unwrap()
    };
    let doctor = || invoke(&["doctor", "--workspace", "project", "--json"]);
    let eligible = doctor();
    assert!(eligible.status.success(), "{eligible:?}");
    fs::File::create(source.join("big"))
        .unwrap()
        .set_len((64 << 20) + 1)
        .unwrap();
    let blocked = doctor();
    assert_eq!(blocked.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&blocked.stdout).unwrap();
    assert_eq!(report["workspace"]["status"], "unavailable");
    assert_eq!(report["workspace"]["scan"]["bytes"], (64 << 20) + 1);
    assert_eq!(report["workspace"]["scan"]["largest"][0][0], "big");
    let run = invoke(&[
        "run",
        "--versioned",
        "-v",
        "./project:/work:stage",
        "absent:local",
        "true",
    ]);
    assert_eq!(run.status.code(), Some(125));
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("64 MiB"),
        "{run:?}"
    );
}

#[test]
#[ignore = "requires Linux KVM, FUSE, embedded RNGK and PVISOR_DOCKER_TEST_ROOTFS with /bin/sh and /bin/sync"]
fn saved_workspace_recovers_a_superseded_file_without_mutating_the_stage() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("app"), "original").unwrap();
    fs::write(project.join("keep"), "stable").unwrap();
    fs::write(
        dir.join("vm.toml"),
        "[run]\nexecutor='vm'\nstdio='capture'\n",
    )
    .unwrap();
    let root = std::env::var("PVISOR_DOCKER_TEST_ROOTFS").unwrap();
    let run = |args: &[&str], success: bool| {
        let output = Command::new("timeout")
            .args(["60", env!("CARGO_BIN_EXE_pvisor")])
            .args(args)
            .current_dir(&project)
            .env("HOME", &dir)
            .env("PVISOR_RUN_HOME", dir.join("runs"))
            .env("PVISOR_DOCKER_HOME", dir.join("docker"))
            .env("PVISOR_GUEST_KERNEL", "rust-native")
            .env_remove("PVISOR_STAGE_BACKEND")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if success { 0 } else { 1 }),
            "{args:?}: {output:?}"
        );
        String::from_utf8(output.stdout).unwrap()
    };
    run(
        &[
            "run",
            "--config",
            "../vm.toml",
            "--stage",
            "../stage",
            "--rootfs",
            &root,
            "--",
            "/bin/sh",
            "-ec",
            "echo working >app; /bin/sync; echo broken >app",
        ],
        true,
    );
    fs::write(project.join("keep"), "changed later").unwrap();
    let history: serde_json::Value =
        serde_json::from_str(&run(&["history", "../stage", "--json"], true)).unwrap();
    assert_eq!(history["versions"].as_array().unwrap().len(), 3);
    let diff = run(
        &["review", "../stage", "--from", "v2", "--to", "v3", "--diff"],
        true,
    );
    assert!(diff.contains("-working\n+broken"), "{diff}");
    let files = run(
        &[
            "inspect", "--files", "../stage", "--at", "v2", "--", "cat", "app", "keep",
        ],
        true,
    );
    assert_eq!(files, "working\nstable");
    run(
        &[
            "export", "../stage", "--at", "v2", "--path", "app", "-o", "../saved",
        ],
        true,
    );
    assert_eq!(fs::read(dir.join("saved/files/app")).unwrap(), b"working\n");
    for path in ["../app", "/etc/passwd", "missing"] {
        run(
            &[
                "export",
                "../stage",
                "--at",
                "v2",
                "--path",
                path,
                "-o",
                "../invalid",
            ],
            false,
        );
        assert!(!dir.join("invalid").exists());
    }
    assert_eq!(fs::read(project.join("app")).unwrap(), b"original");
    assert_eq!(
        run(
            &["inspect", "--files", "../stage", "--", "cat", "app"],
            true
        ),
        "broken\n"
    );
    assert!(run(&["review", "../stage", "--history"], true).contains("0 committed"));
}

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
        let history = invoke()
            .arg("history")
            .arg(&stage)
            .arg("--json")
            .output()
            .unwrap();
        assert!(history.status.success(), "{history:?}");
        let history: serde_json::Value = serde_json::from_slice(&history.stdout).unwrap();
        assert_eq!(history["storage"]["available"], !native);
        if native {
            assert_eq!(history["storage"]["reason"], "PVISOR_STAGE_BACKEND=native");
            assert_eq!(history["versions"], serde_json::json!([]));
        } else {
            assert_eq!(history["versions"][0]["id"], "v1");
            let review = invoke()
                .arg("review")
                .arg(&stage)
                .args(["--at", "v2", "--diff"])
                .output()
                .unwrap();
            assert!(review.status.success(), "{review:?}");
            assert!(String::from_utf8_lossy(&review.stdout).contains("+edit"));
        }
        assert_eq!(fs::read(project.join("input")).unwrap(), b"before");
        let apply = invoke()
            .arg("apply")
            .arg(&stage)
            .arg("--path=input")
            .output()
            .unwrap();
        assert!(apply.status.success(), "{apply:?}");
        assert_eq!(fs::read(project.join("input")).unwrap(), b"edit\n");
        let cleaned = invoke()
            .arg("history")
            .arg(&stage)
            .arg("--json")
            .output()
            .unwrap();
        assert!(cleaned.status.success(), "{cleaned:?}");
        let cleaned: serde_json::Value = serde_json::from_slice(&cleaned.stdout).unwrap();
        assert_eq!(cleaned["storage"]["available"], false);
        assert_eq!(cleaned["versions"], serde_json::json!([]));
        fs::write(project.join("input"), "before").unwrap();
    }
}

#[test]
#[ignore = "requires KVM, the RNGK bundle and PVISOR_DOCKER_TEST_ROOTFS containing sh, cat, sleep and sync"]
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
    run(
        &[
            "run",
            "--name",
            "edit",
            "--network",
            "none",
            "-v",
            "./project:/work:stage",
            "-w",
            "/work",
            "-e",
            "PARENT_ONLY=private",
            "wal:local",
            "/bin/sh",
            "-ec",
            "echo working >source; /bin/sync; echo broken >source",
        ],
        false,
        0,
    );
    assert!(run(&["review", "edit@2", "--diff"], false, 0).contains("+working"));
    run(&["history", "pin", "edit@2", "tested"], false, 0);
    run(&["history", "pin", "edit@3", "tested"], false, 1);
    let hints = run(&["history", "edit", "--pinned"], false, 0);
    for action in [
        "review edit@tested",
        "inspect --files edit@tested",
        "export edit@tested",
        "exec -it edit@tested",
    ] {
        assert!(hints.contains(action), "{hints}");
    }
    assert!(!hints.contains("edit@latest") && !hints.contains("edit@1 "));
    assert!(run(&["review", "edit@tested", "--diff"], false, 0).contains("+working"));
    assert!(run(&["history", "edit", "--applied"], false, 0).contains("0 committed"));
    run(
        &[
            "run",
            "--versioned",
            "--network",
            "none",
            "-v",
            "./project:/work:stage",
            "wal:local",
            "/bin/sh",
            "-c",
            "exit 0",
        ],
        true,
        125,
    );
    let live = tmp.path().join("live-project");
    fs::create_dir(&live).unwrap();
    fs::write(live.join("source"), "before\n").unwrap();
    run(
        &[
            "run",
            "--versioned",
            "-d",
            "--name",
            "live",
            "--network",
            "none",
            "-v",
            "./live-project:/work:stage",
            "-w",
            "/work",
            "wal:local",
            "/bin/sh",
            "-c",
            "for i in 1 2 3 4 5 6 7 8 9 10; do test -f done && { sleep 1; exit 0; }; sleep 1; done; exit 1",
        ],
        false,
        0,
    );
    run(
        &["exec", "live", "/bin/sh", "-c", "echo first >source"],
        false,
        0,
    );
    run(
        &["exec", "live", "/bin/sh", "-c", "echo good >source"],
        false,
        0,
    );
    run(&["history", "pin", "live", "stable"], false, 0);
    run(&["history", "pin", "live@2", "first"], false, 0);
    let hints = run(&["history", "live", "--pinned"], false, 0);
    assert!(
        hints.contains("review live@first")
            && hints.contains("review live@stable")
            && !hints.contains("@latest"),
        "{hints}"
    );
    let pinned: serde_json::Value =
        serde_json::from_str(&run(&["history", "live", "--pinned", "--json"], false, 0)).unwrap();
    assert_eq!(pinned["versions"].as_array().unwrap().len(), 2);
    run(&["history", "unpin", "live@first"], false, 0);
    assert!(run(&["status", "live"], false, 0).contains("state: running"));
    let active: serde_json::Value =
        serde_json::from_str(&run(&["history", "live", "--json"], false, 0)).unwrap();
    assert_eq!(active["live"], true);
    assert!(run(&["review", "live@stable", "--diff"], false, 0).contains("+good"));
    assert_eq!(
        run(
            &["exec", "--name", "during", "live@stable", "cat", "source"],
            false,
            0
        ),
        "good\n"
    );
    let review: serde_json::Value =
        serde_json::from_str(&run(&["review", "during@1", "--json"], false, 0)).unwrap();
    let preview: serde_json::Value = serde_json::from_str(&run(
        &["apply", "during@1", "--all", "--dry-run", "--json"],
        false,
        0,
    ))
    .unwrap();
    assert_eq!(review["from"], "original_project");
    assert_eq!(review["changes"][0]["path"], "source");
    assert_eq!(review["changes"], preview["selected"]);
    assert!(run(&["review", "during@1", "--diff"], false, 0).contains("-before\n+good"));
    assert!(run(&["review", "during@initial..latest", "--diff"], false, 0).contains("0 changes"));
    run(&["apply", "live@stable", "--all"], false, 1);
    assert_eq!(fs::read(live.join("source")).unwrap(), b"before\n");
    run(
        &[
            "exec",
            "live",
            "/bin/sh",
            "-c",
            "echo tested >source; /dev/pvisor-save tested || exit 2; echo bad >source; echo done >done",
        ],
        false,
        0,
    );
    assert_eq!(run(&["wait", "live"], false, 0).trim(), "0");
    let status = run(&["status", "live"], false, 0);
    assert!(
        status.contains("task: live") && status.contains("pvisor exec -it live@latest"),
        "{status}"
    );
    assert!(!status.contains("docker-staged-bind-owner") && !status.contains("upper:"));
    assert!(run(&["review", "live@2", "--diff"], false, 0).contains("+first"));
    assert!(run(&["review", "live@guest-tested", "--diff"], false, 0).contains("+tested"));
    assert_eq!(
        run(&["exec", "live@stable", "cat", "source"], false, 0),
        "good\n"
    );
    let plan: serde_json::Value = serde_json::from_str(&run(
        &[
            "apply",
            "live@guest-tested",
            "--dry-run",
            "--diff",
            "--path",
            "source",
            "--json",
        ],
        false,
        0,
    ))
    .unwrap();
    let approval = plan["approval_id"].as_str().unwrap();
    assert!(plan["diff"].as_str().unwrap().contains("+tested"));
    run(
        &[
            "apply",
            "live@latest",
            "--approved",
            approval,
            "--path",
            "source",
        ],
        false,
        3,
    );
    assert_eq!(fs::read(live.join("source")).unwrap(), b"before\n");
    run(
        &[
            "apply",
            "live@guest-tested",
            "--approved",
            approval,
            "--path",
            "source",
        ],
        false,
        0,
    );
    assert_eq!(fs::read(live.join("source")).unwrap(), b"tested\n");
    assert!(!live.join("done").exists());
    assert!(run(&["history", "live", "--applied"], false, 0).contains("1 committed"));
    let review = run(&["review", "live", "--diff"], false, 0);
    assert!(!review.contains("Satisfied source"), "{review}");
    assert!(run(&["review", "live@latest", "--diff"], false, 0).contains("+bad"));
    run(&["apply", "live@stable", "--all"], false, 3);
    assert_eq!(fs::read(live.join("source")).unwrap(), b"tested\n");
    assert!(run(&["review", "edit@2..3", "--diff"], false, 0).contains("-working\n+broken"));
    let shop = tmp.path().join("shop-project/src");
    fs::create_dir_all(&shop).unwrap();
    fs::write(shop.join("shipping.sh"), "wrong\n").unwrap();
    run(
        &[
            "run",
            "--versioned",
            "--name",
            "shop",
            "--network",
            "none",
            "-v",
            "./shop-project:/work:stage",
            "-w",
            "/work",
            "wal:local",
            "/bin/sh",
            "-ec",
            "echo fixed >src/shipping.sh; echo trace >debug.log; /bin/sync; echo error >rules.sh",
        ],
        false,
        0,
    );
    let proposal: serde_json::Value =
        serde_json::from_str(&run(&["review", "shop@2", "--json"], false, 0)).unwrap();
    assert_eq!(proposal["changes"].as_array().unwrap().len(), 2);
    run(&["apply", "shop@2", "--path", "src/shipping.sh"], false, 0);
    let summary = run(&["review", "shop", "--diff"], false, 0);
    assert!(
        summary.contains("2 pending; 1 already satisfied")
            && summary.contains("Satisfied src/shipping.sh"),
        "{summary}"
    );
    assert!(run(&["status", "shop"], false, 0).contains("2 pending, 1 already satisfied"));
    fs::write(shop.join("shipping.sh"), "other\n").unwrap();
    assert!(!run(&["review", "shop", "--diff"], false, 0).contains("Satisfied src/shipping.sh"));
    run(&["apply", "shop", "--all"], false, 3);
    run(&["review", "edit@2", "--at", "v3"], false, 1);
    run(&["exec", "--name", "invalid", "edit", "/bin/sh"], false, 1);
    run(&["exec", "--name", "invalid", "edit@2", "/bin/sh"], true, 1);
    assert_eq!(
        run(&["exec", "edit@initial", "cat", "source"], false, 0),
        "before"
    );
    assert_eq!(
        run(
            &["exec", "--name", "conflict", "edit@v2", "cat", "source"],
            false,
            0
        ),
        "working\n"
    );
    run(&["exec", "--name", "bad", "edit@999", "/bin/sh"], false, 1);
    let result = run(
        &[
            "exec",
            "--name",
            "retry",
            "edit@2",
            "/bin/sh",
            "-ec",
            "test -z \"$PARENT_ONLY\"; cat source; echo verified >result; exit 7",
        ],
        false,
        7,
    );
    assert_eq!(result, "working\n");
    assert_eq!(fs::read(work.join("source")).unwrap(), b"before");
    assert!(!work.join("result").exists());
    assert!(run(&["review", "edit", "--diff"], false, 0).contains("+broken"));
    let drop_stage = |name: &str| {
        let result: serde_json::Value =
            serde_json::from_str(&run(&["review", name, "--json"], false, 0)).unwrap();
        let dropped = run(
            &[
                "drop",
                name,
                "--reviewed",
                result["review_context"]["review_id"].as_str().unwrap(),
            ],
            false,
            0,
        );
        if name == "edit" {
            assert!(
                dropped.contains("history unpin edit@tested") && !dropped.contains("pvisor rm"),
                "{dropped}"
            );
        }
    };
    drop_stage("edit");
    assert!(run(&["review", "edit@tested", "--diff"], false, 0).contains("+working"));
    run(&["review", "edit@3"], false, 1);
    assert_eq!(
        run(&["exec", "edit@tested", "cat", "source"], false, 0),
        "working\n"
    );
    run(&["rm", "edit"], false, 1);
    run(&["history", "unpin", "edit@tested"], false, 0);
    run(&["review", "edit@tested"], false, 1);
    run(&["rm", "edit"], false, 0);
    assert!(run(&["history", "retry"], false, 0).contains("Started from edit@2"));
    let review = run(&["review", "retry", "--diff"], false, 0);
    assert!(
        review.contains("+working") && review.contains("+verified"),
        "{review}"
    );
    assert_eq!(
        run(
            &[
                "exec",
                "--name",
                "again",
                "retry@latest",
                "/bin/sh",
                "-ec",
                "cat source result; echo final >source"
            ],
            false,
            0
        ),
        "working\nverified\n"
    );
    drop_stage("retry");
    run(&["history", "pin", "again@latest", "final"], false, 0);
    run(&["apply", "again", "--all"], false, 0);
    assert_eq!(
        run(&["exec", "again@final", "cat", "source"], false, 0),
        "final\n"
    );
    run(&["history", "unpin", "again@final"], false, 0);
    assert_eq!(fs::read(work.join("source")).unwrap(), b"final\n");
    assert_eq!(fs::read(work.join("result")).unwrap(), b"verified\n");
    run(&["apply", "conflict", "--all"], false, 3);
    assert_eq!(fs::read(work.join("source")).unwrap(), b"final\n");
    drop_stage("conflict");
    fs::remove_file(work.join("result")).unwrap();
    fs::write(work.join("source"), "before").unwrap();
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
        let history: serde_json::Value =
            serde_json::from_str(&run(&["history", name, "--json"], false, 0)).unwrap();
        assert_eq!(history["storage"]["available"], !native);
        if !native {
            assert!(
                run(
                    &["review", name, "--from", "v1", "--to", "v2", "--diff"],
                    false,
                    0
                )
                .contains("+edit")
            );
            run(&["review", name, "--at", "v999"], false, 1);
        }
        run(&["apply", name, "--path", "source"], false, 0);
        assert_eq!(fs::read(work.join("source")).unwrap(), b"edit\n");
        let review: serde_json::Value =
            serde_json::from_str(&run(&["review", name, "--json"], false, 0)).unwrap();
        let id = review["review_context"]["review_id"].as_str().unwrap();
        if !native {
            let recovered = format!("{name}-recovered");
            run(
                &[
                    "export", name, "--at", "v1", "--path", "source", "-o", &recovered,
                ],
                false,
                0,
            );
            let path = tmp.path().join(&recovered).join("files/source");
            assert_eq!(fs::read(&path).unwrap(), b"before");
            run(
                &[
                    "export", name, "--at", "v2", "--path", "source", "-o", &recovered,
                ],
                false,
                1,
            );
            assert_eq!(fs::read(&path).unwrap(), b"before");
        }
        run(&["drop", name, "--reviewed", id], false, 0);
        assert!(!work.join("tmp").exists());
        fs::write(work.join("source"), "before").unwrap();
    }
}
