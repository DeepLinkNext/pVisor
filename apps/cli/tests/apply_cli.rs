//! External apply contracts, including real keyboard input and terminal restoration.
#![cfg(unix)]
#[path = "../../../tests/apply_fixture.rs"]
mod apply_fixture;
#[path = "../../../tests/execution_fixture.rs"]
mod execution_fixture;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Fixture {
    root: tempfile::TempDir,
    stage: PathBuf,
    target: PathBuf,
}
impl Fixture {
    fn stopped() -> Self {
        let root = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let stage = root.path().join("stage");
        let target = root.path().join("project");
        fs::create_dir(&target).unwrap();
        for dir in ["upper", "work", "merged"] {
            fs::create_dir_all(stage.join(dir)).unwrap();
        }
        let record = execution_fixture::record(
            &stage,
            "apply-cli-session",
            "apply-cli-execution",
            Some(&target),
        );
        execution_fixture::publish(&record, None);
        // Launch initializes observation locks; preview must never create them.
        for name in ["session.lock", "lease.lock"] {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(stage.join(name))
                .unwrap();
            assert_eq!(
                fs::metadata(stage.join(name)).unwrap().mode() & 0o7777,
                0o600
            );
        }
        Self {
            root,
            stage,
            target,
        }
    }
    fn new() -> Self {
        let fixture = Self::stopped();
        fixture.observe(&["keep.txt", "skip.txt"]);
        let stage = &fixture.stage;
        fs::write(stage.join("upper/keep.txt"), b"kept\n").unwrap();
        fs::write(stage.join("upper/skip.txt"), b"skipped\n").unwrap();
        fixture.seal();
        fixture
    }
    fn observe(&self, paths: &[&str]) {
        let stage = &self.stage;
        let journal = stage.join("preimages");
        pvisor_overlay_core::stage::begin(&journal, pvisor_core::overlay::StageDurability::Strict)
            .unwrap();
        let core = pvisor_overlay_core::OverlayCore::new_with_exclusions_and_preimages(
            vec![self.target.clone()],
            stage.join("upper"),
            Some(stage.join("work")),
            vec![],
            Some(journal.clone()),
        )
        .unwrap();
        for name in paths {
            core.observe_read(Path::new(name)).unwrap();
        }
    }
    fn seal(&self) {
        pvisor_overlay_core::stage::seal(&self.stage.join("upper"), &self.stage.join("preimages"))
            .unwrap();
    }
    fn run(&self, options: &[&str]) -> Output {
        cli(self.root.path(), &self.stage, options)
    }
    fn invoke(&self, command: &str, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .arg(command)
            .arg(&self.stage)
            .args(args)
            .current_dir(self.root.path())
            .env("HOME", self.root.path())
            .env("PVISOR_RUN_HOME", self.root.path().join("runs"))
            .env_remove("PVISOR_STARTUP_TIMING")
            .env_remove("PVISOR_STARTUP_PROFILE")
            .output()
            .unwrap()
    }
    fn review_id(&self) -> String {
        object(&self.invoke("review", &["--json"]), 0)["review_context"]["review_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn drop_reviewed(&self) -> Output {
        self.invoke("drop", &["--reviewed", &self.review_id()])
    }
    fn write_review_bundle(&self) {
        let record = pvisor::ExecutionRecord::read(&self.stage).unwrap();
        execution_fixture::publish(&record, None);
    }
    fn unchanged(&self) {
        assert_eq!(fs::read_dir(&self.target).unwrap().count(), 0);
        assert_eq!(
            fs::read(self.stage.join("upper/keep.txt")).unwrap(),
            b"kept\n"
        );
        assert!(
            pvisor_overlay_core::apply::load_apply_records(&self.stage)
                .unwrap()
                .is_empty()
        );
    }
}
fn cli(root: &Path, source: &Path, options: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .arg("apply")
        .arg(source)
        .args(options)
        .current_dir(root)
        .env("HOME", root)
        .env_remove("PVISOR_STARTUP_TIMING")
        .env_remove("PVISOR_STARTUP_PROFILE")
        .output()
        .unwrap()
}
fn object(output: &Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| panic!("{e}: {output:?}"))
}

fn keep_diff_body(output: &Output) -> &[u8] {
    let marker = b"--- a/keep.txt\n";
    let start = output
        .stdout
        .windows(marker.len())
        .position(|bytes| bytes == marker)
        .expect("selected file has a unified diff");
    &output.stdout[start..]
}

#[derive(Debug, PartialEq, Eq)]
struct FileSnapshot {
    mode: u32,
    device: u64,
    inode: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    contents: Vec<u8>,
}
fn tree_snapshot(root: &Path) -> BTreeMap<PathBuf, FileSnapshot> {
    fn visit(root: &Path, path: &Path, snapshot: &mut BTreeMap<PathBuf, FileSnapshot>) {
        let metadata = fs::symlink_metadata(path).unwrap();
        snapshot.insert(
            path.strip_prefix(root).unwrap().to_path_buf(),
            FileSnapshot {
                mode: metadata.mode(),
                device: metadata.dev(),
                inode: metadata.ino(),
                modified: (metadata.mtime(), metadata.mtime_nsec()),
                changed: (metadata.ctime(), metadata.ctime_nsec()),
                contents: if metadata.is_file() {
                    fs::read(path).unwrap()
                } else {
                    vec![]
                },
            },
        );
        if metadata.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                visit(root, &entry.unwrap().path(), snapshot);
            }
        }
    }
    let mut snapshot = BTreeMap::new();
    visit(root, root, &mut snapshot);
    snapshot
}

#[test]
fn missing_locks_preview_is_blocked_without_creating_or_modifying_files() {
    for missing in [
        vec!["session.lock"],
        vec!["lease.lock"],
        vec!["session.lock", "lease.lock"],
    ] {
        let f = Fixture::new();
        for name in &missing {
            fs::remove_file(f.stage.join(name)).unwrap();
        }
        let before = tree_snapshot(f.root.path());
        let output = f.run(&["--all", "--dry-run", "--json"]);
        let value = object(&output, 3);
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["mode"], "preview");
        assert_eq!(value["status"], "blocked");
        assert!(value["execution"].is_null());
        assert!(
            value["blockers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|blocker| blocker
                    .as_str()
                    .is_some_and(|text| text.contains("preview never initializes locks"))),
            "{value}"
        );
        assert_eq!(tree_snapshot(f.root.path()), before, "missing {missing:?}");
        for name in &missing {
            assert!(!f.stage.join(name).exists());
        }
        f.unchanged();
    }
}

#[test]
fn parser_errors_do_not_treat_literal_sources_as_output_flags() {
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pvisor"))
            .arg("apply")
            .args(args)
            .output()
            .unwrap()
    };
    let text = invoke(&["--bad", "--", "--json"]);
    assert_eq!(text.status.code(), Some(125));
    assert!(text.stdout.is_empty());
    let json = invoke(&["--json", "--bad", "--", "--dry-run"]);
    assert_eq!(object(&json, 125)["mode"], "execute");
}

#[test]
fn combined_preview_never_authorizes_an_unsealed_selection() {
    let f = Fixture::stopped();
    fs::write(f.stage.join("upper/pending"), "unsealed\n").unwrap();
    let before = tree_snapshot(f.root.path());
    let blocked = object(
        &f.run(&["--path", "pending", "--dry-run", "--json", "--diff"]),
        3,
    );
    assert_eq!(blocked["status"], "blocked");
    assert!(blocked.get("diff").is_none() && blocked.get("diff_summary").is_none());
    assert!(blocked["approval_id"].is_null());
    let invalid = object(&f.run(&["--path", "pending", "--json", "--diff"]), 2);
    assert_eq!(invalid["status"], "error");
    assert!(invalid["source"].is_null());
    let removed = object(
        &f.run(&["--path", "pending", "--dry-run", "--json", "--json-diff"]),
        125,
    );
    assert_eq!(removed["status"], "error");
    assert!(removed["source"].is_null() && removed["approval_id"].is_null());
    assert_eq!(tree_snapshot(f.root.path()), before);
}

#[test]
fn parser_non_tty_and_json_errors_are_inert() {
    let f = Fixture::new();
    for options in [
        vec![],
        vec!["--exclude", "*.txt"],
        vec!["-i"],
        vec!["--all", "--path", "keep.txt"],
        vec!["--all", "--include", "*.txt"],
        vec!["--all", "--diff"],
        vec!["--all", "-i", "--dry-run"],
        vec!["--all", "--force"],
        vec!["--all", "--yes"],
        vec!["--all", "--export"],
        vec!["--path", "../escape"],
        vec!["--include", "/absolute/*"],
        vec!["--all", "--target", "/tmp/removed-target"],
        vec!["--all", "-o", "removed-store"],
        vec!["--all", "--output-dir", "removed-store"],
    ] {
        let out = f.run(&options);
        let expected = match options.get(1).copied() {
            Some("--force" | "--yes" | "--export" | "--target" | "-o" | "--output-dir") => 125,
            _ => 2,
        };
        assert_eq!(out.status.code(), Some(expected), "{options:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
    }
    for options in [
        vec!["--json"],
        vec!["--json", "--exclude", "*.txt"],
        vec!["--json", "--all", "-i"],
        vec!["--json", "--all", "--path", "keep.txt"],
    ] {
        let value = object(&f.run(&options), 2);
        assert_eq!(value["status"], "error");
        assert!(value["source"].is_null());
    }
    let missing = Command::new(env!("CARGO_BIN_EXE_pvisor"))
        .args(["apply", "--json", "--all"])
        .output()
        .unwrap();
    object(&missing, 2);
    f.unchanged();
}

#[test]
fn json_preview_all_exclude_store_and_direct_execution() {
    let f = Fixture::new();
    let before = tree_snapshot(f.root.path());
    for _ in 0..2 {
        let output = f.run(&[
            "--all",
            "--exclude",
            "skip.*",
            "--dry-run",
            "--json",
            "--store",
            f.root.path().to_str().unwrap(),
        ]);
        let value = object(&output, 0);
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["mode"], "preview");
        assert_eq!(value["status"], "ready");
        assert_eq!(value["selected"].as_array().unwrap().len(), 1);
        assert_eq!(value["selected"][0]["path"], "keep.txt");
        assert!(value["execution"].is_null());
        assert_eq!(tree_snapshot(f.root.path()), before);
        f.unchanged();
    }
    // Non-TTY explicit positives execute without any prompt and without outer-lock routing.
    let output = f.run(&["--all", "--exclude", "skip.*", "--json"]);
    let value = object(&output, 0);
    assert_eq!(value["status"], "applied");
    assert_eq!(fs::read(f.target.join("keep.txt")).unwrap(), b"kept\n");
    assert!(!f.target.join("skip.txt").exists());
    assert!(f.stage.join("upper/skip.txt").exists());
}

#[test]
fn picker_inventory_reports_exclusions_without_hiding_conflicts_or_writing() {
    use pvisor::session_service::{
        ApplyCommandRequest, ServiceContext, SessionSelection, SessionService,
    };
    let f = Fixture::new();
    fs::write(f.target.join("keep.txt"), b"concurrent\n").unwrap();
    let before = tree_snapshot(f.root.path());
    let response = SessionService::apply_command(
        &ServiceContext::default(),
        ApplyCommandRequest {
            session: SessionSelection {
                selector: Some(f.stage.clone()),
                storage: f.root.path().to_path_buf(),
            },
            rootfs: false,
            selection: pvisor::ApplySelection {
                excludes: vec!["skip.*".into()],
                ..Default::default()
            },
            all: true,
            dry_run: true,
            expected_plan: None,
        },
    )
    .unwrap();
    assert_eq!(response.status, "blocked");
    assert!(!response.blockers.is_empty());
    let picker = response
        .picker
        .as_ref()
        .expect("conflict retains inventory");
    let excluded: Vec<_> = picker
        .excluded
        .iter()
        .map(|&index| response.candidates[index].path.as_str())
        .collect();
    assert_eq!(excluded, ["skip.txt"]);
    assert_eq!(tree_snapshot(f.root.path()), before);

    // A conflict on an excluded path does not disable the other candidate.
    let value = object(
        &f.run(&["--all", "--exclude", "keep.*", "--dry-run", "--json"]),
        0,
    );
    let excluded = value["picker"]["excluded"].as_array().unwrap();
    assert_eq!(excluded.len(), 1);
    let index = excluded[0].as_u64().unwrap() as usize;
    assert_eq!(value["candidates"][index]["path"], "keep.txt");
    assert_eq!(value["selected"][0]["path"], "skip.txt");
    assert_eq!(tree_snapshot(f.root.path()), before);
}

#[test]
// Native macOS filesystems reject byte-invalid UTF-8 names with EILSEQ.
#[cfg(target_os = "linux")]
fn picker_inventory_preserves_non_utf8_candidate_identity_in_json() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    let f = Fixture::new();
    let bytes = b"non-utf8-\xff".to_vec();
    fs::write(
        f.stage
            .join("upper")
            .join(OsString::from_vec(bytes.clone())),
        b"staged bytes",
    )
    .unwrap();
    f.seal();
    let before = tree_snapshot(f.root.path());
    let value = object(
        &f.run(&["--all", "--exclude", "*", "--dry-run", "--json"]),
        0,
    );
    let candidates = value["candidates"].as_array().unwrap();
    let index = candidates
        .iter()
        .position(|candidate| candidate["path_bytes"] == json!(bytes))
        .expect("lossless path bytes retained");
    assert!(
        value["picker"]["excluded"]
            .as_array()
            .unwrap()
            .contains(&json!(index))
    );
    assert!(value["selected"].as_array().unwrap().is_empty());
    assert_eq!(tree_snapshot(f.root.path()), before);
}

#[test]
fn lost_journal_blocks_new_and_previously_approved_deletions() {
    let f = Fixture::stopped();
    let target = f.target.join("obsolete.txt");
    fs::write(&target, b"obsolete\n").unwrap();
    f.observe(&["obsolete.txt"]);
    fs::write(f.stage.join("upper/.wh.obsolete.txt"), b"").unwrap();
    f.seal();
    let preview = ["--path", "obsolete.txt", "--dry-run", "--json"];
    let ready = object(&f.run(&preview), 0);
    let approval = ready["approval_id"].as_str().unwrap();
    fs::rename(f.stage.join("preimages"), f.root.path().join("aside")).unwrap();
    fs::write(&target, b"valuable\n").unwrap();
    let before = tree_snapshot(f.root.path());
    let blocked = object(&f.run(&preview), 3);
    assert_eq!(blocked["status"], "blocked");
    assert!(blocked["approval_id"].is_null());
    assert_eq!(tree_snapshot(f.root.path()), before);

    let commit = f.run(&["--path", "obsolete.txt", "--approved", approval, "--json"]);
    assert_eq!(object(&commit, 3)["status"], "blocked");
    assert_eq!(fs::read(&target).unwrap(), b"valuable\n");
    assert!(!f.stage.join("preimages").exists());
    assert!(!f.stage.join("apply-ledger.json").exists());
}

#[test]
fn invalid_apply_evidence_never_confirms_a_batch_or_authorizes_more_writes() {
    let f = Fixture::new();
    let applied = object(&f.run(&["--path", "keep.txt", "--json"]), 0);
    assert_eq!(applied["status"], "applied");
    let ledger = f.stage.join("apply-ledger.json");
    let reviewed = f.review_id();
    let original = fs::read(&ledger).unwrap();
    let valid: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(valid["schema_version"], 2);
    assert_eq!(valid["records"][0]["state"], "committed");
    for invalid in [
        "ledger-v1",
        "ledger-future",
        "record-v1",
        "record-future",
        "missing-state",
    ] {
        let mut value = valid.clone();
        match invalid {
            "ledger-v1" => value["schema_version"] = 1.into(),
            "ledger-future" => value["schema_version"] = 4.into(),
            "record-v1" => value["records"][0]["schema_version"] = 1.into(),
            "record-future" => value["records"][0]["schema_version"] = 4.into(),
            _ => {
                value["records"][0].as_object_mut().unwrap().remove("state");
            }
        }
        let bytes = serde_json::to_vec(&value).unwrap();
        fs::write(&ledger, &bytes).unwrap();
        for output in [
            f.invoke("status", &["--json"]),
            f.invoke("review", &["--history", "--json"]),
            f.run(&["--all", "--dry-run", "--json"]),
            f.run(&["--all", "--json"]),
            f.invoke("drop", &["--reviewed", &reviewed]),
        ] {
            assert!(!output.status.success(), "{invalid}: {output:?}");
        }
        assert_eq!(fs::read(&ledger).unwrap(), bytes);
        assert_eq!(fs::read(f.target.join("keep.txt")).unwrap(), b"kept\n");
        assert!(!f.target.join("skip.txt").exists());
        assert_eq!(
            fs::read(f.stage.join("upper/skip.txt")).unwrap(),
            b"skipped\n"
        );
    }
    fs::write(&ledger, original).unwrap();
    let history = object(&f.invoke("review", &["--history", "--json"]), 0);
    assert_eq!(history["summary"]["committed"], 1);
}

#[test]
fn picker_inventory_is_unavailable_after_admission_failure() {
    for reason in [
        "missing-lock",
        "pending",
        "dropped",
        "unsealed",
        "incomplete-journal",
        "protected-target",
    ] {
        let f = Fixture::new();
        let mut record = pvisor::ExecutionRecord::read(&f.stage).unwrap();
        match reason {
            "missing-lock" => fs::remove_file(f.stage.join("session.lock")).unwrap(),
            "pending" => {
                let overlay = record.overlay.as_ref().unwrap();
                apply_fixture::write_pending(overlay, "picker-pending");
            }
            "dropped" => {
                record.overlay.as_mut().unwrap().state =
                    pvisor_core::overlay::OverlayState::Discarded;
                record.write().unwrap();
            }
            "unsealed" => fs::remove_file(f.stage.join("preimages/sealed-v1")).unwrap(),
            "incomplete-journal" => fs::remove_file(f.stage.join("preimages/complete-v1")).unwrap(),
            "protected-target" => {
                record.overlay.as_mut().unwrap().protect_target = true;
                record.write().unwrap();
            }
            _ => unreachable!(),
        }
        let before = tree_snapshot(f.root.path());
        let value = object(&f.run(&["--all", "--dry-run", "--json"]), 3);
        assert!(value["picker"].is_null(), "{reason}: {value}");
        assert!(value["execution"].is_null(), "{reason}: {value}");
        assert_eq!(tree_snapshot(f.root.path()), before, "{reason}");
    }
}

#[test]
fn reviewed_source_rejects_stage_replacement_and_partial_apply_invalidates_it() {
    let f = Fixture::new();
    f.write_review_bundle();
    let review = object(&f.invoke("review", &["--json"]), 0);
    let id = review["review_context"]["review_id"].as_str().unwrap();
    let text = String::from_utf8(f.invoke("review", &[]).stdout).unwrap();
    assert!(text.contains(&format!("--reviewed {id}")));
    let original = pvisor::ExecutionRecord::read(&f.stage).unwrap();
    let mut replacement = original.clone();
    replacement.execution_id = Some("replacement".into());
    execution_fixture::publish(&replacement, None);
    for options in [
        vec!["--reviewed", id, "--all", "--json"],
        vec!["--reviewed", id, "--all", "--json", "--dry-run"],
    ] {
        let blocked = object(&f.run(&options), 3);
        assert!(
            blocked["blockers"][0]
                .as_str()
                .unwrap()
                .contains("reviewed source changed")
        );
        f.unchanged();
    }
    execution_fixture::publish(&original, None);
    let applied = object(
        &f.run(&["--reviewed", id, "--path", "keep.txt", "--json"]),
        0,
    );
    assert_eq!(applied["status"], "applied");
    // Simulate a crash between the ledger commit and run.json publication.
    original.write().unwrap();
    let stale = object(&f.run(&["--reviewed", id, "--all", "--json"]), 3);
    assert_eq!(stale["status"], "blocked");
    assert!(
        stale["blockers"][0]
            .as_str()
            .unwrap()
            .contains("reviewed source changed")
    );
    let fresh = object(&f.invoke("review", &["--json"]), 0);
    let fresh_id = fresh["review_context"]["review_id"].as_str().unwrap();
    assert_ne!(id, fresh_id);
    assert_eq!(
        object(
            &f.run(&["--reviewed", fresh_id, "--all", "--dry-run", "--json"]),
            0
        )["status"],
        "ready"
    );
    assert!(!f.target.join("skip.txt").exists());
    assert_eq!(
        fs::read(f.stage.join("upper/skip.txt")).unwrap(),
        b"skipped\n"
    );
    assert_eq!(
        pvisor_overlay_core::apply::load_apply_records(&f.stage)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn review_binds_the_full_staged_inventory_not_just_generation_or_diff_output() {
    use std::os::unix::fs::symlink;

    for change in [
        "same-length",
        "binary",
        "link",
        "added",
        "removed",
        "unselected",
    ] {
        let f = Fixture::new();
        let upper = f.stage.join("upper");
        let file = upper.join("keep.txt");
        if change == "link" {
            fs::remove_file(&file).unwrap();
            symlink("first", &file).unwrap();
        } else if change == "binary" {
            fs::write(&file, [0, 1, 2]).unwrap();
        }
        f.seal();
        f.write_review_bundle();
        let review = object(&f.invoke("review", &["--json"]), 0);
        let id = review["review_context"]["review_id"].as_str().unwrap();
        let preview = object(&f.run(&["--all", "--dry-run", "--json"]), 0);
        assert_eq!(preview["plan"], id, "{change}");
        let run = fs::read(f.stage.join("run.json")).unwrap();
        match change {
            "same-length" => fs::write(&file, b"edit\n").unwrap(),
            "binary" => fs::write(&file, [0, 2, 1]).unwrap(),
            "link" => {
                fs::remove_file(&file).unwrap();
                symlink("other", &file).unwrap();
            }
            "added" => fs::write(upper.join("extra"), b"new").unwrap(),
            "removed" => fs::remove_file(&file).unwrap(),
            "unselected" => fs::write(upper.join("skip.txt"), b"edited\n").unwrap(),
            _ => unreachable!(),
        }
        let before = tree_snapshot(&upper);
        for dry in [true, false] {
            let mut args = vec!["--reviewed", id, "--path", "keep.txt", "--json"];
            if dry {
                args.push("--dry-run");
            }
            let blocked = object(&f.run(&args), 3);
            assert_eq!(blocked["status"], "blocked", "{change}");
            assert!(blocked["execution"].is_null() && blocked["picker"].is_null());
            assert_eq!(tree_snapshot(&upper), before);
            assert_eq!(fs::read(f.stage.join("run.json")).unwrap(), run);
            assert!(!f.stage.join("apply-ledger.json").exists());
            assert_eq!(fs::read_dir(&f.target).unwrap().count(), 0);
        }
        let fresh = object(&f.invoke("review", &["--json"]), 0);
        assert_ne!(fresh["review_context"]["review_id"].as_str().unwrap(), id);
    }
}

#[test]
fn review_partial_apply_conflict_and_drop_preserve_accepted_and_host_changes() {
    let f = Fixture::new();
    // A sealed, stopped stage exercises the CLI handoff without FUSE, KVM or a model.
    f.write_review_bundle();
    let invoke = |command: &str, args: &[&str]| f.invoke(command, args);

    let review = invoke("review", &["--diff"]);
    assert!(review.status.success(), "{review:?}");
    let text = String::from_utf8(review.stdout).unwrap();
    assert!(
        text.contains("+kept") && text.contains("+skipped"),
        "{text}"
    );
    f.unchanged();
    let original = object(&invoke("review", &["--json"]), 0);
    let id = original["review_context"]["review_id"].as_str().unwrap();
    assert_eq!(
        object(
            &f.run(&[
                "--reviewed",
                id,
                "--path",
                "keep.txt",
                "--dry-run",
                "--json"
            ]),
            0
        )["status"],
        "ready"
    );
    f.unchanged();
    let applied = object(
        &f.run(&["--reviewed", id, "--path", "keep.txt", "--json"]),
        0,
    );
    assert_eq!(applied["status"], "applied");
    assert_eq!(applied["remaining"]["in_scope"], 1);
    let review = object(&invoke("review", &["--json"]), 0);
    assert_eq!(review["filesystem"]["changes"].as_array().unwrap().len(), 1);
    assert_eq!(review["filesystem"]["changes"][0]["path"], "skip.txt");
    let remaining = review["review_context"]["review_id"].as_str().unwrap();
    assert_ne!(id, remaining);
    let stale = invoke("drop", &["--reviewed", id, "--json"]);
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("drop plan changed"));
    assert_eq!(
        fs::read(f.stage.join("upper/skip.txt")).unwrap(),
        b"skipped\n"
    );

    fs::write(f.target.join("skip.txt"), b"host edit\n").unwrap();
    let before = tree_snapshot(f.root.path());
    let blocked = object(&f.run(&["--path", "skip.txt", "--dry-run", "--json"]), 3);
    assert_eq!(blocked["status"], "blocked");
    assert_eq!(tree_snapshot(f.root.path()), before);
    // The host edit changes the remaining proposal from an addition to a modification.
    let stale = invoke("drop", &["--reviewed", remaining, "--json"]);
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("drop plan changed"));
    // Drop takes the mutation lock even when the plan is stale.
    let mut after = tree_snapshot(f.root.path());
    let lock = Path::new("stage/session.lock");
    let held = after.get_mut(lock).unwrap();
    held.modified = before[lock].modified;
    held.changed = before[lock].changed;
    assert_eq!(after, before);
    let refreshed = object(&invoke("review", &["--json"]), 0);
    let current = refreshed["review_context"]["review_id"].as_str().unwrap();
    assert_ne!(remaining, current);
    assert_eq!(refreshed["filesystem"]["changes"][0]["path"], "skip.txt");
    for status in ["dropped", "already_dropped"] {
        let dropped = object(&invoke("drop", &["--reviewed", current, "--json"]), 0);
        assert_eq!(dropped["status"], status);
        assert_eq!(
            dropped["session_id"],
            review["review_context"]["session_id"]
        );
        assert_eq!(fs::read(f.target.join("keep.txt")).unwrap(), b"kept\n");
        assert_eq!(fs::read(f.target.join("skip.txt")).unwrap(), b"host edit\n");
    }
    let review = object(&invoke("review", &["--json"]), 0);
    assert!(
        review["filesystem"]["changes"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(review["filesystem"]["state"], "discarded");
    assert_eq!(review["run"]["state"], "completed");
}

#[cfg(target_os = "linux")]
#[test]
fn mutation_admission_rejects_competing_cli_requests_and_releases_for_retry() {
    use fs2::FileExt;

    for contender in ["drop", "apply"] {
        let f = Fixture::new();
        f.write_review_bundle();
        let reviewed = f.review_id();
        // Hold the actual admission inode before either CLI starts. This proves
        // contention without a scheduling delay or a production test hook.
        let admission = fs::File::open(f.stage.join("session.lock")).unwrap();
        admission.try_lock_exclusive().unwrap();
        let before = tree_snapshot(f.root.path());
        let invoke = |command: &str, args: &[&str]| {
            Command::new("timeout")
                .args(["--kill-after=1s", "8s", env!("CARGO_BIN_EXE_pvisor")])
                .arg(command)
                .arg(&f.stage)
                .args(args)
                .current_dir(f.root.path())
                .env("HOME", f.root.path())
                .env("PVISOR_RUN_HOME", f.root.path().join("runs"))
                .env_remove("PVISOR_STARTUP_TIMING")
                .env_remove("PVISOR_STARTUP_PROFILE")
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap()
        };
        let (apply, other) = std::thread::scope(|scope| {
            let apply = scope.spawn(|| invoke("apply", &["--path", "keep.txt", "--json"]));
            let other = scope.spawn(|| {
                let args: &[&str] = if contender == "apply" {
                    &["--path", "skip.txt", "--json"]
                } else {
                    &["--reviewed", &reviewed]
                };
                invoke(contender, args)
            });
            (apply.join().unwrap(), other.join().unwrap())
        });
        let blocked = object(&apply, 3);
        assert_eq!(blocked["status"], "blocked");
        assert!(blocked["execution"].is_null());
        assert!(
            blocked["blockers"].as_array().unwrap().iter().any(|b| b
                .as_str()
                .unwrap()
                .contains("Session operation already in progress")),
            "{blocked}"
        );
        if contender == "apply" {
            let blocked = object(&other, 3);
            assert_eq!(blocked["status"], "blocked");
            assert!(blocked["execution"].is_null());
            assert!(
                blocked["blockers"]
                    .to_string()
                    .contains("Session operation already in progress")
            );
        } else {
            assert_eq!(other.status.code(), Some(1), "{other:?}");
            assert!(
                String::from_utf8_lossy(&other.stderr)
                    .contains("Session operation already in progress"),
                "{other:?}"
            );
        }
        assert_eq!(tree_snapshot(f.root.path()), before);
        f.unchanged();
        drop(admission);

        let applied = object(&invoke("apply", &["--path", "keep.txt", "--json"]), 0);
        assert_eq!(applied["status"], "applied");
        assert_eq!(applied["remaining"]["in_scope"], 1);
        // Failure and successful retry must not strand a diagnostic owner or
        // either lease. Opening separate descriptors also checks the real flock.
        assert!(fs::read(f.stage.join("session.lock")).unwrap().is_empty());
        for name in ["session.lock", "lease.lock"] {
            fs::File::open(f.stage.join(name))
                .unwrap()
                .try_lock_exclusive()
                .unwrap();
        }
        let dropped = invoke("drop", &["--reviewed", &f.review_id()]);
        assert!(dropped.status.success(), "{dropped:?}");
        assert_eq!(fs::read(f.target.join("keep.txt")).unwrap(), b"kept\n");
        assert!(!f.target.join("skip.txt").exists());
        let ledger = pvisor_overlay_core::apply::load_apply_records(&f.stage).unwrap();
        assert_eq!(ledger.len(), 1, "only the retry may consume keep.txt");
        let review = object(&invoke("review", &["--json"]), 0);
        assert_eq!(review["filesystem"]["state"], "discarded");
        assert!(
            review["filesystem"]["changes"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn review_apply_and_drop_never_switch_to_a_newer_indexed_stage() {
    let selected = Fixture::new();
    selected.write_review_bundle();
    let other = Fixture::new();
    let mut newer = pvisor::ExecutionRecord::read(&other.stage).unwrap();
    newer.session_id = "other-session".into();
    newer.started_at_unix_ms += 1;
    execution_fixture::publish(&newer, None);
    newer.register_discovery(&selected.stage).unwrap();
    let before = tree_snapshot(other.root.path());

    let review = object(&selected.invoke("review", &["--json"]), 0);
    assert_eq!(review["run"]["run_id"], "apply-cli-session");
    let applied = object(&selected.run(&["--path", "keep.txt", "--json"]), 0);
    assert_eq!(applied["status"], "applied");
    assert!(selected.drop_reviewed().status.success());
    assert_eq!(
        fs::read(selected.target.join("keep.txt")).unwrap(),
        b"kept\n"
    );
    assert!(!selected.target.join("skip.txt").exists());
    assert_eq!(tree_snapshot(other.root.path()), before);
    other.unchanged();
}

#[test]
fn truncated_run_record_refuses_review_apply_and_drop_until_bytes_are_restored() {
    for prefix in [0, 1, 32] {
        let f = Fixture::new();
        f.write_review_bundle();
        let path = f.stage.join("run.json");
        let original = fs::read(&path).unwrap();
        fs::write(&path, &original[..prefix]).unwrap();
        assert!(
            format!("{:#}", pvisor::ExecutionRecord::read(&f.stage).unwrap_err()).contains("EOF")
        );
        let before = tree_snapshot(f.root.path());
        for (command, args) in [
            ("review", vec!["--json"]),
            ("apply", vec!["--all", "--dry-run", "--json"]),
            ("apply", vec!["--all", "--json"]),
            ("drop", vec![]),
        ] {
            let output = f.invoke(command, &args);
            assert_eq!(
                output.status.code(),
                Some(1),
                "{prefix}, {command}: {output:?}"
            );
            // A damaged explicit stage must report its own error, never fall back.
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains(&format!("read Session {}", f.stage.display())),
                "{prefix}, {command}: {output:?}"
            );
            assert_eq!(tree_snapshot(f.root.path()), before, "{prefix}, {command}");
        }
        f.unchanged();

        // This is restoration of known-good metadata, not implicit crash recovery.
        fs::write(&path, original).unwrap();
        let review = object(&f.invoke("review", &["--json"]), 0);
        assert_eq!(review["filesystem"]["changes"].as_array().unwrap().len(), 2);
        assert_eq!(
            object(&f.run(&["--path", "keep.txt", "--json"]), 0)["status"],
            "applied"
        );
        let dropped = f.drop_reviewed();
        assert!(dropped.status.success(), "{dropped:?}");
        assert_eq!(fs::read(f.target.join("keep.txt")).unwrap(), b"kept\n");
        assert!(!f.target.join("skip.txt").exists());
    }
}

#[test]
fn damaged_review_hint_never_hides_unconfirmed_inventory_or_authorizes_writes() {
    let f = Fixture::new();
    f.write_review_bundle();
    assert_eq!(
        object(&f.run(&["--path", "keep.txt", "--json"]), 0)["status"],
        "applied"
    );
    let hint = f.stage.join("review-hint.json");
    let mut stale: Value = serde_json::from_slice(&fs::read(&hint).unwrap()).unwrap();
    stale["generation"] = json!("other");
    fs::write(f.stage.join("apply-ledger.json"), []).unwrap();
    for bytes in [serde_json::to_vec(&stale).unwrap(), vec![b'{']] {
        fs::write(&hint, bytes).unwrap();
        let review = object(&f.invoke("review", &["--json"]), 0);
        assert!(review["review_context"]["review_id"].is_null());
        assert_eq!(review["filesystem"]["changes"].as_array().unwrap().len(), 2);
        assert_eq!(object(&f.run(&["--all", "--json"]), 3)["status"], "blocked");
    }
}

#[test]
fn truncated_committed_ledger_blocks_mutation_and_preserves_accepted_files() {
    for prefix in [0, 1, 32] {
        let f = Fixture::new();
        f.write_review_bundle();
        assert_eq!(
            object(&f.run(&["--path", "keep.txt", "--json"]), 0)["status"],
            "applied"
        );
        let path = f.stage.join("apply-ledger.json");
        let original = fs::read(&path).unwrap();
        let records = pvisor_overlay_core::apply::load_apply_records(&f.stage).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].state,
            pvisor_core::overlay::ApplyRecordState::Committed
        );
        fs::write(&path, &original[..prefix]).unwrap();
        let target_before = tree_snapshot(&f.target);
        let upper_before = tree_snapshot(&f.stage.join("upper"));
        let run_before = fs::read(f.stage.join("run.json")).unwrap();

        // Review can inspect the upper and historical bundle without a usable ledger.
        // A readable inventory is not admission to write or discard anything.
        let review = object(&f.invoke("review", &["--json"]), 0);
        assert!(review["review_context"]["review_id"].is_null());
        assert_eq!(review["filesystem"]["changes"].as_array().unwrap().len(), 1);
        assert_eq!(review["filesystem"]["changes"][0]["path"], "skip.txt");
        for dry_run in [true, false, false] {
            let mut options = vec!["--all", "--json"];
            if dry_run {
                options.push("--dry-run");
            }
            let value = object(&f.run(&options), 3);
            assert_eq!(value["status"], "blocked");
            assert!(value["execution"].is_null());
            assert!(value["picker"].is_null());
            assert!(
                value["blockers"].as_array().unwrap().iter().any(|blocker| {
                    blocker.as_str().is_some_and(|text| {
                        text.contains("apply-ledger.json") && text.contains("EOF")
                    })
                }),
                "{prefix}: {value}"
            );
            assert_eq!(tree_snapshot(&f.target), target_before);
            assert_eq!(tree_snapshot(&f.stage.join("upper")), upper_before);
            assert_eq!(fs::read(&path).unwrap(), original[..prefix]);
            assert_eq!(fs::read(f.stage.join("run.json")).unwrap(), run_before);
        }
        let dropped = f.invoke("drop", &["--reviewed", "invalid-ledger"]);
        assert_eq!(dropped.status.code(), Some(1), "{dropped:?}");
        let error = String::from_utf8_lossy(&dropped.stderr);
        assert!(
            error.contains("apply-ledger.json") && error.contains("EOF"),
            "{dropped:?}"
        );
        assert_eq!(tree_snapshot(&f.target), target_before);
        assert_eq!(tree_snapshot(&f.stage.join("upper")), upper_before);
        assert_eq!(fs::read(&path).unwrap(), original[..prefix]);
        assert_eq!(fs::read(f.stage.join("run.json")).unwrap(), run_before);

        fs::write(&path, original).unwrap();
        assert_eq!(
            object(&f.run(&["--all", "--dry-run", "--json"]), 0)["status"],
            "ready"
        );
        let dropped = f.drop_reviewed();
        assert!(dropped.status.success(), "{dropped:?}");
        assert_eq!(tree_snapshot(&f.target), target_before);
        assert_eq!(fs::read(f.target.join("keep.txt")).unwrap(), b"kept\n");
        assert!(!f.target.join("skip.txt").exists());
        assert_eq!(
            pvisor_overlay_core::apply::load_apply_records(&f.stage).unwrap(),
            records
        );
        let review = object(&f.invoke("review", &["--json"]), 0);
        assert_eq!(review["filesystem"]["state"], "discarded");
        assert!(
            review["filesystem"]["changes"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn upper_and_internal_stage_sources_are_rejected_without_writes() {
    let f = Fixture::new();
    let before = tree_snapshot(f.root.path());
    for source in ["upper", "upper/keep.txt", "run.json", "merged", "work"] {
        for dry_run in [true, false] {
            let mut options = vec!["--all", "--json"];
            if dry_run {
                options.push("--dry-run");
            }
            let output = cli(f.root.path(), &f.stage.join(source), &options);
            let value = object(&output, 3);
            assert_eq!(value["status"], "blocked", "{source}: {value}");
            assert!(value["execution"].is_null());
            assert!(
                value["blockers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|blocker| blocker
                        .as_str()
                        .is_some_and(|text| text.contains("apply source"))),
                "{source}: {value}"
            );
            assert_eq!(tree_snapshot(f.root.path()), before, "{source}");
            f.unchanged();
        }
    }
}

#[test]
fn removed_target_and_storage_aliases_are_rejected_as_json_argument_errors() {
    let f = Fixture::new();
    let before = tree_snapshot(f.root.path());
    for flag in ["--target", "-o", "--output-dir"] {
        let output = f.run(&["--all", flag, f.target.to_str().unwrap(), "--json"]);
        let value = object(&output, 125);
        assert_eq!(value["status"], "error");
        assert!(value["source"].is_null());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("unexpected argument"),
            "{output:?}"
        );
        assert_eq!(tree_snapshot(f.root.path()), before);
    }
}

#[test]
fn require_changes_blocks_empty_previews_and_execution_without_mutating() {
    let f = Fixture::new();
    for selection in [
        &["--path", "absent"][..],
        &["--include", "*.missing"],
        &["--all", "--exclude", "*.txt"],
    ] {
        for mode in [&["--dry-run", "--diff"][..], &["--dry-run"], &[]] {
            let flags = [selection, mode, &["--json"]].concat();
            let normal = object(&f.run(&flags), 0);
            assert!(normal["selected"].as_array().unwrap().is_empty());
            let strict = object(
                &f.run(&[flags.as_slice(), &["--require-changes"]].concat()),
                3,
            );
            assert_eq!(strict["status"], "blocked");
            assert!(strict["approval_id"].is_null());
            assert!(
                strict["blockers"][0]
                    .as_str()
                    .unwrap()
                    .contains("--require-changes")
            );
            f.unchanged();
        }
    }
    assert_eq!(f.run(&["--require-changes"]).status.code(), Some(2));
    let args = ["--path", "keep.txt", "--require-changes", "--json"];
    let preview = object(&f.run(&[&args[..], &["--dry-run"]].concat()), 0);
    let id = preview["approval_id"].as_str().unwrap();
    let result = object(&f.run(&[&args[..], &["--approved", id]].concat()), 0);
    assert_eq!(result["status"], "applied");
    assert_eq!(fs::read(f.target.join("keep.txt")).unwrap(), b"kept\n");
    assert!(!f.target.join("skip.txt").exists());
}

#[test]
fn stage_source_paths_includes_and_no_changes() {
    let f = Fixture::new();
    let preview = object(&f.run(&["--path", "keep.txt", "--dry-run", "--json"]), 0);
    assert_eq!(preview["source"]["stage"], f.stage.to_str().unwrap());
    assert_eq!(preview["selected"][0]["path"], "keep.txt");
    f.unchanged();
    let output = f.run(&["--include", "*.txt", "--json"]);
    assert_eq!(object(&output, 0)["status"], "applied");
    assert_eq!(fs::read(f.target.join("keep.txt")).unwrap(), b"kept\n");
    assert_eq!(fs::read(f.target.join("skip.txt")).unwrap(), b"skipped\n");
    assert_eq!(
        object(&f.run(&["--all", "--json"]), 0)["status"],
        "no_changes"
    );
}

#[test]
fn help_is_grouped_and_text_distinguishes_preflight_no_matches_and_success() {
    let f = Fixture::new();
    let output = f.run(&["--help"]);
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    let headings = ["Scope:", "Selection:", "Preview:", "Output:", "Storage:"];
    let positions = headings.map(|heading| {
        help.find(heading)
            .unwrap_or_else(|| panic!("{heading}: {help}"))
    });
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{help}");
    let output = f.run(&["--path", "missing"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("No matching staged changes"), "{text}");
    assert!(text.contains("Source: apply-cli-session"), "{text}");
    assert!(
        text.contains(&format!("Stage: {}", f.stage.display())),
        "{text}"
    );
    let output = f.run(&["--all"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Apply ID: "), "{text}");
    assert!(text.contains("Tests were not run automatically"), "{text}");
    assert!(text.contains("not a transaction"), "{text}");
    assert!(!text.contains("No target changes"), "{text}");

    let f = Fixture::new();
    fs::write(f.target.join("keep.txt"), b"concurrent\n").unwrap();
    let output = f.run(&["--path", "keep.txt"]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("No target changes were made (blocked during preflight)"),
        "{text}"
    );
    assert!(!text.contains("No matching staged changes"), "{text}");
}

#[test]
fn unresolved_source_is_one_json_error_and_diff_is_bounded_text() {
    let f = Fixture::new();
    let missing = cli(
        f.root.path(),
        &f.root.path().join("missing"),
        &["--all", "--json"],
    );
    let value = object(&missing, 1);
    assert!(value["source"].is_null());
    assert!(!missing.stderr.is_empty());
    let output = f.run(&["--path", "keep.txt", "--dry-run", "--diff"]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("+kept"));
    fs::write(f.stage.join("upper/keep.txt"), b"binary\0payload").unwrap();
    f.seal();
    let output = f.run(&["--path", "keep.txt", "--dry-run", "--diff"]);
    assert!(String::from_utf8_lossy(&output.stdout).contains("binary (text diff unavailable)"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("pvisor apply "));
    assert_eq!(fs::read_dir(&f.target).unwrap().count(), 0);
}

#[test]
fn printed_approval_preserves_shell_arguments_and_rejects_changed_inventory() {
    for stale in [false, true] {
        let f = Fixture::stopped();
        let file = "one's $draft.txt";
        f.observe(&[file, "other.txt", "skip.txt"]);
        for name in [file, "other.txt", "skip.txt"] {
            fs::write(f.stage.join("upper").join(name), "content\n").unwrap();
        }
        f.seal();
        let preview = f.run(&[
            "--path",
            file,
            "--path",
            "other.txt",
            "--include",
            "*.txt",
            "--exclude",
            "skip.txt",
            "--dry-run",
            "--diff",
        ]);
        assert!(preview.status.success(), "{preview:?}");
        let text = String::from_utf8(preview.stdout).unwrap();
        let command = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("pvisor apply "))
            .unwrap();
        assert!(command.contains("--approved selection-v1:"));
        if stale {
            fs::write(f.stage.join("upper/skip.txt"), "changed\n").unwrap();
        }
        let output = Command::new("/bin/sh")
            .args([
                "-c",
                &format!("exec \"$1\" apply {command}"),
                "sh",
                env!("CARGO_BIN_EXE_pvisor"),
            ])
            .current_dir(f.root.path())
            .env("HOME", f.root.path())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if stale { 3 } else { 0 }),
            "{output:?}"
        );
        assert_eq!(f.target.join(file).exists(), !stale);
        assert_eq!(f.target.join("other.txt").exists(), !stale);
        assert!(!f.target.join("skip.txt").exists());
    }
}

#[test]
fn apply_diff_reports_final_file_truncation_without_false_exact_fit_warning() {
    const LIMIT: usize = 256 * 1024;
    let f = Fixture::new();
    let render = |args: &[&str]| {
        f.seal();
        let before = tree_snapshot(f.root.path());
        let output = f.run(args);
        assert!(output.status.success());
        assert_eq!(tree_snapshot(f.root.path()), before);
        output
    };
    let args = ["--path", "keep.txt", "--dry-run", "--diff"];
    let initial = render(&args);
    let overhead = keep_diff_body(&initial).len() - b"kept\n".len();
    let mut exact = vec![b'x'; LIMIT - overhead];
    *exact.last_mut().unwrap() = b'\n';
    fs::write(f.stage.join("upper/keep.txt"), &exact).unwrap();
    let output = render(&args);
    assert_eq!(keep_diff_body(&output).len(), LIMIT);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("diff truncated"));

    let mut clipped = exact.clone();
    clipped.insert(0, b'x');
    fs::write(f.stage.join("upper/keep.txt"), clipped).unwrap();
    let output = render(&args);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("pvisor apply "));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .matches("diff truncated at 262144 bytes")
            .count(),
        1
    );

    fs::write(f.stage.join("upper/keep.txt"), exact).unwrap();
    let output = render(&[
        "--path",
        "keep.txt",
        "--path",
        "skip.txt",
        "--dry-run",
        "--diff",
    ]);
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(text.matches("diff truncated at 262144 bytes").count(), 1);
    assert!(!text.contains("--- a/skip.txt"));
}

#[test]
fn apply_diff_clips_to_a_genuine_utf8_prefix_within_budget() {
    const LIMIT: usize = 256 * 1024;
    let f = Fixture::new();
    let args = ["--path", "keep.txt", "--dry-run", "--diff"];
    let initial = f.run(&args);
    assert!(initial.status.success());
    let overhead = keep_diff_body(&initial).len() - b"kept\n".len();
    for character in ["é", "€", "😀"] {
        let cut = character.len() - 1;
        let padding = LIMIT - cut - overhead;
        fs::write(
            f.stage.join("upper/keep.txt"),
            format!("{}{character} suffix\n", "x".repeat(padding)),
        )
        .unwrap();
        f.seal();
        let before = tree_snapshot(f.root.path());
        let output = f.run(&args);
        assert!(output.status.success());
        assert_eq!(tree_snapshot(f.root.path()), before);
        let body = std::str::from_utf8(keep_diff_body(&output)).unwrap();
        let rendered = body
            .strip_suffix("diff truncated at 262144 bytes\n")
            .unwrap();
        assert_eq!(rendered.len(), LIMIT - cut, "{character}");
        assert!(!rendered.contains('\u{fffd}'));
        assert!(!rendered.contains(character));
    }
}

#[test]
fn hardlink_dependency_selection_rechecks_host_alias_after_preview_and_preserves_pending() {
    for host_edit in [false, true] {
        let f = Fixture::new();
        fs::write(f.target.join("source"), b"original").unwrap();
        fs::hard_link(f.target.join("source"), f.target.join("host-alias")).unwrap();
        let journal = f.stage.join("preimages");
        pvisor_overlay_core::stage::resume(
            &journal,
            pvisor_core::overlay::StageDurability::Strict,
            pvisor_core::overlay::StageRecording::On,
        )
        .unwrap();
        let core = pvisor_overlay_core::OverlayCore::open_existing(
            vec![f.target.clone()],
            f.stage.join("upper"),
            Some(f.stage.join("work")),
            vec![],
            Some(journal.clone()),
        )
        .unwrap();
        core.hard_link(Path::new("source"), Path::new("staged-alias"))
            .unwrap();
        fs::write(core.copy_up(Path::new("source")).unwrap(), b"staged").unwrap();
        drop(core);
        pvisor_overlay_core::stage::seal(&f.stage.join("upper"), &journal).unwrap();

        // The upper hardlink group is an atomic dependency, not permission to
        // revive an explicitly excluded sibling.
        let blocked = object(
            &f.run(&[
                "--path",
                "staged-alias",
                "--exclude",
                "source",
                "--dry-run",
                "--json",
            ]),
            3,
        );
        assert_eq!(blocked["status"], "blocked", "{blocked}");
        assert!(
            blocked["blockers"]
                .to_string()
                .contains("hard-link sibling"),
            "{blocked}"
        );
        let preview = object(
            &f.run(&["--path", "staged-alias", "--dry-run", "--json"]),
            0,
        );
        assert_eq!(preview["status"], "ready", "{preview}");
        assert_eq!(preview["selected"].as_array().unwrap().len(), 1);
        assert_eq!(preview["required"].as_array().unwrap().len(), 1);
        assert_eq!(preview["selected"][0]["path"], "staged-alias");
        assert_eq!(preview["required"][0]["path"], "source");
        assert_eq!(preview["remaining"]["in_scope"], 2);
        assert_eq!(fs::read(f.target.join("source")).unwrap(), b"original");
        assert_eq!(fs::read(f.target.join("host-alias")).unwrap(), b"original");

        if host_edit {
            // Preview is not a reservation. Mutating the unselected host name
            // changes the selected source inode and must block the whole group.
            fs::write(f.target.join("host-alias"), b"later host edit").unwrap();
        }
        let value = object(
            &f.run(&["--path", "staged-alias", "--json"]),
            if host_edit { 3 } else { 0 },
        );
        if host_edit {
            assert_eq!(value["status"], "blocked", "{value}");
            assert!(value["execution"].is_null(), "{value}");
            assert!(!f.target.join("staged-alias").exists());
            assert_eq!(
                fs::read(f.target.join("source")).unwrap(),
                b"later host edit"
            );
            assert_eq!(fs::read(f.stage.join("upper/source")).unwrap(), b"staged");
            assert_eq!(
                fs::read(f.stage.join("upper/staged-alias")).unwrap(),
                b"staged"
            );
        } else {
            assert_eq!(value["status"], "applied", "{value}");
            assert_eq!(value["remaining"]["in_scope"], 2);
            assert_eq!(fs::read(f.target.join("source")).unwrap(), b"staged");
            assert_eq!(
                fs::metadata(f.target.join("source")).unwrap().ino(),
                fs::metadata(f.target.join("staged-alias")).unwrap().ino()
            );
            // Only copied-up aliases participate in upper dependency closure;
            // publication replaces a name, never writes through its host inode.
            assert_eq!(fs::read(f.target.join("host-alias")).unwrap(), b"original");
        }
        let accepted = object(&f.run(&["--path", "keep.txt", "--json"]), 0);
        assert_eq!(accepted["status"], "applied", "{accepted}");
        assert_eq!(
            accepted["remaining"]["in_scope"],
            if host_edit { 3 } else { 1 }
        );
        assert_eq!(
            fs::read(f.stage.join("upper/skip.txt")).unwrap(),
            b"skipped\n"
        );
        let dropped = f.drop_reviewed();
        assert!(dropped.status.success(), "{dropped:?}");
        assert_eq!(fs::read(f.target.join("keep.txt")).unwrap(), b"kept\n");
        assert!(!f.target.join("skip.txt").exists());
        assert_eq!(
            fs::read(f.target.join("host-alias")).unwrap(),
            if host_edit {
                b"later host edit".as_slice()
            } else {
                b"original"
            }
        );
        assert_eq!(
            fs::read(f.target.join("source")).unwrap(),
            if host_edit {
                b"later host edit".as_slice()
            } else {
                b"staged"
            }
        );
        assert_eq!(f.target.join("staged-alias").exists(), !host_edit);
    }
}

#[test]
fn selected_symlinks_do_not_accept_referents_or_write_through_host_aliases() {
    let f = Fixture::new();
    let sentinel = f.root.path().join("sentinel");
    fs::write(&sentinel, b"outside project").unwrap();
    let journal = f.stage.join("preimages");
    pvisor_overlay_core::stage::resume(
        &journal,
        pvisor_core::overlay::StageDurability::Strict,
        pvisor_core::overlay::StageRecording::On,
    )
    .unwrap();
    let core = pvisor_overlay_core::OverlayCore::open_existing(
        vec![f.target.clone()],
        f.stage.join("upper"),
        Some(f.stage.join("work")),
        vec![],
        Some(journal.clone()),
    )
    .unwrap();
    core.create_symlink(Path::new("pending-link"), Path::new("skip.txt"))
        .unwrap();
    core.create_symlink(Path::new("outside-link"), &sentinel)
        .unwrap();
    drop(core);
    pvisor_overlay_core::stage::seal(&f.stage.join("upper"), &journal).unwrap();
    let before = tree_snapshot(&sentinel);
    let value = object(
        &f.run(&["--path", "pending-link", "--path", "outside-link", "--json"]),
        0,
    );
    assert_eq!(value["status"], "applied", "{value}");
    assert!(value["required"].as_array().unwrap().is_empty(), "{value}");
    assert_eq!(value["remaining"]["in_scope"], 2);
    assert_eq!(
        fs::read_link(f.target.join("pending-link")).unwrap(),
        Path::new("skip.txt")
    );
    assert_eq!(
        fs::read_link(f.target.join("outside-link")).unwrap(),
        sentinel
    );
    assert!(!f.target.join("skip.txt").exists());
    assert_eq!(
        fs::read(f.stage.join("upper/skip.txt")).unwrap(),
        b"skipped\n"
    );
    let dropped = f.drop_reviewed();
    assert!(dropped.status.success(), "{dropped:?}");
    assert!(!f.target.join("skip.txt").exists());
    assert_eq!(
        fs::read_link(f.target.join("pending-link")).unwrap(),
        Path::new("skip.txt")
    );
    assert_eq!(
        fs::read_link(f.target.join("outside-link")).unwrap(),
        sentinel
    );
    assert_eq!(tree_snapshot(&sentinel), before);
}

#[test]
fn target_type_conflicts_block_the_whole_batch_and_allow_selective_retry_then_drop() {
    for kind in ["file", "nonempty-directory", "symlink"] {
        let f = Fixture::new();
        let conflict = f.target.join("skip.txt");
        let sentinel = f.root.path().join("sentinel.txt");
        fs::write(&sentinel, b"must not be overwritten\n").unwrap();
        match kind {
            "file" => fs::write(&conflict, b"concurrent creation\n").unwrap(),
            "nonempty-directory" => {
                fs::create_dir(&conflict).unwrap();
                fs::write(conflict.join("child.txt"), b"concurrent child\n").unwrap();
            }
            "symlink" => std::os::unix::fs::symlink(&sentinel, &conflict).unwrap(),
            _ => unreachable!(),
        }

        // keep.txt sorts before skip.txt. Even execution (not just preview) must
        // reject the entire plan before accepting that otherwise valid creation.
        let before = tree_snapshot(f.root.path());
        for dry_run in [true, false, false] {
            let mut options = vec!["--all", "--json"];
            if dry_run {
                options.push("--dry-run");
            }
            let value = object(&f.run(&options), 3);
            assert_eq!(value["status"], "blocked", "{kind}: {value}");
            assert!(!value["blockers"].as_array().unwrap().is_empty());
            assert!(value["execution"].is_null(), "{kind}: {value}");
            let mut after = tree_snapshot(f.root.path());
            if !dry_run {
                // Mutation admission opens session.lock with truncation. Unlike
                // preview, execution may update that empty lock's timestamps.
                // Preserve checks for its identity, mode and contents, and for
                // every other byte and metadata field in the fixture.
                let lock = Path::new("stage/session.lock");
                let previous = before.get(lock).unwrap();
                let current = after.get_mut(lock).unwrap();
                current.modified = previous.modified;
                current.changed = previous.changed;
            }
            assert_eq!(after, before, "{kind}, dry_run={dry_run}");
            assert!(!f.target.join("keep.txt").exists(), "{kind}");
            assert!(
                pvisor_overlay_core::apply::load_apply_records(&f.stage)
                    .unwrap()
                    .is_empty(),
                "{kind}"
            );
        }

        // Remove only the injected obstacle, then retry a subset. A failed
        // preflight must not poison the stage or consume either candidate.
        if kind == "nonempty-directory" {
            fs::remove_dir_all(&conflict).unwrap();
        } else {
            fs::remove_file(&conflict).unwrap();
        }
        let applied = object(&f.run(&["--path", "keep.txt", "--json"]), 0);
        assert_eq!(applied["status"], "applied", "{kind}: {applied}");
        assert_eq!(applied["remaining"]["in_scope"], 1);
        assert_eq!(fs::read(f.target.join("keep.txt")).unwrap(), b"kept\n");
        assert!(!conflict.exists());
        assert_eq!(
            pvisor_overlay_core::apply::load_apply_records(&f.stage)
                .unwrap()
                .len(),
            1
        );
        let reviewed = f.review_id();
        for _ in 0..2 {
            let dropped = Command::new(env!("CARGO_BIN_EXE_pvisor"))
                .arg("drop")
                .arg(&f.stage)
                .args(["--reviewed", &reviewed])
                .current_dir(f.root.path())
                .env("HOME", f.root.path())
                .env("PVISOR_RUN_HOME", f.root.path().join("runs"))
                .output()
                .unwrap();
            assert!(dropped.status.success(), "{kind}: {dropped:?}");
            assert_eq!(fs::read(f.target.join("keep.txt")).unwrap(), b"kept\n");
            assert!(!conflict.exists());
            assert_eq!(fs::read(&sentinel).unwrap(), b"must not be overwritten\n");
            let record = pvisor::ExecutionRecord::read(&f.stage).unwrap();
            assert_eq!(
                record.overlay.unwrap().state,
                pvisor_core::overlay::OverlayState::Discarded
            );
        }
    }
}

#[test]
fn preview_conflict_never_publishes_an_apply_ledger() {
    let f = Fixture::new();
    // The staged creation's preimage is absent. Concurrent target creation conflicts.

    fs::write(f.target.join("keep.txt"), b"concurrent\n").unwrap();
    let output = f.run(&["--path", "keep.txt", "--dry-run", "--json"]);
    let value = object(&output, 3);
    assert_eq!(value["status"], "blocked");
    assert!(!value["blockers"].as_array().unwrap().is_empty());
    assert_eq!(
        fs::read(f.target.join("keep.txt")).unwrap(),
        b"concurrent\n"
    );
    assert!(
        pvisor_overlay_core::apply::load_apply_records(&f.stage)
            .unwrap()
            .is_empty()
    );
}

const PTY: &str = r#"
import os, pty, select, signal, subprocess, sys, termios, time
binary, root, stage, mode, read_size = sys.argv[1:]
def publish_revision():
    for name in ['upper', 'preimages']:
        os.rename(os.path.join(stage, name), os.path.join(root, 'old-' + name))
        os.rename(os.path.join(root, 'next-' + name), os.path.join(stage, name))
pid, master = pty.fork()
if pid == 0:
    os.chdir(root)
    initial = termios.tcgetattr(0)
    initial[3] |= termios.ICANON | termios.ECHO | termios.ISIG
    initial[0] |= termios.IXON | termios.ICRNL
    # Non-default values catch restoration to defaults instead of the saved mode.
    initial[6][termios.VMIN] = 7
    initial[6][termios.VTIME] = 3
    termios.tcsetattr(0, termios.TCSANOW, initial)
    # Darwin sets PENDIN on a noncanonical -> canonical transition. A readiness
    # check processes pending input without reading/flushing it or masking flags.
    def terminal_state():
        select.select([0], [], [], 0)
        return termios.tcgetattr(0)
    saved = terminal_state()
    args = [binary, 'apply', stage]
    if mode == 'exclude': args += ['-i', '--all', '--exclude', 'keep.*']
    if mode == 'exclude_conflict': args += ['-i', '--exclude', 'skip.*']
    if mode == 'apply_excluding_conflict': args += ['-i', '--exclude', 'keep.*']
    if mode.startswith('tree_'): args += ['--interactive', '--all']
    if mode == 'tree_exclude': args += ['--exclude', 'src/b']
    child = subprocess.Popen(args)
    code = child.wait()
    actual = terminal_state()
    restored = actual == saved
    if not restored:
        fields = ['iflag', 'oflag', 'cflag', 'lflag', 'ispeed', 'ospeed', 'cc']
        differences = [(name, before, after)
                       for name, before, after in zip(fields, saved, actual)
                       if before != after]
        os.write(1, ('TERMIOS DIFF (field, saved, actual): %r\n' % differences).encode())
    os.write(1, ('RESTORED:%s EXIT:%s\n' % (int(restored), code)).encode())
    os._exit(0 if restored and code == (0 if mode in ('apply', 'apply_excluding_conflict', 'tree_apply') else 130) else 41)
output = bytearray()
state = 0
deadline = time.monotonic() + 20
def picker_ready():
    # A PTY is a byte stream. The title precedes the rows, and even a row's
    # exclusion suffix may arrive in a later read. Use complete fixture rows.
    title = b'Enter preview, q quit'
    if title not in output: return False
    rows = output.rsplit(title, 1)[1]
    if mode.startswith('tree_'): return b'"src/b"' in rows
    return b'"keep.txt"' in rows and b'"skip.txt"' in rows
try:
    while time.monotonic() < deadline:
        ready, _, _ = select.select([master], [], [], .1)
        if ready:
            try: chunk = os.read(master, int(read_size))
            except OSError: break
            if not chunk: break
            output.extend(chunk)
            assert len(output) < 200000, bytes(output)
            # All UI assertions and the restoration receipt concern complete
            # lines, not arbitrary read boundaries (including one-byte reads).
            if not output.endswith(b'\n'): continue
            if state == 0 and picker_ready():
                if mode == 'tree_exclude':
                    assert b'[-] "src/b" (excluded)' in output, bytes(output)
                    output.clear(); os.write(master, b'n \x1b[B\x1b[B d'); state = 15
                elif mode == 'tree_changed':
                    output.clear(); os.write(master, b'\r'); state = 13
                elif mode.startswith('tree_'):
                    assert output.count(b'[x]') == 3, bytes(output)
                    output.clear(); os.write(master, b'\x1b[B\x1b[B \r'); state = 10
                elif mode == 'quit': os.write(master, b'q'); state = 5
                elif mode == 'exclude':
                    output.clear(); os.write(master, b'n \r'); state = 4
                elif mode == 'escape':
                    output.clear(); os.write(master, b'\x1b'); state = 7
                elif mode == 'apply_excluding_conflict':
                    assert b'(excluded)' in output, bytes(output)
                    output.clear(); os.write(master, b'a\r'); state = 9
                else:
                    assert b'[x]' not in output, bytes(output)
                    os.write(master, b'an\x1b[B\x1b[A \r'); state = 1
            assert b'selection-v1:' not in output and b'Selection ID:' not in output, bytes(output)
            if state == 10 and b'[y] apply' in output:
                rows, preview = output.rsplit(b'Enter preview, q quit', 1)[1].split(b'apply: ready', 1)
                assert b'[~] "src"' in rows and b'[x] "src/a"' in rows and b'> [ ] "src/b"' in rows, bytes(output)
                assert b'selected: 1' in preview and b'Added "src/a"' in preview, bytes(output)
                assert b'required: 1' in preview and b'Added "src"' in preview.split(b'required: 1')[1], bytes(output)
                assert b'"src/b"' not in preview and b'Would remain staged: 1' in preview, bytes(output)
                if mode == 'tree_apply':
                    os.write(master, b'y'); state = 5
                else:
                    output.clear(); os.write(master, b'b'); state = 11
            if state == 11 and picker_ready():
                assert b'> [~] "src"' in output and b'[ ] "src/b"' in output, bytes(output)
                output.clear(); os.write(master, b'  \r'); state = 12
            if state == 12 and b'Select at least one path.' in output:
                assert output.count(b'[x]') == 3, bytes(output)
                os.write(master, b'q'); state = 5
            if state == 13 and b'[y] apply' in output:
                assert b'selected: 3' in output, bytes(output)
                publish_revision()
                output.clear(); os.write(master, b'y'); state = 14
            if state == 14 and b'[y] apply' in output:
                assert b'plan changed' in output and b'[ ] "src/c"' in output, bytes(output)
                preview = output.rsplit(b'apply: ready', 1)[1]
                assert b'selected: 2' in preview and b'required: 1' in preview, bytes(output)
                assert b'"src/c"' not in preview, bytes(output)
                os.write(master, b'q'); state = 5
            if state == 15 and b'[y] apply' in output:
                preview = output.split(b'apply: ready', 1)[1]
                assert b'selected: 2' in preview and b'required: 0' in preview, bytes(output)
                assert b'"src/a"' in preview and b'src/b' not in preview, bytes(output)
                os.write(master, b'q'); state = 5
            if state == 1 and (b'[y] apply' in output or b'(apply blocked)' in output):
                if mode == 'exclude_conflict':
                    assert b'blocker:' in output and b'(apply blocked)' in output, bytes(output)
                    assert b'No target changes were made (blocked during preflight)' in output, bytes(output)
                    assert b'[y] apply' not in output, bytes(output)
                    os.write(master, b'yq'); state = 5
                else: assert b'selected: 1' in output, bytes(output)
                if mode == 'exclude_conflict': pass
                elif mode == 'refresh':
                    publish_revision()
                    output.clear(); os.write(master, b'b'); state = 6
                elif mode == 'apply':
                    output.clear(); os.write(master, b'a'); state = 16
                elif mode == 'changed':
                    publish_revision()
                    output.clear(); os.write(master, b'y'); state = 3
                else: os.write(master, b'b'); state = 2; output.clear()
            if state == 16 and b'[y] apply' in output:
                assert b'Nothing applied' in output, bytes(output)
                assert not os.path.exists(os.path.join(root, 'project', 'keep.txt')), bytes(output)
                os.write(master, b'y'); state = 5
            if state == 2 and picker_ready():
                os.write(master, b'q'); state = 5
            if state == 4 and b'Select at least one path.' in output:
                output.clear(); os.write(master, b'a\r'); state = 8
            if state == 8 and b'[y] apply' in output:
                assert b'selected: 1' in output and b'"skip.txt"' in output, bytes(output)
                assert b'"keep.txt"' not in output.split(b'selected: 1', 1)[1], bytes(output)
                os.write(master, b'q'); state = 5
            if state == 9 and b'[y] apply' in output:
                assert b'selected: 1' in output and b'"skip.txt"' in output, bytes(output)
                assert b'(apply blocked)' not in output, bytes(output)
                assert b'"keep.txt"' not in output.split(b'selected: 1', 1)[1], bytes(output)
                os.write(master, b'y'); state = 5
            if state == 6 and picker_ready() and b'"fresh.txt"' in output:
                os.write(master, b'q'); state = 5
            if state == 7 and picker_ready():
                os.write(master, b'q'); state = 5
            if state == 3 and b'plan changed' in output and b'[y] apply' in output:
                assert not os.path.exists(os.path.join(root, 'project', 'keep.txt')), bytes(output)
                os.write(master, b'q'); state = 5
        if b'RESTORED:' in output and output.endswith(b'\n'): break
    else: raise AssertionError('PTY timeout: ' + repr(bytes(output)))
    _, status = os.waitpid(pid, 0)
    assert status == 0, (status, bytes(output))
    assert b'RESTORED:1' in output, bytes(output)

except BaseException:
    try: os.kill(pid, signal.SIGKILL)
    except ProcessLookupError: pass
    raise
finally: os.close(master)
print(output.decode(errors='replace'))
"#;
#[test]
fn real_pty_quit_back_apply_and_exclusion_restore_terminal() {
    run_pty_modes(65536);
}

#[test]
fn real_pty_fragmented_output_preserves_apply_contracts() {
    run_pty_modes(1);
}

fn write_tree(f: &Fixture) {
    let src = f.stage.join("upper/src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a"), b"kept\n").unwrap();
    fs::write(src.join("b"), b"pending\n").unwrap();
}

#[test]
fn real_pty_picker_partial_directory_and_recursive_script_path() {
    let f = Fixture::stopped();
    f.observe(&["src", "src/a", "src/b"]);
    write_tree(&f);
    f.seal();
    let recursive = object(&f.run(&["--path", "src", "--dry-run", "--json"]), 0);
    assert_eq!(recursive["selected"].as_array().unwrap().len(), 3);
    for size in [65536, 1] {
        run_pty(&f, "tree_preview", size);
        run_pty(&f, "tree_exclude", size);
    }
    assert!(!f.target.join("src").exists());
    assert!(!f.stage.join("apply-ledger.json").exists());
}

#[test]
fn real_pty_picker_stale_subtree_requires_fresh_confirmation() {
    let f = Fixture::stopped();
    f.observe(&["src", "src/a", "src/b", "src/c"]);
    write_tree(&f);
    f.seal();
    run_pty(&f, "tree_changed", 1);
    assert!(!f.target.join("src").exists());
    assert!(!f.stage.join("apply-ledger.json").exists());
}

#[test]
fn real_pty_picker_partial_directory_apply_leaves_unchecked_child() {
    let f = Fixture::stopped();
    f.observe(&["src", "src/a", "src/b"]);
    write_tree(&f);
    f.seal();
    let output = run_pty(&f, "tree_apply", 65536);
    assert!(output.contains("Remaining staged: 1"), "{output}");
    assert!(
        output.contains("--files") && output.contains("pvisor drop -i "),
        "{output}"
    );
    assert_eq!(fs::read(f.target.join("src/a")).unwrap(), b"kept\n");
    assert!(!f.target.join("src/b").exists());
    assert_eq!(fs::read(f.stage.join("upper/src/b")).unwrap(), b"pending\n");
    let remaining = object(&f.run(&["--all", "--dry-run", "--json"]), 0);
    assert_eq!(remaining["selected"].as_array().unwrap().len(), 1);
    assert_eq!(remaining["selected"][0]["path"], "src/b");
}

fn run_pty(f: &Fixture, mode: &str, read_size: usize) -> String {
    if matches!(mode, "changed" | "refresh" | "tree_changed") {
        let upper = f.root.path().join("next-upper");
        let journal = f.root.path().join("next-preimages");
        for (name, next) in [("upper", &upper), ("preimages", &journal)] {
            pvisor_overlay_core::apply::restore_overlay_upper(&f.stage.join(name), next).unwrap();
        }
        match mode {
            "tree_changed" => fs::write(upper.join("src/c"), b"fresh\n"),
            "refresh" => fs::write(upper.join("fresh.txt"), b"fresh\n"),
            _ => fs::write(upper.join("keep.txt"), b"changed after preview\n"),
        }
        .unwrap();
        pvisor_overlay_core::stage::seal(&upper, &journal).unwrap();
    }
    let output = Command::new("python3")
        .args(["-c", PTY, env!("CARGO_BIN_EXE_pvisor")])
        .arg(f.root.path())
        .arg(&f.stage)
        .arg(mode)
        .arg(read_size.to_string())
        .output()
        .unwrap();
    assert!(output.status.success(), "{mode}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn run_pty_modes(read_size: usize) {
    for mode in [
        "quit",
        "back",
        "apply",
        "exclude",
        "changed",
        "refresh",
        "escape",
        "exclude_conflict",
        "apply_excluding_conflict",
    ] {
        let f = Fixture::new();
        if matches!(mode, "exclude_conflict" | "apply_excluding_conflict") {
            fs::write(f.target.join("keep.txt"), b"concurrent\n").unwrap();
        }
        run_pty(&f, mode, read_size);
        if mode == "apply" {
            assert_eq!(fs::read(f.target.join("keep.txt")).unwrap(), b"kept\n");
            assert!(!f.target.join("skip.txt").exists());
        } else if mode == "apply_excluding_conflict" {
            assert_eq!(
                fs::read(f.target.join("keep.txt")).unwrap(),
                b"concurrent\n"
            );
            assert_eq!(fs::read(f.target.join("skip.txt")).unwrap(), b"skipped\n");
            assert!(f.stage.join("upper/keep.txt").exists());
        } else if mode == "exclude_conflict" {
            assert_eq!(
                fs::read(f.target.join("keep.txt")).unwrap(),
                b"concurrent\n"
            );
            assert!(!f.target.join("skip.txt").exists());
            assert!(
                pvisor_overlay_core::apply::load_apply_records(&f.stage)
                    .unwrap()
                    .is_empty()
            );
        } else if mode == "changed" {
            assert_eq!(fs::read_dir(&f.target).unwrap().count(), 0);
            assert!(
                pvisor_overlay_core::apply::load_apply_records(&f.stage)
                    .unwrap()
                    .is_empty()
            );
        } else {
            f.unchanged();
        }
    }
}
