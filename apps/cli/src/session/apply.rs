//! Apply presentation and terminal ownership. Runtime owns planning and mutation.
use anyhow::Context;
use clap::Args;
use pvisor::session_service::{
    ApplyCommandRemaining, ApplyCommandRequest, ApplyCommandResponse, ServiceContext,
    SessionSelection, SessionService,
};
use pvisor::{ApplySelection, ExecutionRecord};
use pvisor_core::overlay::ChangeEntryType;
use pvisor_overlay_core::apply::CompiledApplySelection;
use std::collections::HashSet;
use std::io::{IsTerminal, Write};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApplyArgs {
    #[arg(skip)]
    #[serde(skip)]
    version: Option<String>,
    #[arg(long, hide = true)]
    #[serde(default)]
    pub(crate) no_hints: bool,
    #[arg(skip)]
    #[serde(skip)]
    container: Option<super::stage_source::ContainerHint>,
    #[arg(skip)]
    #[serde(skip)]
    target: Option<pvisor_core::host_protocol::SessionTarget>,
    /// Container name/ID, task ID, stage directory or workspace selector; internal stage paths are refused.
    #[arg(value_name = "SOURCE")]
    pub selector: PathBuf,
    /// Select a staged bind by its exact path inside the container.
    #[arg(long, value_name = "GUEST_PATH")]
    #[serde(default)]
    pub mount: Option<PathBuf>,
    /// Check the entire reviewed inventory, not the path selection.
    #[arg(long, value_name = "ID")]
    #[serde(default)]
    pub reviewed: Option<String>,
    /// Require the exact nonempty selection and dependencies from a dry run's approval_id.
    #[arg(long, value_name = "ID", conflicts_with_all = ["reviewed", "interactive"])]
    #[serde(default)]
    pub approved: Option<String>,
    /// Apply recorded system-root changes as root instead of the project scope.
    /// Requires a root-created stage in root-controlled storage; sudo apply of
    /// another user's stage is unsupported by same-UID task locks. This is not an
    /// atomic system upgrade: filtering package files separately from package
    /// metadata can leave the system/package database inconsistent.
    #[arg(long, help_heading = "Scope")]
    #[serde(default)]
    pub rootfs: bool,
    /// Select a path and descendants relative to the project root (or / for --rootfs), not the current directory. Repeatable.
    #[arg(
        long = "path",
        value_name = "RELATIVE_PATH",
        help_heading = "Selection"
    )]
    pub paths: Vec<PathBuf>,
    /// Include staged paths matching this glob. Repeatable.
    #[arg(long, value_name = "GLOB", help_heading = "Selection")]
    pub include: Vec<String>,
    /// Exclude staged paths matching this glob. Repeatable.
    #[arg(long, value_name = "GLOB", help_heading = "Selection")]
    pub exclude: Vec<String>,
    /// Select every change in scope; exclusions remain effective.
    #[arg(long, conflicts_with_all = ["paths", "include"], help_heading = "Selection")]
    pub all: bool,
    /// Exit 3 (blocked) if the explicit selection matches no changes. Does not require every path to match.
    #[arg(long, conflicts_with = "interactive", help_heading = "Selection")]
    #[serde(default)]
    pub require_changes: bool,
    /// Choose paths with a terminal picker. Press d to preview, then y to apply or q to quit.
    #[arg(long, short = 'i', conflicts_with_all = ["dry_run", "json"], help_heading = "Selection")]
    #[serde(default)]
    pub interactive: bool,
    /// Preview without writing the target or publishing an apply ledger.
    #[arg(long, help_heading = "Preview")]
    #[serde(default)]
    pub dry_run: bool,
    /// Include bounded selected-file diffs in the same locked preview (text or --json).
    #[arg(long, requires = "dry_run", help_heading = "Preview")]
    #[serde(default)]
    pub diff: bool,
    /// Emit one JSON object; requires --all, --path or --include.
    #[arg(long, conflicts_with = "interactive", help_heading = "Output")]
    #[serde(default)]
    pub json: bool,
    /// Task lookup storage.
    #[arg(long, value_name = "DIR", default_value_os_t = pvisor::default_session_home(), hide_default_value = true, help_heading = "Storage")]
    pub store: PathBuf,
}

pub(crate) fn run(mut args: ApplyArgs) -> i32 {
    let positive = args.all || !args.paths.is_empty() || !args.include.is_empty();
    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let picker = args.interactive || (!positive && args.exclude.is_empty() && tty);
    let invalid_selection = args
        .paths
        .iter()
        .map(PathBuf::as_path)
        .chain(args.include.iter().chain(&args.exclude).map(Path::new))
        .any(|path| {
            path.as_os_str().is_empty()
                || path.is_absolute()
                || path.components().any(|c| {
                    matches!(
                        c,
                        Component::ParentDir | Component::RootDir | Component::Prefix(_)
                    )
                })
        });
    let invalid = if args
        .approved
        .as_deref()
        .is_some_and(|id| !id.starts_with("selection-v1:"))
        || args.approved.is_some() && !positive
    {
        Some("--approved requires a preview approval_id and the same explicit selection")
    } else if invalid_selection {
        Some("apply selection must be relative without '..'")
    } else if args.require_changes && !positive {
        Some("--require-changes requires --path, --include or --all")
    } else if args.json && !positive {
        Some("--json requires --all, --path or --include")
    } else if picker && !tty {
        Some("interactive apply requires both stdin and stdout to be terminals")
    } else if picker && (args.dry_run || args.json) {
        Some("interactive apply cannot use --dry-run or --json")
    } else if !positive && !picker {
        Some("apply requires --all, --path or --include (or --interactive on a terminal)")
    } else {
        None
    };
    if let Some(message) = invalid {
        render_error(args.json, args.dry_run, message);
        return 2;
    }
    let result = (|| {
        if let Some((source, version)) = super::stage_source::split_version(&args.selector)? {
            anyhow::ensure!(
                !version.contains("..") && !args.rootfs && args.mount.is_none(),
                "apply a single project version without --rootfs or --mount"
            );
            args.selector = source;
            args.version = Some(version);
        }
        let source = crate::session::stage_source::resolve(
            Some(&args.selector),
            &args.store,
            args.mount.as_deref(),
            super::stage_source::MountHint::Select,
        )?;
        args.selector = source
            .apply_selector
            .unwrap_or_else(|| source.record.stage_dir());
        args.target = Some((&source.record).into());
        args.container = source.container;
        args.mount = None;
        if picker {
            args.interactive = true;
            interactive(&mut args)
        } else {
            let response = if args.diff {
                preview_diff(&args, None)?
            } else {
                let response = check_selection(&args, request(&args, args.dry_run, None)?);
                render(&response, &args)?;
                response
            };
            Ok(exit_code(&response))
        }
    })();
    match result {
        Ok(code) => code,
        Err(error) => {
            render_error(args.json, args.dry_run, &format!("{error:#}"));
            1
        }
    }
}

pub(crate) fn render_error(json: bool, dry_run: bool, message: &str) {
    eprintln!("{message}");
    if json {
        println!(
            "{}",
            serde_json::json!({
                "schema_version": 1, "operation": "apply",
                "mode": if dry_run { "preview" } else { "execute" }, "status": "error",
                "source": null, "scope": null, "selected": [], "required": [],
                "blockers": [message], "remaining": {"in_scope": null, "outside_scope": null},
                "execution": null, "candidates": [], "plan": null, "picker": null
            })
        );
    }
}

impl ApplyArgs {
    fn context(&self) -> ServiceContext<'_> {
        ServiceContext {
            expected_target: self.target.as_ref(),
            ..Default::default()
        }
    }
}

fn request(
    args: &ApplyArgs,
    dry_run: bool,
    expected_plan: Option<String>,
) -> anyhow::Result<ApplyCommandResponse> {
    let request = apply_request(args, dry_run, expected_plan);
    if let Some(version) = &args.version {
        return SessionService::apply_version(&args.context(), request, version, |_, _| Ok(()));
    }
    SessionService::apply_command(&args.context(), request)
}

fn apply_request(
    args: &ApplyArgs,
    dry_run: bool,
    expected_plan: Option<String>,
) -> ApplyCommandRequest {
    ApplyCommandRequest {
        session: SessionSelection {
            selector: Some(args.selector.clone()),
            storage: args.store.clone(),
        },

        rootfs: args.rootfs,
        selection: ApplySelection {
            paths: args.paths.clone(),
            includes: args.include.clone(),
            excludes: args.exclude.clone(),
        },
        all: args.all,
        dry_run,
        expected_plan: expected_plan
            .or_else(|| args.approved.clone())
            .or_else(|| args.reviewed.clone()),
    }
}

// The service returns before any write on empty selections. Apply the CLI
// policy to that same observation rather than racing a second inventory read.
fn check_selection(args: &ApplyArgs, mut response: ApplyCommandResponse) -> ApplyCommandResponse {
    if args.require_changes
        && matches!(response.status.as_str(), "ready" | "no_changes")
        && response.selected.is_empty()
        && response.required.is_empty()
    {
        response.status = "blocked".into();
        response.blockers.push("--require-changes: no matching staged changes; check the project-relative selection and generator output".into());
    }
    response
}

const DIFF_DISPLAY_LIMIT: usize = 512 * 1024;
const DIFF_DISPLAY_NOTICE: &str = "diff and notices truncated at the display limit\n";

#[derive(Default, serde::Serialize)]
struct DiffSummary {
    complete: bool,
    skipped_files: usize,
    truncated: bool,
}

fn preview_diff(
    args: &ApplyArgs,
    expected_plan: Option<String>,
) -> anyhow::Result<ApplyCommandResponse> {
    let mut text = String::new();
    let mut summary = DiffSummary::default();
    let request = apply_request(args, true, expected_plan);
    let observe = |record: &ExecutionRecord, preview: &ApplyCommandResponse| {
        collect_diff(record, preview, &mut text, &mut summary)
    };
    let response = if let Some(version) = &args.version {
        SessionService::apply_version(&args.context(), request, version, observe)?
    } else {
        SessionService::observe_apply_preview(&args.context(), request, observe)?
    };
    let response = check_selection(args, response);
    if args.json && matches!(response.status.as_str(), "ready" | "no_changes") {
        #[derive(serde::Serialize)]
        struct Preview<'a> {
            #[serde(flatten)]
            response: &'a ApplyCommandResponse,
            diff: String,
            diff_summary: DiffSummary,
        }
        if text.len() > DIFF_DISPLAY_LIMIT {
            summary.truncated = true;
            let limit = DIFF_DISPLAY_LIMIT - DIFF_DISPLAY_NOTICE.len();
            text.truncate(crate::terminal::diff::bounded_text_prefix(text.as_bytes(), limit).len());
            text.push_str(DIFF_DISPLAY_NOTICE);
        }
        summary.complete = !summary.truncated && summary.skipped_files == 0;
        let preview = Preview {
            response: &response,
            diff: text,
            diff_summary: summary,
        };
        println!("{}", serde_json::to_string(&preview)?);
    } else {
        render(&response, args)?;
        if !summary.truncated && summary.skipped_files == 0 {
            print_approved_command(&response, args);
        }
        if !args.json && exit_code(&response) == 0 {
            print!("{text}");
        }
    }
    Ok(response)
}

fn display_source(response: &ApplyCommandResponse, args: &ApplyArgs) -> String {
    let mut source = args
        .container
        .as_ref()
        .map(|hint| hint.argument.clone())
        .unwrap_or_else(|| crate::terminal::shell::quote_path(&response.source.stage));
    if let Some(version) = &args.version {
        source.push('@');
        source.push_str(version);
    }
    source
}

fn print_approved_command(response: &ApplyCommandResponse, args: &ApplyArgs) {
    use crate::terminal::shell::quote_path;
    let Some(id) = &response.approval_id else {
        return;
    };
    if args.json || args.interactive || response.status != "ready" || !response.blockers.is_empty()
    {
        return;
    }
    let stage = &response.source.stage;
    if stage.to_str().is_none() || args.paths.iter().any(|p| p.to_str().is_none()) {
        return;
    }
    let mut command = format!(
        "pvisor apply {} --approved {id}",
        display_source(response, args)
    );
    if args.require_changes {
        command.push_str(" --require-changes");
    }
    if args.rootfs {
        command.push_str(" --rootfs");
    }
    if args.all {
        command.push_str(" --all");
    }
    for path in &args.paths {
        command.push_str(&format!(" --path={}", quote_path(path)));
    }
    for (option, patterns) in [("include", &args.include), ("exclude", &args.exclude)] {
        for pattern in patterns {
            command.push_str(&format!(" --{option}={}", quote_path(Path::new(pattern))));
        }
    }
    if !command.chars().any(char::is_control) {
        println!(
            "Only after checking the preview, apply this exact selection (changes invalidate it):\n  {command}"
        );
    }
}

fn exit_code(response: &ApplyCommandResponse) -> i32 {
    match response.status.as_str() {
        "ready" | "preview" | "applied" | "no_changes" => 0,
        "blocked" => 3,
        _ => 1,
    }
}

fn render(response: &ApplyCommandResponse, args: &ApplyArgs) -> anyhow::Result<()> {
    if args.json {
        println!("{}", serde_json::to_string(response)?);
        for blocker in &response.blockers {
            eprintln!("{blocker}");
        }
        return Ok(());
    }
    if args.interactive
        && args.no_hints
        && response.status == "applied"
        && response
            .execution
            .as_ref()
            .is_some_and(|e| e.ledger_confirmed && !e.recovery_required && e.error.is_none())
    {
        return Ok(());
    }
    println!("apply: {}", response.status);
    if args.container.is_some() || args.version.is_some() {
        println!("Source: {}", display_source(response, args));
    } else if !args.interactive {
        println!("Source: {}", response.source.session_id);
        println!("Stage: {}", response.source.stage.display());
    }
    if let Some(target) = &response.scope.target {
        println!("{} target: {}", response.scope.kind, target.display());
    }
    if !args.interactive
        && let Some(id) = &response.approval_id
    {
        println!("Selection ID: {id}");
        println!(
            "Removing --dry-run alone starts a new decision. Use --approved to bind this selection."
        );
    }
    for (name, changes) in [
        ("selected", &response.selected),
        ("required", &response.required),
    ] {
        println!("{name}: {}", changes.len());
        for change in changes {
            println!("  {:?} {:?}", change.kind, change.path);
        }
    }
    for blocker in &response.blockers {
        eprintln!("blocker: {blocker}");
    }
    if let Some(execution) = &response.execution {
        if args.version.is_none()
            && args.interactive
            && response.status == "applied"
            && execution.ledger_confirmed
            && !execution.recovery_required
            && execution.error.is_none()
            && let (Some(inside), Some(outside)) = (
                response.remaining.in_scope,
                response.remaining.outside_scope,
            )
        {
            println!("Apply succeeded. Verify the files; tests were not run.");
            if inside == 0 && outside == 0 {
                println!("No pending changes in this stage.");
            } else if args.no_hints {
                println!("Remaining staged: {inside} in scope, {outside} outside.");
            } else {
                let stage = args
                    .container
                    .as_ref()
                    .filter(|hint| hint.mounted || !Path::new(&hint.argument).exists())
                    .map(|hint| hint.argument.clone())
                    .unwrap_or_else(|| crate::terminal::shell::quote_path(&response.source.stage));
                println!(
                    "Remaining staged: {inside} in scope, {outside} outside. Keep them for later or review before discarding:"
                );
                println!("  pvisor review {stage} --files");
                println!("  pvisor drop -i {stage}");
            }
            return Ok(());
        }
        if (!args.interactive || execution.recovery_required || execution.error.is_some())
            && let Some(apply_id) = &execution.apply_id
        {
            println!("Apply ID: {apply_id}");
        }
        println!(
            "execution: applied={}, ledger_confirmed={}, recovery_required={}",
            count(execution.applied),
            execution.ledger_confirmed,
            execution.recovery_required
        );
        if let Some(error) = &execution.error {
            eprintln!("{error}");
        }
    }
    if args.version.is_some() && response.status == "blocked" {
        let parent = args
            .container
            .as_ref()
            .map(|hint| hint.argument.clone())
            .unwrap_or_else(|| crate::terminal::shell::quote_path(&response.source.stage));
        println!(
            "No target changes were made. Check pvisor history {parent} --applied and pvisor review {} --diff",
            display_source(response, args)
        );
    } else if args.version.is_some() && response.status == "applied" {
        println!(
            "Saved selection applied. The current proposal and its versions were not consumed. Verify the target separately."
        );
    } else {
        println!("{}", outcome_for(response, &display_source(response, args)));
    }
    if !args.diff {
        print_approved_command(response, args);
    }
    Ok(())
}

fn count(value: Option<usize>) -> String {
    value.map_or_else(|| "unknown".into(), |n| n.to_string())
}

#[cfg(test)]
fn outcome(response: &ApplyCommandResponse) -> String {
    outcome_for(
        response,
        &crate::terminal::shell::quote_path(&response.source.stage),
    )
}

fn outcome_for(response: &ApplyCommandResponse, stage: &str) -> String {
    let execution = response.execution.as_ref();
    if execution.is_some_and(|e| e.recovery_required) {
        return format!(
            "Recovery required: some target changes may have been written. Preserve the stage, apply-ledger.json and target. Do not retry or drop.\nInspect recorded paths: pvisor review {stage} --history"
        );
    }
    if response.status == "error" || execution.is_some_and(|e| e.error.is_some()) {
        return "Apply failed. Some target changes may have been written. Preserve the stage and check the target and ledger before retrying or dropping.".into();
    }
    if response.status == "blocked" {
        return format!(
            "No target changes were made (blocked during preflight).\nResolve the blocker first. For a pending or unreadable ledger, preserve the stage and inspect: pvisor review {stage} --history\nReview again: pvisor review {stage} --diff"
        );
    }
    let ApplyCommandRemaining {
        in_scope,
        outside_scope,
    } = response.remaining;
    let scope = &response.scope.kind;
    let counts = format!(
        "{} in {scope} scope, {} outside {scope} scope",
        count(in_scope),
        count(outside_scope)
    );
    if response.mode == "preview" {
        let summary = if response.selected.is_empty() && response.required.is_empty() {
            "No matching staged changes.\nRemaining staged"
        } else {
            "Would remain staged"
        };
        return format!("Preview only; nothing was applied.\n{summary}: {counts}.");
    }
    let result = match response.status.as_str() {
        "no_changes" => "No matching staged changes",
        "applied" => {
            "Apply succeeded. Tests were not run automatically. Apply is not a transaction across files; validate the result separately."
        }
        _ => return "Apply outcome unknown. Check the stage and target before retrying.".into(),
    };
    if (in_scope, outside_scope) == (Some(0), Some(0)) {
        return format!("{result}\nNo pending changes in this stage.");
    }
    let view = if scope == "project" && outside_scope == Some(0) {
        "--diff"
    } else {
        "--json"
    };
    format!(
        "{result}\nRemaining staged: {counts}.\nReview before another selection: pvisor review {stage} {view}\nUse a fresh review ID for the next project apply or drop --reviewed. Drop discards all remaining changes in this stage, including changes outside project scope."
    )
}

struct Terminal(libc::termios);
impl Terminal {
    fn acquire() -> anyhow::Result<Self> {
        let mut saved = std::mem::MaybeUninit::uninit();
        anyhow::ensure!(
            unsafe { libc::tcgetattr(0, saved.as_mut_ptr()) } == 0,
            "read terminal mode: {}",
            std::io::Error::last_os_error()
        );
        let saved = unsafe { saved.assume_init() };
        let mut mode = saved;
        // Keep output translation, but receive Ctrl-C as a key so Drop restores mode.
        mode.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
        mode.c_iflag &= !(libc::IXON | libc::ICRNL);
        mode.c_cc[libc::VMIN] = 1;
        mode.c_cc[libc::VTIME] = 0;
        anyhow::ensure!(
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &mode) } == 0,
            "set terminal mode: {}",
            std::io::Error::last_os_error()
        );
        Ok(Self(saved))
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &self.0);
        }
    }
}
fn key() -> anyhow::Result<u8> {
    std::io::stdout().flush()?;
    read_key(libc::STDIN_FILENO, -1)?.context("terminal input closed")
}

fn sequence_key() -> anyhow::Result<Option<u8>> {
    read_key(libc::STDIN_FILENO, 100)
}

fn read_key(fd: libc::c_int, timeout_ms: libc::c_int) -> anyhow::Result<Option<u8>> {
    let mut input = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let mut byte = [0];
    loop {
        // SAFETY: poll borrows one live entry and read writes at most one byte.
        let ready = unsafe { libc::poll(&mut input, 1, timeout_ms) };
        if ready == 0 {
            return Ok(None);
        }
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error.into());
        }
        anyhow::ensure!(input.revents & libc::POLLIN != 0, "terminal input closed");
        let count = unsafe { libc::read(fd, byte.as_mut_ptr().cast(), 1) };
        if count == 1 {
            return Ok(Some(byte[0]));
        }
        if count == 0 {
            anyhow::bail!("terminal input closed");
        }
        let error = std::io::Error::last_os_error();
        if !matches!(
            error.kind(),
            std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
        ) {
            return Err(error.into());
        }
    }
}

#[derive(Default)]
struct PickerSelection {
    checked: HashSet<PathBuf>,
    partial: HashSet<PathBuf>,
}

impl PickerSelection {
    fn update(&mut self, eligible: &HashSet<PathBuf>) {
        self.checked.retain(|path| eligible.contains(path));
        // Runtime paths are recursive. Never submit an ancestor of an unchecked row.
        for path in eligible {
            if !self.checked.contains(path) {
                for parent in path.ancestors().skip(1) {
                    self.checked.remove(parent);
                }
            }
        }
        self.partial.clear();
        for path in &self.checked {
            for parent in path.ancestors().skip(1) {
                if eligible.contains(parent) && !self.checked.contains(parent) {
                    self.partial.insert(parent.to_owned());
                }
            }
        }
    }

    fn toggle(&mut self, eligible: &HashSet<PathBuf>, root: &Path) {
        let select = !self.checked.contains(root);
        for path in eligible {
            if path.starts_with(root) {
                if select {
                    self.checked.insert(path.clone());
                } else {
                    self.checked.remove(path);
                }
            }
        }
        self.update(eligible);
    }

    fn paths(&self) -> Vec<PathBuf> {
        self.checked
            .iter()
            .filter(|path| !path.ancestors().skip(1).any(|p| self.checked.contains(p)))
            .map(|path| {
                if path.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    path.clone()
                }
            })
            .collect()
    }
}

fn interactive(args: &mut ApplyArgs) -> anyhow::Result<i32> {
    let explicit = args.all || !args.paths.is_empty() || !args.include.is_empty();
    let mut initial = explicit
        .then(|| CompiledApplySelection::compile(&apply_request(args, true, None).selection))
        .transpose()?;
    let mut selection = PickerSelection::default();
    let mut refresh_preview = false;
    'refresh: loop {
        let mut inventory_args = args.clone();
        inventory_args.all = true;
        inventory_args.paths.clear();
        inventory_args.include.clear();
        let inventory = request(&inventory_args, true, None)?;
        args.selector = inventory.source.stage.clone();
        let Some(picker) = &inventory.picker else {
            render(&inventory, args)?;
            return Ok(3);
        };
        if inventory.candidates.is_empty() {
            render(&inventory, args)?;
            return Ok(exit_code(&inventory));
        }
        if let Some(target) = &inventory.scope.target {
            println!("{} target: {}", inventory.scope.kind, target.display());
        }
        for blocker in &inventory.blockers {
            println!("inventory blocker: {blocker}");
        }
        let excluded: HashSet<_> = picker.excluded.iter().copied().collect();
        let paths: Vec<_> = inventory
            .candidates
            .iter()
            .map(|change| change.relative_path())
            .collect();
        let eligible: HashSet<_> = paths
            .iter()
            .enumerate()
            .filter(|(i, _)| !excluded.contains(i))
            .map(|(_, path)| path.clone())
            .collect();
        if let Some(initial) = initial.take() {
            selection.checked.extend(
                eligible
                    .iter()
                    .filter(|path| initial.requested(path))
                    .cloned(),
            );
        }
        selection.update(&eligible);
        let _terminal = Terminal::acquire()?;
        let mut cursor = 0usize;
        loop {
            println!(
                "\nChoose paths: ↑/↓ move, space toggle subtree, [~] partial, a all, n none, d diff, Enter preview, q quit"
            );
            for (i, path) in paths.iter().enumerate() {
                println!(
                    "{} [{}] {:?}{}",
                    if i == cursor { ">" } else { " " },
                    if excluded.contains(&i) {
                        "-"
                    } else if selection.checked.contains(path) {
                        "x"
                    } else if selection.partial.contains(path) {
                        "~"
                    } else {
                        " "
                    },
                    path,
                    if excluded.contains(&i) {
                        " (excluded)"
                    } else {
                        ""
                    }
                );
            }
            let input = if std::mem::take(&mut refresh_preview) {
                b'\r'
            } else {
                key()?
            };
            match input {
                b'q' | 3 | 4 => return Ok(130),
                27 => {
                    if sequence_key()? == Some(b'[') {
                        match sequence_key()? {
                            Some(b'A') => cursor = cursor.saturating_sub(1),
                            Some(b'B') if cursor + 1 < paths.len() => cursor += 1,
                            _ => {}
                        }
                    }
                }
                b' ' if !excluded.contains(&cursor) => {
                    selection.toggle(&eligible, &paths[cursor]);
                }
                b'a' => {
                    selection.checked.clone_from(&eligible);
                    selection.partial.clear();
                }
                b'n' => selection = PickerSelection::default(),
                b'd' | b'\r' | b'\n' => {
                    if selection.checked.is_empty() {
                        println!("Select at least one path.");
                        continue;
                    }
                    args.all = false;
                    args.include.clear();
                    args.paths = selection.paths();
                    let mut preview = if input == b'd' {
                        preview_diff(args, inventory.plan.clone())?
                    } else {
                        let preview = request(args, true, inventory.plan.clone())?;
                        render(&preview, args)?;
                        preview
                    };
                    loop {
                        let can_apply = exit_code(&preview) == 0 && preview.approval_id.is_some();
                        if can_apply {
                            println!("[y] apply  [b] back  [d] diff  [q] quit");
                        } else {
                            println!("(apply blocked)  [b] back  [q] quit");
                        }
                        match key()? {
                            b'q' | 3 | 4 => return Ok(130),
                            b'b' => continue 'refresh,
                            b'd' if exit_code(&preview) == 0 && preview.plan.is_some() => {
                                preview = preview_diff(args, preview.plan.clone())?;
                            }
                            b'a' if can_apply => {
                                println!(
                                    "Nothing applied. Press y to apply or b to change the selection."
                                );
                            }
                            b'y' if can_apply => {
                                let execution = request(args, false, preview.approval_id.clone())?;
                                render(&execution, args)?;
                                if execution.status == "blocked" {
                                    // Reconcile exact checks before previewing a changed tree.
                                    refresh_preview = true;
                                    continue 'refresh;
                                } else {
                                    return Ok(exit_code(&execution));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn collect_diff(
    record: &ExecutionRecord,
    response: &ApplyCommandResponse,
    text: &mut String,
    summary: &mut DiffSummary,
) -> anyhow::Result<()> {
    use std::fmt::Write;
    let overlay = record
        .overlay
        .as_ref()
        .context("missing overlay for diff")?;
    let target = response
        .scope
        .target
        .as_ref()
        .context("missing target for diff")?;
    let prefix = if overlay.target == Path::new("/") && response.scope.kind == "project" {
        target.strip_prefix("/")?.to_path_buf()
    } else {
        PathBuf::new()
    };
    let mut remaining = 256 * 1024;
    for change in &response.selected {
        if text.len() >= DIFF_DISPLAY_LIMIT {
            summary.truncated = true;
            text.push_str(DIFF_DISPLAY_NOTICE);
            break;
        }
        if remaining == 0 {
            summary.truncated = true;
            text.push_str("diff truncated at 262144 bytes\n");
            break;
        }
        let relative = change.relative_path();
        anyhow::ensure!(
            relative
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
            "unsafe diff path"
        );
        let old = if change.old_type == Some(ChangeEntryType::File) {
            crate::terminal::diff::read_regular(target, &relative, 1024 * 1024)
        } else {
            Ok(vec![])
        };
        let new = if change.new_type == Some(ChangeEntryType::File) {
            crate::terminal::diff::read_regular(
                overlay.upper.path(),
                &prefix.join(&relative),
                1024 * 1024,
            )
        } else {
            Ok(vec![])
        };
        let (Ok(old), Ok(new)) = (old, new) else {
            summary.skipped_files += 1;
            writeln!(
                text,
                "{:?}: content diff skipped (unsafe, unreadable, special or large file)",
                change.path
            )?;
            continue;
        };
        if !crate::terminal::diff::is_text(&old) || !crate::terminal::diff::is_text(&new) {
            summary.skipped_files += 1;
            writeln!(text, "{:?}: binary (text diff unavailable)", change.path)?;
            continue;
        }
        if old.is_empty() && new.is_empty() {
            summary.skipped_files += 1;
            writeln!(
                text,
                "{:?}: metadata/symlink/directory change (no text diff)",
                change.path
            )?;
            continue;
        }
        let output = crate::terminal::diff::unified(&old, &new, &change.path)?;
        let prefix = crate::terminal::diff::bounded_text_prefix(&output, remaining);
        text.push_str(prefix);
        remaining -= prefix.len();
        if prefix.len() < output.len() {
            summary.truncated = true;
            text.push_str("diff truncated at 262144 bytes\n");
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pvisor::session_service::{ApplyCommandExecution, ApplyCommandScope, ApplyCommandSource};

    #[test]
    fn nonblocking_picker_waits_for_input_and_detects_closure() {
        use std::os::{fd::AsRawFd, unix::net::UnixStream};

        let (reader, mut writer) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let fd = reader.as_raw_fd();
        assert_eq!(read_key(fd, 10).unwrap(), None);
        writer.write_all(b"d").unwrap();
        assert_eq!(read_key(fd, 100).unwrap(), Some(b'd'));
        drop(writer);
        assert!(read_key(fd, 100).is_err());
    }

    #[test]
    fn picker_refresh_never_expands_checked_directories_to_new_children() {
        let mut eligible = ["src", "src/sub", "src/sub/a", "src/empty", "src2"]
            .map(PathBuf::from)
            .into_iter()
            .collect::<HashSet<_>>();
        let mut selection = PickerSelection::default();
        selection.toggle(&eligible, Path::new("src"));
        assert_eq!(selection.paths(), [Path::new("src")]);
        eligible.insert("src/sub/b".into());
        selection.update(&eligible);
        assert_eq!(
            selection.partial,
            HashSet::from([PathBuf::from("src"), PathBuf::from("src/sub")])
        );
        let mut paths = selection.paths();
        paths.sort();
        assert_eq!(paths, [Path::new("src/empty"), Path::new("src/sub/a")]);
        selection.toggle(&eligible, Path::new("src/sub"));
        assert!(selection.checked.contains(Path::new("src/sub/b")));
        selection.toggle(&eligible, Path::new("src/sub"));
        assert_eq!(selection.paths(), [Path::new("src/empty")]);
        eligible.remove(Path::new("src/empty"));
        selection.update(&eligible);
        assert!(selection.paths().is_empty());
        assert!(selection.partial.is_empty());
    }

    #[test]
    fn picker_distinguishes_byte_paths_with_identical_lossy_display() {
        use std::os::unix::ffi::OsStrExt;
        let raw = Path::new(std::ffi::OsStr::from_bytes(b"src/\xff"));
        let display = Path::new("src/�");
        let eligible = HashSet::from([PathBuf::from("src"), raw.into(), display.into()]);
        let mut selection = PickerSelection::default();
        selection.toggle(&eligible, Path::new("src"));
        selection.toggle(&eligible, display);
        assert_eq!(selection.paths(), [raw]);
        assert!(selection.partial.contains(Path::new("src")));
    }

    fn partial_apply() -> ApplyCommandResponse {
        ApplyCommandResponse {
            schema_version: 1,
            operation: "apply".into(),
            mode: "execute".into(),
            status: "applied".into(),
            source: ApplyCommandSource {
                workspace_version: None,
                session_id: "edit".into(),
                stage: "/stage with spaces".into(),
                execution_id: None,
                generation: Some(1),
            },
            scope: ApplyCommandScope {
                kind: "project".into(),
                target: Some("/project".into()),
            },
            selected: vec![
                serde_json::from_str(
                    r#"{"path":"kept","kind":"added","new_type":"file","mode":420}"#,
                )
                .unwrap(),
            ],
            required: vec![],
            blockers: vec![],
            remaining: ApplyCommandRemaining {
                in_scope: Some(0),
                outside_scope: Some(1),
            },
            execution: Some(ApplyCommandExecution {
                apply_id: Some("batch".into()),
                applied: Some(1),
                recovery_required: false,
                ledger_confirmed: true,
                error: None,
            }),
            candidates: vec![],
            plan: None,
            approval_id: None,
            picker: None,
        }
    }

    #[test]
    fn preview_projects_remaining_changes_without_claiming_acceptance() {
        let mut response = partial_apply();
        response.mode = "preview".into();
        response.status = "ready".into();
        response.execution = None;
        let text = outcome(&response);
        assert!(text.contains("Preview only; nothing was applied"));
        assert!(text.contains("Would remain staged: 0 in project scope, 1 outside project scope"));
        assert!(!text.contains("Apply succeeded"));
    }

    #[test]
    fn partial_apply_requires_fresh_review_until_both_counts_are_known_empty() {
        let mut response = partial_apply();
        let text = outcome(&response);
        assert!(text.contains("pvisor review '/stage with spaces' --json"));
        assert!(text.contains("fresh review ID"));
        response.remaining.outside_scope = None;
        assert!(outcome(&response).contains("unknown outside project scope"));
        response.remaining.outside_scope = Some(0);
        assert!(outcome(&response).contains("No pending changes"));
        response.remaining.in_scope = Some(1);
        assert!(outcome(&response).contains("pvisor review '/stage with spaces' --diff"));
    }

    #[test]
    fn no_match_and_blocked_preflight_never_claim_acceptance() {
        let mut response = partial_apply();
        response.execution = None;
        response.selected.clear();
        response.status = "no_changes".into();
        let text = outcome(&response);
        assert!(text.contains("No matching staged changes"));
        assert!(text.contains("1 outside project scope"));
        response.status = "blocked".into();
        let text = outcome(&response);
        assert!(text.contains("blocked during preflight"));
        assert!(!text.contains("No matching") && !text.contains("Apply succeeded"));
    }

    #[test]
    fn recovery_takes_priority_even_with_a_confirmed_commit() {
        let mut response = partial_apply();
        response.execution.as_mut().unwrap().recovery_required = true;
        let text = outcome(&response);
        assert!(text.contains("Recovery required") && text.contains("apply-ledger.json"));
        assert!(!text.contains("Apply succeeded") && !text.contains("--diff"));
        assert!(text.contains("pvisor review '/stage with spaces' --history"));
    }

    #[derive(Debug, clap::Parser)]
    struct ApplyParser {
        #[command(flatten)]
        args: ApplyArgs,
    }

    #[test]
    fn rootfs_apply_is_explicit_and_target_override_is_removed() {
        use clap::Parser;
        let ordinary = ApplyParser::try_parse_from(["apply", "stage", "--all"]).unwrap();
        assert!(!ordinary.args.rootfs);
        let rootfs = ApplyParser::try_parse_from(["apply", "stage", "--all", "--rootfs"]).unwrap();
        assert!(rootfs.args.rootfs);
        for target in ["/", "/tmp/workspace"] {
            let error = ApplyParser::try_parse_from([
                "apply", "stage", "--all", "--rootfs", "--target", target,
            ])
            .unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        }
    }

    #[test]
    fn rootfs_help_explains_upgrade_and_ownership_limits() {
        use clap::CommandFactory;
        let help = ApplyParser::command().render_long_help().to_string();
        for warning in [
            "not an atomic system upgrade",
            "package metadata",
            "same-UID task locks",
        ] {
            assert!(help.contains(warning), "{help}");
        }
    }
}
