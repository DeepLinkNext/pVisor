//! Review presentation contracts, using persisted fixtures without a workload or model account.
#![cfg(unix)]

#[path = "../../../tests/execution_fixture.rs"]
mod execution_fixture;

use pvisor::{ChangeEntry, ChangeEntryType, ChangeKind, ExecutionBundle, ExecutionRecord};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

struct Fixture {
    root: tempfile::TempDir,
    record: ExecutionRecord,
    bundle: ExecutionBundle,
}

impl Fixture {
    fn new(workspace: Option<&Path>, target: &Path) -> Self {
        let root = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let stage = root.path().join("stage");
        fs::create_dir_all(stage.join("upper")).unwrap();
        let mut record =
            execution_fixture::record(&stage, "review-fixture", "review-execution", Some(target));
        record.owner_session_id = "review-session".into();
        record.agent = "fixture-agent".into();
        record.workspace = workspace.map(Path::to_owned);
        let bundle =
            ExecutionBundle::capture(&record, &execution_fixture::result(&record), false).unwrap();
        // Historical review has an inventory but no mutable overlay.
        record.overlay = None;
        Self {
            root,
            record,
            bundle,
        }
    }

    fn save(&self) {
        if self.record.state == pvisor::ExecutionRecordState::Unknown {
            self.record.write().unwrap();
            return;
        }
        let mut bundle = self.bundle.clone();
        bundle.safety.filesystem_changes_staged = bundle.filesystem.is_some();
        execution_fixture::publish(&self.record, Some(bundle));
    }

    fn review(&self, args: &[&str]) -> String {
        self.query("review", args)
    }

    fn query(&self, command: &str, args: &[&str]) -> String {
        self.save();
        let output = self.invoke(command, args);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn invoke(&self, command: &str, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .arg(command)
            .arg(self.record.stage_dir())
            .args(args)
            .env("PVISOR_RUN_HOME", self.root.path().join("runs"))
            .env("HOME", self.root.path())
            .current_dir(self.root.path())
            .output()
            .unwrap()
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.review(&["--json"])).unwrap()
    }

    fn workspace() -> (Self, std::path::PathBuf) {
        let mut fixture = Self::new(None, Path::new("/unused"));
        let workspace = fixture.root.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        fixture.record.workspace = Some(workspace.clone());
        fixture.filesystem().target = workspace.clone();
        fixture.enable_overlay();
        (fixture, workspace)
    }

    // Unlike query(), do not republish the original record between decisions.
    fn result(&self, command: &str, flags: &[&str]) -> Value {
        let output = self.invoke(command, &[&["--json"][..], flags].concat());
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn filesystem(&mut self) -> &mut pvisor::FilesystemSummary {
        self.bundle.filesystem.as_mut().unwrap()
    }

    fn changes(&mut self, paths: &[&str]) {
        let fs = self.filesystem();
        fs.changes = paths
            .iter()
            .map(|path| ChangeEntry {
                path: (*path).into(),
                path_bytes: None,
                kind: ChangeKind::Added,
                old_type: None,
                new_type: Some(ChangeEntryType::File),
                mode: Some(0o644),
                size_bytes: None,
            })
            .collect();
        fs.changed_files = paths.len();
    }

    fn seal_changes(&self) {
        let record = self.record.overlay.as_ref().unwrap();
        let journal = record.stage_dir.join("preimages");
        let changes = pvisor_overlay_core::apply::overlay_changes(
            record,
            std::slice::from_ref(&record.target),
        )
        .unwrap();
        let core = pvisor_overlay_core::OverlayCore::new_with_exclusions_and_preimages(
            vec![record.target.clone()],
            self.root.path().join("observations"),
            None,
            vec![],
            Some(journal.clone()),
        )
        .unwrap();
        for change in changes {
            core.observe_read(&change.relative_path()).unwrap();
        }
        drop(core);
        pvisor_overlay_core::stage::seal(record.upper.path(), &journal).unwrap();
    }

    fn enable_overlay(&mut self) {
        let stage = self.record.stage_dir();
        let target = &self.bundle.filesystem.as_ref().unwrap().target;
        self.record.overlay = Some(execution_fixture::overlay(
            &stage,
            &self.record.session_id,
            target,
            1,
        ));
    }
}

fn project_diff(text: &str) -> &str {
    text.split_once("Project diff (environment changes: use review --json)\n")
        .unwrap()
        .1
        .split_once("\nExperimental environment changes")
        .unwrap()
        .0
}

#[test]
fn status_shows_one_id_even_when_recorded_ids_differ() {
    let fixture = Fixture::new(None, Path::new("/"));
    let text = fixture.query("status", &[]);
    let ids: Vec<_> = text
        .lines()
        .filter_map(|line| line.strip_prefix("id: "))
        .collect();
    assert_eq!(ids, ["review-fixture"]);
    assert!(!text.lines().any(|line| line.starts_with("session: ")));

    let json: Value = serde_json::from_str(&fixture.query("status", &["--json"])).unwrap();
    assert_eq!(json["run"]["run_id"], "review-fixture");
    assert_eq!(json["run"]["session_id"], "review-session");
}

#[test]
fn root_stage_partitions_by_components_and_preserves_every_bundle_field() {
    let mut fixture = Fixture::new(Some(Path::new("/home/agent/project")), Path::new("/"));
    fixture.changes(&[
        "home/agent/project/src/main.rs",
        "home/agent/project/target/generated",
        "home/agent/project/.cache/build",
        "home/agent/project-other/not-project",
        "etc/config",
        "var/lib/packages",
    ]);
    let reviewed = fixture.json();
    for (key, value) in serde_json::to_value(&fixture.bundle)
        .unwrap()
        .as_object()
        .unwrap()
    {
        assert_eq!(&reviewed[key], value, "changed Bundle field {key}");
    }
    assert_eq!(reviewed["handoff"]["schema_version"], 1);
    assert_eq!(
        reviewed["schema_version"],
        pvisor::EXECUTION_BUNDLE_SCHEMA_VERSION
    );
    assert_eq!(reviewed["handoff"]["project_root"], "/home/agent/project");
    assert_eq!(reviewed["handoff"]["project_prefix"], "home/agent/project");
    assert_eq!(reviewed["handoff"]["counts"]["project"], 3);
    assert_eq!(reviewed["handoff"]["counts"]["environment"], 3);
    let text = fixture.review(&[]);
    let headings = [
        "outcome:",
        "Project results",
        "Experimental environment changes",
        "Safety boundary",
        "Next:",
    ];
    for pair in headings.windows(2) {
        assert!(
            text.find(pair[0]).unwrap() < text.find(pair[1]).unwrap(),
            "{text}"
        );
    }
    assert!(
        !text.contains("etc/config"),
        "environment manifest leaked into default text"
    );
    assert!(text.contains("not a safety certification"));
    assert!(text.contains("3 project changes; 3 environment; 0 unclassified"));
    let details = fixture.review(&["--details"]);
    assert!(
        details.contains("environment Added etc/config"),
        "{details}"
    );
    assert!(!text.contains("sudo"));
    assert!(text.contains("Historical evidence only"));
    assert!(!text.contains("pvisor drop"));
    assert!(!text.contains("pvisor apply"));
}

#[test]
fn missing_root_relative_or_mismatched_workspace_is_unavailable_not_empty() {
    for workspace in [
        None,
        Some(Path::new("/")),
        Some(Path::new("relative/project")),
        Some(Path::new("/home/../project")),
    ] {
        let mut fixture = Fixture::new(workspace, Path::new("/"));
        fixture.changes(&["etc/config"]);
        let reviewed = fixture.json();
        assert_eq!(reviewed["handoff"]["classification_available"], false);
        assert_eq!(reviewed["handoff"]["counts"]["project"], Value::Null);
        assert_eq!(reviewed["handoff"]["counts"]["unclassified"], 1);
        assert_eq!(reviewed["handoff"]["non_root_export_available"], false);
    }
    let fixture = Fixture::new(Some(Path::new("/project")), Path::new("/other"));
    assert_eq!(fixture.json()["handoff"]["counts"]["project"], Value::Null);
}

#[test]
fn incomplete_manifest_and_absent_filesystem_are_not_known_empty() {
    let mut fixture = Fixture::new(Some(Path::new("/project")), Path::new("/"));
    fixture.filesystem().changed_files = 2;
    assert_eq!(fixture.json()["handoff"]["classification_available"], false);
    fixture.bundle.filesystem = None;
    assert_eq!(fixture.json()["handoff"]["counts"]["project"], Value::Null);
}

#[test]
fn workspace_symlink_is_not_resolved_into_stage_control_paths() {
    let mut fixture = Fixture::new(None, Path::new("/"));
    let alias = fixture.root.path().join("project-alias");
    std::os::unix::fs::symlink(fixture.record.stage_dir().join("upper"), &alias).unwrap();
    fixture.record.workspace = Some(alias.clone());
    let backing = fixture.record.stage_dir().join("upper/control");
    fixture.changes(&[backing.strip_prefix("/").unwrap().to_str().unwrap()]);
    let reviewed = fixture.json();
    assert_eq!(reviewed["handoff"]["project_root"], json!(alias));
    assert_eq!(reviewed["handoff"]["counts"]["project"], 0);
    assert_eq!(reviewed["handoff"]["counts"]["environment"], 1);
}

#[test]
fn unsupported_entries_and_partial_outcomes_are_explicit() {
    let mut fixture = Fixture::new(Some(Path::new("/project")), Path::new("/"));
    fixture.changes(&[
        "project/link",
        "project/device",
        "project/replace",
        "project/opaque",
        "project/report",
    ]);
    let changes = &mut fixture.filesystem().changes;
    changes[0].new_type = Some(ChangeEntryType::Symlink);
    changes[1].new_type = Some(ChangeEntryType::Other);
    changes[2].kind = ChangeKind::TypeChanged;
    changes[3].kind = ChangeKind::Opaque;
    assert_eq!(
        fixture.json()["handoff"]["counts"]["unsupported_project"],
        4
    );
    for state in [
        pvisor_core::ExecutionState::Failed,
        pvisor_core::ExecutionState::Cancelled,
    ] {
        fixture.bundle.execution.state = state;
        assert_eq!(fixture.json()["handoff"]["partial_results"], true);
        assert!(fixture.review(&[]).contains("partial results may remain"));
    }
}

#[test]
fn vm_review_distinguishes_offline_device_evidence_from_a_request() {
    let mut fixture = Fixture::new(None, Path::new("/"));
    fixture.bundle.execution.executor = Some(pvisor_core::ExecutorIdentity {
        name: "vm".into(),
        kind: pvisor_core::ExecutorKind::VirtualMachine,
        isolation: pvisor_core::IsolationKind::VirtualMachine,
    });
    fixture.bundle.safety.host_process = false;
    fixture.bundle.orchestration.insert(
        "pvisor.orchestration.requested_overlaynet".into(),
        "off".into(),
    );
    let details = fixture.review(&["--details"]);
    assert!(details.contains("network: unknown"), "{details}");
    assert!(!details.contains("host network"));
    fixture.bundle.executor_observations.origin = pvisor_core::Origin::Backend;
    fixture.bundle.executor_observations.enforcement.record(
        pvisor_core::CapabilityDimension::Network,
        pvisor_core::EnforcementLevel::Unenforced,
        "vm-no-guest-nic",
    );
    for args in [&[][..], &["--details"][..]] {
        let text = fixture.review(args);
        assert!(text.contains("offline VM (no guest NIC)"), "{text}");
        assert!(!text.contains("non-bypassable enforcement"));
    }
    assert_eq!(fixture.json()["safety"]["network_non_bypassable"], false);
}

#[test]
fn root_stage_diff_contains_only_project_content_and_handoff_matches_platform() {
    let mut fixture = Fixture::new(
        Some(Path::new("/pvisor-review-fixture-project")),
        Path::new("/"),
    );
    let upper = fixture.record.stage_dir().join("upper");
    fs::create_dir_all(upper.join("pvisor-review-fixture-project/src")).unwrap();
    fs::create_dir_all(upper.join("pvisor-review-fixture-environment")).unwrap();
    fs::write(
        upper.join("pvisor-review-fixture-project/src/result"),
        "PROJECT_RESULT_MARKER\n",
    )
    .unwrap();
    fs::write(
        upper.join("pvisor-review-fixture-environment/package"),
        "ENVIRONMENT_MARKER\n",
    )
    .unwrap();
    fixture.enable_overlay();
    let text = fixture.review(&["--diff"]);
    assert!(text.contains("+PROJECT_RESULT_MARKER"), "{text}");
    assert!(!text.contains("ENVIRONMENT_MARKER"));
    let export_available = cfg!(target_os = "linux");
    assert_eq!(
        text.contains("--output NEWDIR --path=src"),
        export_available,
        "{text}"
    );
    assert_eq!(text.contains("pvisor export"), export_available, "{text}");
    assert_eq!(
        text.contains("Project handoff unavailable"),
        !export_available,
        "{text}"
    );
    assert!(!text.contains("pvisor apply"), "{text}");
    let reviewed = fixture.json();
    assert_eq!(
        reviewed["handoff"]["non_root_export_available"],
        export_available
    );
    assert!(
        reviewed["filesystem"]["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "pvisor-review-fixture-environment/package")
    );
}

#[test]
fn root_stage_recorded_apply_scope_does_not_override_platform_support() {
    let mut fixture = Fixture::new(None, Path::new("/"));
    let workspace = fixture.root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    fixture.record.workspace = Some(workspace.clone());
    fixture.record.project_apply_scope =
        Some(pvisor::session_service::ProjectApplyScope::capture(&workspace).unwrap());
    fixture
        .bundle
        .project_apply_scope
        .clone_from(&fixture.record.project_apply_scope);
    let relative = workspace.strip_prefix("/").unwrap().join("result");
    fixture.changes(&[relative.to_str().unwrap()]);
    let history = fixture.review(&[]);
    assert!(!history.contains("pvisor export"), "{history}");
    assert!(!history.contains("pvisor apply"), "{history}");
    fixture.enable_overlay();
    let file = fixture.record.stage_dir().join("upper").join(relative);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, "pending").unwrap();

    // This tests advisory guidance, not authorization: apply still revalidates
    // the launch contract, completion binding and source before writeback.
    let text = fixture.review(&["--details"]);
    let apply_available = cfg!(target_os = "linux");
    assert_eq!(text.contains("pvisor apply"), apply_available, "{text}");
    assert_eq!(
        text.contains("--path=result --dry-run --diff"),
        apply_available,
        "{text}"
    );
    assert_eq!(
        text.contains("interactive project picker"),
        apply_available,
        "{text}"
    );
    assert_eq!(
        text.contains("pvisor export"),
        cfg!(target_os = "linux"),
        "{text}"
    );
    assert!(text.contains("pvisor inspect --files"), "{text}");
    assert!(text.contains("pvisor drop"), "{text}");
}

#[test]
fn apply_json_diff_is_opt_in_scoped_bounded_and_revalidated() {
    let mut fixture = Fixture::new(None, Path::new("/unused"));
    let workspace = fixture.root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    fixture.record.workspace = Some(workspace.clone());
    fixture.filesystem().target = workspace.clone();
    let stage = fixture.record.stage_dir();
    let upper = stage.join("upper");
    fs::write(upper.join("chosen"), "chosen line\n".repeat(30_000)).unwrap();
    fs::write(upper.join("another"), "UNSELECTED\n").unwrap();
    fixture.enable_overlay();
    fixture.seal_changes();
    let review = fixture.json();
    let args = ["--path=chosen", "--dry-run", "--json"];
    let plain: Value = serde_json::from_str(&fixture.query("apply", &args)).unwrap();
    assert!(plain.get("diff").is_none());
    assert_eq!(plain["status"], "ready");
    assert_eq!(plain["plan"], review["review_context"]["review_id"]);
    let plan = plain["plan"].as_str().unwrap();
    let mut combined: Value = serde_json::from_str(
        &fixture.query("apply", &["--path=chosen", "--dry-run", "--diff", "--json"]),
    )
    .unwrap();
    let reordered: Value = serde_json::from_str(
        &fixture.query("apply", &["--path=chosen", "--dry-run", "--json", "--diff"]),
    )
    .unwrap();
    assert_eq!(combined, reordered);
    let diff = combined.as_object_mut().unwrap().remove("diff").unwrap();
    assert_eq!(
        combined
            .as_object_mut()
            .unwrap()
            .remove("diff_summary")
            .unwrap(),
        json!({"complete":false, "skipped_files":0, "truncated":true})
    );
    assert_eq!(combined, plain);
    assert_eq!(plain["selected"].as_array().unwrap().len(), 1);
    assert_eq!(plain["selected"][0]["path"], "chosen");
    assert_eq!(plain["remaining"]["in_scope"], 1);
    let text = diff.as_str().unwrap();
    assert!(text.contains("+chosen line"));
    assert!(text.ends_with("diff truncated at 262144 bytes\n"));
    assert!(text.len() <= 512 * 1024);
    assert!(!text.contains("UNSELECTED"));

    let help = fixture.invoke("apply", &["--help"]);
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("--diff") && !help.contains("--json-diff"));
    assert_eq!(
        fixture
            .invoke("apply", &["--path=chosen", "--json", "--diff"])
            .status
            .code(),
        Some(2)
    );
    for flags in [
        vec!["--path=chosen", "--json", "--json-diff"],
        vec!["--path=chosen", "--dry-run", "--json-diff"],
        vec!["--path=chosen", "--dry-run", "--json", "--json-diff"],
        vec![
            "--path=chosen",
            "--dry-run",
            "--json",
            "--diff",
            "--json-diff",
        ],
    ] {
        assert_eq!(fixture.invoke("apply", &flags).status.code(), Some(125));
    }
    fs::write(upper.join("another"), "CHANGED\n").unwrap();
    for preview in [true, false] {
        let mut flags = vec!["--path=chosen", "--json", "--reviewed", plan];
        if preview {
            flags.extend(["--dry-run", "--diff"]);
        }
        let stale = fixture.invoke("apply", &flags);
        assert_eq!(stale.status.code(), Some(3), "{stale:?}");
        let blocked: Value = serde_json::from_slice(&stale.stdout).unwrap();
        assert_eq!(blocked["status"], "blocked");
        assert!(blocked.get("diff").is_none());
    }
    assert!(!workspace.join("chosen").exists());
    assert!(!stage.join("apply-ledger.json").exists());
}

#[test]
fn compact_review_prioritizes_decisions_and_keeps_evidence_available() {
    let (fixture, _) = Fixture::workspace();
    fs::write(fixture.record.stage_dir().join("upper/report"), "ready\n").unwrap();
    fixture.seal_changes();
    let summary = fixture.review(&[]);
    assert!(summary.lines().count() <= 20, "{summary}");
    assert!(summary.contains("Added report") && summary.contains("--interactive --reviewed"));
    assert!(summary.contains("1 project change; 0 environment; 0 unclassified"));
    assert!(summary.contains("--details") && !summary.contains("projected env keys"));
    assert!(!summary.contains("--path=report --dry-run"));
    let details = fixture.review(&["--details", "--diff"]);
    for item in [
        "+ready",
        "projected env keys",
        "requested limits",
        "Bundle:",
    ] {
        assert!(details.contains(item), "{details}");
    }
    let manual = fixture.query("apply", &["--path", "report", "--dry-run"]);
    assert!(manual.contains("Selection ID: selection-v1:"));
    let preview = fixture.query(
        "apply",
        &["--path", "report", "--dry-run", "--diff", "--json"],
    );
    let preview: Value = serde_json::from_str(&preview).unwrap();
    assert_eq!(preview["diff_summary"]["complete"], true);
    assert!(preview["diff"].as_str().unwrap().contains("+ready"));
    assert!(manual.contains(preview["approval_id"].as_str().unwrap()));
    for i in 0..9 {
        fs::write(
            fixture.record.stage_dir().join(format!("upper/file-{i}")),
            "text",
        )
        .unwrap();
    }
    let stage = fixture.record.stage_dir();
    pvisor_overlay_core::stage::seal(&stage.join("upper"), &stage.join("preimages")).unwrap();
    let summary = fixture.review(&[]);
    assert!(summary.contains("10 project changes") && summary.contains("more project paths"));
    assert_eq!(summary.matches("  Added ").count(), 8);
    assert!(!summary.contains("pvisor drop "));
    let instruction = summary
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("pvisor review "))
        .unwrap();
    assert!(instruction.ends_with(" --files"));
    let files = fixture.review(&["--files"]);
    assert_eq!(files.matches("  Added ").count(), 10);
    assert!(files.contains("Added report") && files.contains("0 environment; 0 unclassified"));
    assert!(!files.contains("Next:") && !files.contains("projected env keys"));
    assert!(!files.contains("ready\n") && !files.contains(" --reviewed "));
    assert_eq!(
        fixture.review(&["--details"]).matches("  Added ").count(),
        10
    );
    assert_eq!(
        fixture.json()["filesystem"]["changes"]
            .as_array()
            .unwrap()
            .len(),
        10
    );
}

#[test]
fn interactive_discard_rejects_pipes_and_mixed_authority() {
    let (fixture, _) = Fixture::workspace();
    let candidate = fixture.record.stage_dir().join("upper/notes");
    fs::write(&candidate, "keep").unwrap();
    let report = fixture.json();
    let id = report["review_context"]["review_id"].as_str().unwrap();
    for flags in [
        &["-i"][..],
        &[],
        &["--json"],
        &["-i", "--json"],
        &["-i", "--reviewed", id],
    ] {
        let output = fixture.invoke("drop", flags);
        assert!(!output.status.success(), "{output:?}");
        if flags.is_empty() || flags == ["-i"] {
            assert!(String::from_utf8_lossy(&output.stderr).contains("terminal"));
        }
        if flags == ["--json"] {
            assert!(String::from_utf8_lossy(&output.stderr).contains("--reviewed"));
        }
        assert_eq!(fs::read(&candidate).unwrap(), b"keep");
    }
    for flag in ["--history", "--json", "--diff", "--details"] {
        assert!(
            !fixture
                .invoke("review", &["--files", flag])
                .status
                .success()
        );
    }
}

#[test]
fn legacy_status_review_matches_explicit_review_for_a_pinned_stage() {
    let (fixture, _) = Fixture::workspace();
    fs::write(fixture.record.stage_dir().join("upper/note"), "pending").unwrap();
    fixture.save();
    for (old, new) in [
        (&["--review"][..], &["--details"][..]),
        (&["--review", "--json"], &["--json"]),
        (&["--diff"], &["--diff", "--details"]),
    ] {
        let review = fixture.invoke("review", new);
        let status = fixture.invoke("status", old);
        assert!(review.status.success() && status.status.success());
        assert_eq!(
            String::from_utf8(status.stdout).unwrap(),
            String::from_utf8(review.stdout).unwrap()
        );
    }
}

#[test]
fn interactive_discard_rechecks_after_unlocked_confirmation() {
    let (fixture, workspace) = Fixture::workspace();
    let stage = fixture.record.stage_dir();
    fs::write(workspace.join("existing"), "host").unwrap();
    fs::write(stage.join("upper/notes"), "first").unwrap();
    fixture.save();
    let script = r#"
import errno, os, pty, select, signal, subprocess, sys, time
from pathlib import Path
binary, stage = sys.argv[1:]
notes = Path(stage) / "upper/notes"
for action, expected in [('cancel', 130), ('default', 130), ('stale', 1), ('confirm', 0)]:
    flags = [] if action == 'default' else ['-i']
    pid, master = pty.fork()
    if pid == 0:
        os.execv(binary, [binary, 'drop', *flags, stage])
    status = None
    try:
        buf = b''
        deadline = time.monotonic()+8
        answered = False
        # Drain the controlling terminal through exit, including the final decision.
        while status is None:
            assert time.monotonic()<deadline and len(buf)<65536, (action, status, buf)
            if not select.select([master], [], [], 0.1)[0]:
                continue
            try:
                chunk = os.read(master, 4096)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                chunk = b''  # Linux reports slave closure as EIO rather than EOF.
            if not chunk:
                exited, code = os.waitpid(pid, os.WNOHANG)
                if exited:
                    status = os.waitstatus_to_exitcode(code)
                continue
            buf += chunk
            if answered or b'[y/N]' not in buf:
                continue
            assert b'Added notes' in buf and b'0 environment; 0 unclassified' in buf, buf
            assert b'--reviewed' not in buf and b'first' not in buf, buf
            if action == 'stale':
                # Another reader must be able to acquire the stage during user input.
                subprocess.run([binary, 'review', stage, '--files'], timeout=5, check=True, capture_output=True)
                notes.write_text('other')
            os.write(master, b'\r' if expected == 130 else b'y\r')
            answered = True
            deadline = time.monotonic()+8
        assert answered and status == expected, (action, status, buf)
        if expected == 130:
            assert b'Nothing discarded' in buf and notes.read_text() == 'first', buf
        if action == 'stale':
            assert b'drop plan changed' in buf and notes.read_text() == 'other', buf
    finally:
        if status is None:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        os.close(master)
"#;
    let result = Command::new("python3")
        .args(["-c", script, env!("CARGO_BIN_EXE_pvisor")])
        .arg(&stage)
        .current_dir(fixture.root.path())
        .env("HOME", fixture.root.path())
        .env("PVISOR_RUN_HOME", fixture.root.path().join("runs"))
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        fixture.result("review", &[])["filesystem"]["state"],
        "discarded"
    );
    assert_eq!(fs::read(workspace.join("existing")).unwrap(), b"host");
    assert!(!workspace.join("notes").exists());
}

#[test]
fn compact_review_counts_all_risks_and_prioritizes_them_before_truncation() {
    let mut fixture = Fixture::new(Some(Path::new("/manual")), Path::new("/"));
    fixture.changes(&[
        "manual/1",
        "manual/2",
        "manual/3",
        "manual/4",
        "manual/5",
        "manual/6",
        "manual/7",
        "manual/8",
        "manual/9",
        "manual/zz removed",
        "manual/zz replaced",
        "manual/zz opaque",
        "outside/removed",
    ]);
    let changes = &mut fixture.filesystem().changes;
    for index in [9, 12] {
        changes[index].kind = ChangeKind::Deleted;
        changes[index].old_type = Some(ChangeEntryType::File);
        changes[index].new_type = None;
    }
    changes[10].kind = ChangeKind::TypeChanged;
    changes[10].old_type = Some(ChangeEntryType::Directory);
    changes[11].kind = ChangeKind::Opaque;
    changes[11].new_type = Some(ChangeEntryType::Directory);
    let text = fixture.review(&[]);
    assert!(
        text.contains("deletions: 2, type changes: 1, opaque directories: 1"),
        "{text}"
    );
    assert!(text.contains("12 project changes; 1 environment; 0 unclassified"));
    for path in [
        "Deleted zz removed",
        "TypeChanged zz replaced",
        "Opaque zz opaque",
    ] {
        assert!(text.find(path).unwrap() < text.find("Added 1").unwrap());
    }
    assert!(text.contains("4 more project paths"));
    assert!(
        fixture
            .review(&["--files"])
            .contains("environment Deleted outside/removed")
    );
    assert!(
        fixture
            .review(&["--details"])
            .contains("environment Deleted outside/removed")
    );
}

#[test]
fn ordinary_workspace_keeps_all_changes_and_project_diff() {
    let mut fixture = Fixture::new(None, Path::new("/unused"));
    let workspace = fixture.root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    fixture.record.workspace = Some(workspace.clone());
    fixture.filesystem().target = workspace.clone();
    let upper = fixture.record.stage_dir().join("upper");
    fs::write(upper.join("result"), "ORDINARY_PROJECT\n").unwrap();
    fixture.enable_overlay();
    fixture.seal_changes();
    let reviewed = fixture.json();
    assert_eq!(reviewed["handoff"]["counts"]["project"], 1);
    assert_eq!(reviewed["handoff"]["counts"]["environment"], 0);
    let text = fixture.review(&["--diff"]);
    assert!(text.contains("+ORDINARY_PROJECT"));
    let id = reviewed["review_context"]["review_id"].as_str().unwrap();
    assert!(text.contains(&format!("--reviewed {id}")));
    assert!(text.contains("discard ALL remaining changes"));
    assert!(text.contains("Review again after each batch"));

    let preview = fixture.query(
        "apply",
        &["--reviewed", id, "--path", "result", "--dry-run", "--diff"],
    );
    assert!(preview.contains("+ORDINARY_PROJECT"), "{preview}");
    assert!(!workspace.join("result").exists());

    fs::write(fixture.record.stage_dir().join("apply-ledger.json"), b"[").unwrap();
    assert!(fixture.json()["review_context"]["review_id"].is_null());
    let text = fixture.review(&[]);
    assert!(text.contains("Review ID unavailable"));
    assert!(text.contains("apply-ledger.json"));
    for command in ["pvisor apply", "pvisor export", "pvisor drop"] {
        assert!(!text.contains(command), "{text}");
    }
}

#[test]
fn approval_binds_selection_while_review_covers_the_inventory() {
    let (fixture, workspace) = Fixture::workspace();
    let stage = fixture.record.stage_dir();
    for name in ["a", "b"] {
        fs::write(stage.join("upper").join(name), name).unwrap();
    }
    fixture.seal_changes();
    let review = fixture.json();
    let inventory = review["review_context"]["review_id"].as_str().unwrap();
    let preview = |path| {
        fixture.result(
            "apply",
            &["--reviewed", inventory, "--path", path, "--dry-run"],
        )
    };
    let first = preview("a");
    let second = preview("b");
    assert_eq!(first["plan"], second["plan"]);
    assert_ne!(first["approval_id"], second["approval_id"]);
    let approval = first["approval_id"].as_str().unwrap();
    let missing = preview("missing");
    assert_eq!(missing["status"], "no_changes");
    assert!(missing.get("approval_id").is_none());
    for selection in [
        &["--path", "b"][..],
        &["--path", "missing"],
        &["--all"],
        &["--include", "a"],
    ] {
        let flags = [&["--approved", approval, "--json"][..], selection].concat();
        let output = fixture.invoke("apply", &flags);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let blocked: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(blocked["status"], "blocked");
        assert!(blocked.get("approval_id").is_none());
    }
    assert!(
        !fixture
            .invoke("apply", &["--approved", inventory, "--path", "a"])
            .status
            .success()
    );
    fs::write(stage.join("upper/b"), "changed").unwrap();
    assert_eq!(
        fixture
            .invoke("apply", &["--approved", approval, "--path", "a"])
            .status
            .code(),
        Some(3)
    );
    assert!(!stage.join("apply-ledger.json").exists());
    assert_eq!(fs::read_dir(workspace).unwrap().count(), 0);
}

#[test]
fn project_relative_deletion_requires_exact_confirmation_when_cwd_also_matches() {
    let (fixture, workspace) = Fixture::workspace();
    let stage = fixture.record.stage_dir();
    let src = workspace.join("src");
    fs::create_dir(&src).unwrap();
    fs::create_dir(stage.join("upper/src")).unwrap();
    for dir in ["", "src"] {
        fs::write(workspace.join(dir).join("app.py"), dir).unwrap();
        fs::write(stage.join("upper").join(dir).join(".wh.app.py"), "").unwrap();
    }
    fixture.seal_changes();
    let review = fixture.json();
    let run = |path: &str, flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .arg("apply")
            .arg(&stage)
            .args(["--path", path, "--json"])
            .args(flags)
            .current_dir(&src)
            .env("HOME", fixture.root.path())
            .output()
            .unwrap()
    };
    for path in ["app.py", "./app.py"] {
        let blocked = run(
            path,
            &[
                "--reviewed",
                review["review_context"]["review_id"].as_str().unwrap(),
            ],
        );
        assert_eq!(blocked.status.code(), Some(3), "{blocked:?}");
        assert!(String::from_utf8_lossy(&blocked.stderr).contains("src/app.py"));
    }
    assert!(!stage.join("apply-ledger.json").exists());
    assert!(workspace.join("app.py").exists() && src.join("app.py").exists());
    let preview = fixture.result("apply", &["--dry-run", "--path", "./app.py"]);
    let accepted = run(
        "./app.py",
        &["--approved", preview["approval_id"].as_str().unwrap()],
    );
    assert!(accepted.status.success(), "{accepted:?}");
    assert!(!workspace.join("app.py").exists() && src.join("app.py").exists());
    let second = run("src/app.py", &[]);
    assert!(second.status.success(), "{second:?}");
    assert!(!src.join("app.py").exists());
}

#[test]
fn moved_workspace_is_not_an_empty_baseline() {
    let (fixture, workspace) = Fixture::workspace();
    fs::write(workspace.join("notes"), "original").unwrap();
    fs::write(fixture.record.stage_dir().join("upper/notes"), "proposal").unwrap();
    assert!(fixture.review(&["--diff"]).contains("Modified notes"));
    let original = fixture.json();
    let review_id = original["review_context"]["review_id"].as_str().unwrap();
    fs::rename(workspace, fixture.root.path().join("archive")).unwrap();
    let review = fixture.result("review", &[]);
    assert_eq!(
        review["review_context"]["unavailable_reason"],
        "target_unavailable"
    );
    assert!(review["review_context"]["review_id"].is_null());
    assert!(review["filesystem"].is_null());
    assert_eq!(review["handoff"]["classification_available"], false);
    let text = fixture.review(&["--diff"]);
    assert!(text.contains("REVIEW INCOMPLETE") && text.contains("--history"));
    assert!(!text.contains("Added notes") && !text.contains("+proposal"));
    assert_eq!(
        fixture
            .invoke("apply", &["--all", "--dry-run"])
            .status
            .code(),
        Some(3)
    );
    assert!(
        !fixture
            .invoke("drop", &["--reviewed", review_id])
            .status
            .success()
    );
    assert!(fixture.record.stage_dir().join("upper/notes").exists());
}

#[test]
fn selected_diff_distinguishes_text_from_skipped_content() {
    let (fixture, _) = Fixture::workspace();
    let upper = fixture.record.stage_dir().join("upper");
    fs::write(upper.join("small"), "text\n").unwrap();
    fs::write(upper.join("binary"), b"a\0b").unwrap();
    fs::write(upper.join("large"), vec![b'a'; 1024 * 1024 + 1]).unwrap();
    fixture.seal_changes();
    fixture.json();
    for (path, skipped) in [("small", 0), ("binary", 1), ("large", 1)] {
        let result = fixture.result("apply", &["--path", path, "--dry-run", "--diff"]);
        assert_eq!(
            result["diff_summary"],
            json!({"complete":skipped == 0, "skipped_files":skipped, "truncated":false})
        );
    }
}

#[test]
fn operator_can_distinguish_pending_committed_and_unreadable_evidence() {
    let (fixture, workspace) = Fixture::workspace();
    let stage = fixture.record.stage_dir();
    fs::write(stage.join("upper/other"), "pending").unwrap();
    fixture.json();
    let ledger = stage.join("apply-ledger.json");
    for phase in ["prepared", "target_applied", "committed"] {
        let bytes = serde_json::to_vec(&json!({"schema_version":2,"records":[{
            "schema_version":2,"apply_id":"attempt-1","created_at_unix_ms":1,
            "overlay_id":"review-fixture","overlay_generation":1,"target":workspace,
            "selection":{},"changes":[{"path":"keep","kind":"added"}],
            "state":phase,"remaining_changes":1
        }]}))
        .unwrap();
        fs::write(&ledger, &bytes).unwrap();
        let status = fixture.result("status", &[]);
        let lifecycle = fixture.result("status", &["--lifecycle"]);
        assert_eq!(lifecycle["writeback_checked"], false);
        assert_eq!(lifecycle["state"], "completed");
        assert_eq!(status["schema_version"], 3);
        assert_eq!(status["state"], "completed");
        let summary = &status["apply_summary"];
        assert_eq!(summary["phase"], phase);
        assert_eq!(summary["pending"], usize::from(phase != "committed"));
        let detail = fixture.result("review", &["--history"]);
        assert_eq!(detail["summary"], *summary);
        assert_eq!(detail["batches"][0]["changes"][0]["path"], "keep");
        let review = fixture.result("review", &[]);
        let context = &review["review_context"];
        assert_eq!(context["apply_summary"], *summary);
        if phase != "committed" {
            assert_eq!(context["unavailable_reason"], "pending_apply");
            assert!(context["review_id"].is_null());
            assert!(
                String::from_utf8_lossy(&fixture.invoke("review", &["--history"]).stdout)
                    .contains("RECOVERY REQUIRED")
            );
        }
        assert_eq!(fs::read(&ledger).unwrap(), bytes);
    }
    fs::write(&ledger, b"[").unwrap();
    let review = fixture.result("review", &[]);
    assert_eq!(
        review["review_context"]["unavailable_reason"],
        "ledger_unreadable"
    );
    assert!(review["review_context"]["review_id"].is_null());
    assert!(!fixture.invoke("review", &["--history"]).status.success());
    assert_eq!(fs::read(ledger).unwrap(), b"[");
}

#[test]
fn reviewed_batch_then_guarded_discard_preserves_the_accepted_result() {
    reviewed_batch(false);
}

#[test]
fn reviewed_deletion_survives_guarded_discard_and_retry() {
    reviewed_batch(true);
}

fn reviewed_batch(delete: bool) {
    let (fixture, workspace) = Fixture::workspace();
    let stage = fixture.record.stage_dir();
    let upper = stage.join("upper");
    if delete {
        fs::write(workspace.join("keep"), "obsolete\n").unwrap();
        fs::write(upper.join(".wh.keep"), b"").unwrap();
    } else {
        fs::write(upper.join("keep"), "keep\n").unwrap();
    }
    fs::write(upper.join("discard"), "not approved\n").unwrap();
    fixture.seal_changes();
    fixture.save();
    let review = fixture.result("review", &[]);
    let id = review["review_context"]["review_id"].as_str().unwrap();
    let preview = fixture.result(
        "apply",
        &["--reviewed", id, "--path", "keep", "--dry-run", "--diff"],
    );
    assert_eq!(preview["plan"], id);
    assert_eq!(preview["selected"][0]["path"], "keep");
    let diff = preview["diff"].as_str().unwrap();
    assert!(diff.contains(if delete { "-obsolete" } else { "+keep" }));
    assert!(!diff.contains("not approved"));
    assert_eq!(workspace.join("keep").exists(), delete);
    let approved = preview["approval_id"].as_str().unwrap();
    let applied = fixture.result("apply", &["--approved", approved, "--path", "keep"]);
    assert_eq!(applied["status"], "applied");
    assert_eq!(applied["remaining"]["in_scope"], 1);
    assert_eq!(applied["execution"]["ledger_confirmed"], true);
    let history = fixture.result("review", &["--history"]);
    assert_eq!(
        history["batches"][0]["apply_id"],
        applied["execution"]["apply_id"]
    );
    assert_eq!(history["batches"][0]["phase"], "committed");
    let stale = fixture.invoke("drop", &["--reviewed", id]);
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("drop plan changed"));
    let next = fixture.result("review", &[]);
    assert_eq!(next["filesystem"]["changes"][0]["path"], "discard");
    let remaining = next["review_context"]["review_id"].as_str().unwrap();
    assert_ne!(id, remaining);
    for status in ["dropped", "already_dropped"] {
        let receipt = fixture.result("drop", &["--reviewed", remaining]);
        assert_eq!(receipt["status"], status);
        assert_eq!(receipt["session_id"], next["review_context"]["session_id"]);
    }
    let terminal = fixture.result("review", &[]);
    assert_eq!(terminal["filesystem"]["state"], "discarded");
    assert!(terminal["review_context"]["review_id"].is_null());
    if delete {
        assert!(!workspace.join("keep").exists());
    } else {
        assert_eq!(fs::read(workspace.join("keep")).unwrap(), b"keep\n");
    }
    assert!(!workspace.join("discard").exists());
}

#[test]
fn fresh_review_can_discard_the_remainder_and_retry_without_reapplying() {
    let (fixture, workspace) = Fixture::workspace();
    fs::write(workspace.join("accepted"), "preserve").unwrap();
    let stage = fixture.record.stage_dir();
    fs::write(stage.join("upper/unused"), "discard").unwrap();
    let reviewed = fixture.json();
    let id = reviewed["review_context"]["review_id"].as_str().unwrap();
    for expected in ["dropped", "already_dropped"] {
        let receipt = fixture.result("drop", &["--reviewed", id]);
        assert_eq!(
            receipt,
            json!({"operation":"drop","schema_version":1,"session_id":"review-fixture","status":expected})
        );
        assert_eq!(fs::read(workspace.join("accepted")).unwrap(), b"preserve");
        assert!(!workspace.join("unused").exists());
        assert!(!stage.join("upper").exists());
    }
}

#[test]
fn guarded_drop_rejects_an_unreviewed_addition_without_consuming_the_stage() {
    let (fixture, _) = Fixture::workspace();
    let stage = fixture.record.stage_dir();
    let upper = stage.join("upper");
    fs::write(upper.join("a"), "first").unwrap();
    let reviewed = fixture.json();
    let id = reviewed["review_context"]["review_id"].as_str().unwrap();
    let text = fixture.review(&["--diff"]);
    assert!(
        text.lines().any(
            |line| line.contains("pvisor drop ") && line.ends_with(&format!("--reviewed {id}"))
        )
    );

    fs::write(upper.join("b"), "later").unwrap();
    let refused = fixture.invoke("drop", &["--reviewed", id, "--json"]);
    assert!(!refused.status.success());
    assert!(refused.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("drop plan changed"),
        "{refused:?}"
    );
    assert_eq!(fs::read(upper.join("a")).unwrap(), b"first");
    assert_eq!(fs::read(upper.join("b")).unwrap(), b"later");
    assert!(!stage.join("apply-ledger.json").exists());
    assert_ne!(
        fixture.result("review", &[])["review_context"]["review_id"],
        id
    );
}

#[test]
fn empty_and_terminal_stages_do_not_offer_mutations() {
    for (state, message) in [
        ("staged", "No pending changes"),
        ("applied", "Already applied"),
        ("discarded", "already dropped"),
    ] {
        let mut fixture = Fixture::new(Some(Path::new("/project")), Path::new("/"));
        fixture.enable_overlay();
        fixture.record.overlay.as_mut().unwrap().state =
            serde_json::from_value(json!(state)).unwrap();
        let text = fixture.review(&[]);
        assert!(text.contains(message), "{text}");
        assert!(!text.contains("pvisor apply") && !text.contains("pvisor drop"));
    }
}

#[test]
fn environment_only_changes_are_pending_but_not_a_project_selection() {
    let mut fixture = Fixture::new(Some(Path::new("/project")), Path::new("/"));
    fixture.enable_overlay();
    fs::write(fixture.record.stage_dir().join("upper/other"), "pending").unwrap();
    let text = fixture.review(&[]);
    assert!(text.contains("0 project changes"), "{text}");
    assert!(text.contains("including environment changes"), "{text}");
    assert!(text.contains("pvisor review") && text.contains("--json"));
    assert!(!text.contains("pvisor drop"));
    let details = fixture.review(&["--details"]);
    assert!(details.contains("environment Added other") && details.contains("pvisor drop"));
    assert!(!text.contains("pvisor apply") && !text.contains("pvisor export"));
}

#[test]
fn review_diff_never_reads_through_a_replaced_lower_symlink() {
    for ancestor in [true, false] {
        let mut fixture = Fixture::new(None, Path::new("/unused"));
        let workspace = fixture.root.path().join("workspace");
        let outside = fixture.root.path().join("outside");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("result"), "OUTSIDE_SECRET_MARKER\n").unwrap();
        let relative = if ancestor { "src/result" } else { "result" };
        if ancestor {
            std::os::unix::fs::symlink(&outside, workspace.join("src")).unwrap();
        } else {
            std::os::unix::fs::symlink(outside.join("result"), workspace.join("result")).unwrap();
        }
        fixture.record.workspace = Some(workspace.clone());
        fixture.filesystem().target = workspace.clone();
        let upper = fixture.record.stage_dir().join("upper");
        fs::create_dir_all(upper.join(relative).parent().unwrap()).unwrap();
        fs::write(upper.join(relative), "STAGED_RESULT_MARKER\n").unwrap();
        fixture.enable_overlay();

        let text = fixture.review(&["--diff"]);
        assert!(!text.contains("OUTSIDE_SECRET_MARKER"), "{text}");
        assert!(text.contains("content diff skipped"), "{text}");
        assert_eq!(
            fs::read_to_string(outside.join("result")).unwrap(),
            "OUTSIDE_SECRET_MARKER\n"
        );
    }
}

#[test]
fn review_diff_checks_the_entire_bounded_file_for_binary_contents() {
    let mut fixture = Fixture::new(None, Path::new("/unused"));
    let workspace = fixture.root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    fixture.record.workspace = Some(workspace.clone());
    fixture.filesystem().target = workspace.clone();
    let mut bytes = vec![b'x'; 8192];
    bytes.extend_from_slice(b"\0BINARY_PAYLOAD_MARKER\n");
    fs::write(fixture.record.stage_dir().join("upper/result"), bytes).unwrap();
    fixture.enable_overlay();

    let text = fixture.review(&["--diff"]);
    assert!(!text.contains("BINARY_PAYLOAD_MARKER"), "{text}");
    assert!(text.contains("binary (text diff unavailable)"), "{text}");
}

#[test]
fn review_diff_reports_final_file_truncation_without_false_exact_fit_warning() {
    let mut fixture = Fixture::new(None, Path::new("/unused"));
    let workspace = fixture.root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    fixture.record.workspace = Some(workspace.clone());
    fixture.filesystem().target = workspace.clone();
    let upper = fixture.record.stage_dir().join("upper");
    fs::write(upper.join("result"), format!("{}\n", "x".repeat(512))).unwrap();
    fixture.enable_overlay();

    let full = fixture.review(&["--diff"]);
    let full_bytes = project_diff(&full).len();
    for (budget, truncated) in [(full_bytes, false), (full_bytes - 1, true)] {
        let text = fixture.review(&["--diff", "--max-diff-bytes", &budget.to_string()]);
        assert_eq!(
            text.matches("diff output truncated").count(),
            usize::from(truncated),
            "budget {budget}, full diff {full_bytes}"
        );
    }

    fs::write(upper.join("tail"), b"unrendered tail\n").unwrap();
    let text = fixture.review(&["--diff", "--max-diff-bytes", &full_bytes.to_string()]);
    assert_eq!(text.matches("diff output truncated").count(), 1);
    assert!(!text.contains("--- a/tail"));
}

#[test]
fn review_diff_clips_to_a_genuine_utf8_prefix_within_budget() {
    let mut fixture = Fixture::new(None, Path::new("/unused"));
    let workspace = fixture.root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    fixture.record.workspace = Some(workspace.clone());
    fixture.filesystem().target = workspace.clone();
    fixture.enable_overlay();

    for character in ["é", "€", "😀"] {
        fs::write(
            fixture.record.stage_dir().join("upper/result"),
            format!("prefix {character} suffix\n"),
        )
        .unwrap();
        let full = fixture.review(&["--diff"]);
        let body = project_diff(&full);
        let boundary = body.find(character).unwrap();
        for cut in 0..=character.len() {
            let budget = boundary + cut;
            let text = fixture.review(&["--diff", "--max-diff-bytes", &budget.to_string()]);
            let notice = format!("  … diff output truncated at {budget} bytes\n");
            let rendered = project_diff(&text).strip_suffix(&notice).unwrap();
            let end = if cut < character.len() {
                boundary
            } else {
                boundary + character.len()
            };
            assert_eq!(rendered, &body[..end], "{character}, cut {cut}");
            assert!(rendered.len() <= budget);
        }
        let exact = fixture.review(&["--diff", "--max-diff-bytes", &body.len().to_string()]);
        assert_eq!(project_diff(&exact), body);
    }
    let zero = fixture.review(&["--diff", "--max-diff-bytes", "0"]);
    assert!(!project_diff(&zero).contains("--- a/result"));
    assert_eq!(
        project_diff(&zero).matches("diff output truncated").count(),
        1
    );
}

#[test]
fn known_empty_is_distinct_from_unavailable_and_control_paths_are_not_results() {
    let mut fixture = Fixture::new(Some(Path::new("/project")), Path::new("/"));
    let reviewed = fixture.json();
    assert_eq!(reviewed["handoff"]["classification_available"], true);
    assert_eq!(reviewed["handoff"]["counts"]["project"], 0);
    fixture.record.workspace = Some(fixture.root.path().to_path_buf());
    let control = fixture.record.stage_dir().join("upper/control");
    let project = fixture.root.path().join("src/result");
    fixture.changes(&[
        control.strip_prefix("/").unwrap().to_str().unwrap(),
        project.strip_prefix("/").unwrap().to_str().unwrap(),
    ]);
    let reviewed = fixture.json();
    assert_eq!(reviewed["handoff"]["counts"]["project"], 1);
    assert_eq!(reviewed["handoff"]["counts"]["environment"], 1);
    fixture.record.workspace = Some(fixture.record.stage_dir().join("upper"));
    assert_eq!(fixture.json()["handoff"]["classification_available"], false);
}

#[test]
fn opaque_ancestor_and_invalid_paths_are_not_exportable_project_results() {
    let mut fixture = Fixture::new(Some(Path::new("/home/project")), Path::new("/"));
    fixture.changes(&[
        "home",
        "home/project/result",
        "../home/project/escape",
        "/home/project/absolute",
    ]);
    fixture.filesystem().changes[0].kind = ChangeKind::Opaque;
    let reviewed = fixture.json();
    assert_eq!(reviewed["handoff"]["counts"]["project"], 1);
    assert_eq!(reviewed["handoff"]["counts"]["unsupported_project"], 1);
    assert_eq!(reviewed["handoff"]["counts"]["unclassified"], 2);
    assert_eq!(reviewed["handoff"]["non_root_export_available"], false);
}

#[test]
fn unknown_completion_retains_original_response_without_handoff_promise() {
    let mut fixture = Fixture::new(Some(Path::new("/project")), Path::new("/"));
    fixture.record.state = pvisor::ExecutionRecordState::Unknown;
    let reviewed = fixture.json();
    assert_eq!(reviewed["state"], "unknown");
    assert_eq!(reviewed["code"], "COMPLETION_UNCOMMITTED");
    assert_eq!(reviewed["stage_retained"], true);
    assert_eq!(reviewed["workspace_mutation_allowed"], false);
    assert!(reviewed.get("handoff").is_none());
    let text = fixture.review(&[]);
    assert!(text.contains("UNKNOWN"));
    assert!(!text.contains("pvisor export"));
    assert!(!text.contains("0 project changes"));
}
