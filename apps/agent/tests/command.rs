#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn executable(path: &Path, script: &str) {
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn codex_help_never_builds_or_runs_an_agent() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        &["codex", "--help"][..],
        &["codex", "-h"],
        &["help", "codex"],
        &["delegate", "codex", "--help"],
        &["delegate", "codex"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pvisor-agent"))
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("PVISOR_DOCKER_HOME", root.path().join("docker"))
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if args == ["delegate", "codex"] { 2 } else { 0 }),
            "{output:?}"
        );
        let help = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        let usage = if args[0] == "delegate" {
            "Usage: pvisor agent delegate codex"
        } else {
            "Usage: pvisor agent codex"
        };
        assert!(
            help.contains(usage) && !help.contains("Building "),
            "{help}"
        );
        assert!(root.path().read_dir().unwrap().next().is_none());
    }
}

#[test]
fn native_and_delegated_commands_use_the_adjacent_runtime() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let project = root.join("some project");
    fs::create_dir(&project).unwrap();
    let agent = root.join("pvisor-agent");
    fs::copy(env!("CARGO_BIN_EXE_pvisor-agent"), &agent).unwrap();
    let runtime = root.join("pvisor");
    executable(&project.join("pvisor"), "#!/bin/sh\nexit 99\n");
    let run = |args: &[&str]| {
        Command::new(&agent)
            .current_dir(&project)
            .env("HOME", &root)
            .env("PATH", &project)
            .env("PVISOR_PLUGIN_BINARY", project.join("pvisor"))
            .args(args)
            .output()
            .unwrap()
    };
    assert_eq!(run(&["codex"]).status.code(), Some(1));
    executable(
        &runtime,
        "#!/bin/sh\ncase $1 in image) exit 1;; build) test -s \"$6/Dockerfile\";; run) printf '%s\\n' \"$@\"; exit 42;; *) exit 99;; esac\n",
    );
    let out = run(&["codex", "--", "--help"]);
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    let args = String::from_utf8(out.stdout).unwrap();
    assert!(args.contains(&format!("{0}:/workspace{0}:rw\n", project.display())));
    assert!(args.contains("pvisor-codex-home:/root/.codex\n"));
    assert!(args.ends_with("\n--help\n"));
    let out = run(&["project-image"]);
    assert_eq!(out.stdout, b"null\n");
    executable(
        &project.join("node"),
        r#"#!/bin/sh
test -f "$1" && test -f "${1%/*}/mcp.mjs" || exit 99
shift
printf '%s\n' "$PVISOR_PLUGIN_BINARY" "$@"
exit 43
"#,
    );
    for (args, expected) in [
        (
            vec!["delegate", "codex", "--image", "my:image", "a b"],
            "--image\nmy:image\n--\na b\n",
        ),
        (vec!["delegate", "codex", "--history"], "--history\n"),
        (
            vec!["delegate", "codex", "--review", "id"],
            "--review\nid\n",
        ),
        (vec!["delegate", "codex", "--resume"], "--resume\n\n"),
        (vec!["project-image"], "--onboard\n"),
    ] {
        let out = run(&args);
        assert_eq!(out.status.code(), Some(43), "{out:?}");
        assert_eq!(
            out.stdout,
            format!("{}\n{expected}", runtime.display()).as_bytes()
        );
    }
}
