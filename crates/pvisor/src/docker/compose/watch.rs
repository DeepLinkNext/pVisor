//! Development-only file watching. No host shell, mount or in-guest utility.
use super::*;
use build::filesystem::Ignore;
use copy::WatchRoot;
use std::path::Component;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Develop {
    watch: Vec<Rule>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Rebuild,
    Restart,
    Sync,
    #[serde(rename = "sync+restart")]
    SyncRestart,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    action: Action,
    path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ignore: Vec<String>,
    #[serde(
        default,
        deserialize_with = "values::boolean",
        skip_serializing_if = "std::ops::Not::not"
    )]
    initial_sync: bool,
}

impl Develop {
    pub(super) fn resolve(&mut self, base: &Path, build: bool) -> anyhow::Result<()> {
        for rule in &mut self.watch {
            ensure!(!rule.path.as_os_str().is_empty(), "missing watch path");
            let path = base.join(&rule.path);
            ensure!(
                path.starts_with(base) && !path.components().any(|c| c == Component::ParentDir),
                "watch path must stay under the project directory"
            );
            rule.path = path;
            match rule.action {
                Action::Sync | Action::SyncRestart => {
                    validate_target(rule.target.as_deref().context("sync requires target")?)?;
                }
                Action::Restart | Action::Rebuild => {
                    ensure!(
                        rule.target.is_none() && !rule.initial_sync,
                        "only sync rules accept target or initial_sync"
                    );
                    ensure!(
                        rule.action != Action::Rebuild || build,
                        "rebuild requires a local build"
                    );
                }
            }
            Ignore::new(&rule.ignore.join("\n"))?;
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct Stamp {
    inode: u64,
    length: u64,
    change: (i64, i64),
}

type Files = BTreeMap<PathBuf, Stamp>;

struct Input<'a> {
    rule: &'a Rule,
    source: &'a Path,
    ignore: Ignore,
    context: Option<&'a Path>,
    dockerignore: Ignore,
    files: Files,
    synced: BTreeSet<PathBuf>,
}

impl Input<'_> {
    fn scan(&self, project: &Project) -> anyhow::Result<Files> {
        let root = WatchRoot::new(&project.directory)?;
        let mut files = Files::new();
        let mut pending = vec![PathBuf::new()];
        let mut budget = 100_000;
        while let Some(relative) = pending.pop() {
            ensure!(
                budget > 0 && relative.components().count() <= 128,
                "watch tree exceeds limits"
            );
            budget -= 1;
            let path = self.source.join(&relative);
            let absolute = project.directory.join(&path);
            if path.components().any(|c| {
                let name = c.as_os_str().to_string_lossy();
                name == ".git" || name == ".env" || name.starts_with(".env.")
            }) || project
                .document
                .secrets
                .values()
                .any(|s| s.file == absolute)
            {
                continue;
            }
            let in_context = self.context.and_then(|dir| absolute.strip_prefix(dir).ok());
            let file = match root.open(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(e)
                        .with_context(|| format!("open watch path {path:?} without symlinks"));
                }
            };
            let meta = file.metadata()?;
            if meta.is_dir() {
                if self.ignore.skip_directory(&relative)
                    || in_context.is_some_and(|p| self.dockerignore.skip_directory(p))
                {
                    continue;
                }
                for name in root.names(&path)? {
                    pending.push(relative.join(name));
                }
            } else if !self.ignore.excluded(&relative)
                && !in_context.is_some_and(|p| self.dockerignore.excluded(p))
            {
                ensure!(meta.is_file(), "watch accepts only regular files: {path:?}");
                files.insert(
                    relative,
                    Stamp {
                        inode: meta.ino(),
                        length: meta.len(),
                        change: (meta.ctime(), meta.ctime_nsec()),
                    },
                );
            }
        }
        Ok(files)
    }

    fn sync(
        &mut self,
        root: &WatchRoot,
        store: &Store,
        instance: &Instance,
        next: &Files,
        full: bool,
    ) -> anyhow::Result<()> {
        let Some(target) = &self.rule.target else {
            return Ok(());
        };
        ensure!(
            !instance
                .config
                .mounts
                .iter()
                .any(|m| !m.read_only && m.volume.is_none()
                    || m.target.starts_with(target)
                    || target.starts_with(&m.target)),
            "watch sync requires a private target and no writable host binds"
        );
        for (path, stamp) in next {
            if !full && self.files.get(path) == Some(stamp) {
                continue;
            }
            let file = root.open(&self.source.join(path))?;
            let meta = file.metadata()?;
            ensure!(
                meta.is_file() && meta.nlink() == 1,
                "watch refuses special files and hard links: {path:?}"
            );
            ensure!(
                meta.ino() == stamp.inode && (meta.ctime(), meta.ctime_nsec()) == stamp.change,
                "watch source changed during sync: {path:?}"
            );
            copy::sync_watched_file(store, instance, &target.join(path), Some(file))?;
            self.synced.insert(path.clone());
        }
        for path in self.synced.iter().filter(|path| !next.contains_key(*path)) {
            copy::sync_watched_file(store, instance, &target.join(path), None)?;
        }
        self.synced.retain(|path| next.contains_key(path));
        Ok(())
    }
}

impl Project {
    /// Watch active development rules until interrupted. `Some` starts the
    /// selection first; `None` requires matching running members. Polling
    /// never holds a project lease while sleeping. Successful earlier actions
    /// survive failure and stopping the watcher leaves services running.
    /// Callbacks run synchronously and must not reenter this project.
    pub fn watch(
        &self,
        store: &Store,
        services: &[String],
        startup: Option<&UpOptions>,
        cancelled: &dyn Fn() -> bool,
        report: &mut dyn FnMut(&str),
    ) -> anyhow::Result<()> {
        let mut inputs = BTreeMap::<String, Vec<Input>>::new();
        for name in self.order(services, false)? {
            let service = &self.document.services[&name];
            let Some(develop) = &service.develop else {
                continue;
            };
            let context = service.build.as_ref().map(building::Definition::context);
            for rule in &develop.watch {
                let source = rule.path.strip_prefix(&self.directory)?;
                let root = WatchRoot::new(&self.directory)?;
                root.open(source)
                    .with_context(|| format!("service {name}: watch path {:?}", rule.path))?;
                let mut patterns = String::new();
                if let Some(dir) = context {
                    let path = dir.join(".dockerignore");
                    if let Ok(rel) = path.strip_prefix(&self.directory) {
                        match root.open(rel) {
                            Ok(file) => {
                                ensure!(
                                    file.metadata()?.is_file(),
                                    "watch .dockerignore must be a regular file"
                                );
                                file.take((1 << 20) + 1).read_to_string(&mut patterns)?;
                                ensure!(
                                    patterns.len() <= 1 << 20,
                                    "watch .dockerignore exceeds 1 MiB"
                                );
                            }
                            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                            Err(e) => return Err(e.into()),
                        }
                    }
                }
                let mut input = Input {
                    rule,
                    source,
                    ignore: Ignore::new(&rule.ignore.join("\n"))?,
                    context,
                    dockerignore: Ignore::new(&patterns)?,
                    files: Files::new(),
                    synced: BTreeSet::new(),
                };
                input.files = input.scan(self)?;
                inputs.entry(name.clone()).or_default().push(input);
            }
        }
        ensure!(
            !inputs.is_empty(),
            "no develop.watch rules for the selected services"
        );
        if let Some(options) = startup {
            self.up_until(store, services, options, &mut |_| {}, cancelled)?;
        }
        let mut owners = BTreeMap::new();
        {
            let _lease = self.lease(store)?;
            for (name, rules) in &mut inputs {
                if cancelled() {
                    return Ok(());
                }
                let member = self
                    .existing_members(store, std::slice::from_ref(name))?
                    .remove(0);
                ensure!(
                    member.state == "running"
                        && member.compose.as_ref().unwrap().config_hash
                            == self.config_hash(name)?,
                    "service {name} is not running with the selected configuration"
                );
                let root = WatchRoot::new(&self.directory)?;
                for rule in rules.iter_mut().filter(|r| r.rule.initial_sync) {
                    let initial = std::mem::take(&mut rule.files);
                    rule.sync(&root, store, &member, &initial, true)?;
                    rule.files = initial;
                }
                owners.insert(name.clone(), member);
                report(&format!("Watching service {name}"));
            }
        }
        while !cancelled() {
            std::thread::sleep(Duration::from_millis(350));
            for (name, rules) in &mut inputs {
                if cancelled() {
                    return Ok(());
                }
                let scans = rules
                    .iter()
                    .map(|input| input.scan(self))
                    .collect::<anyhow::Result<Vec<_>>>()?;
                let mut actions = rules
                    .iter()
                    .zip(&scans)
                    .filter(|(rule, next)| rule.files != **next)
                    .map(|(rule, _)| rule.rule.action)
                    .peekable();
                if actions.peek().is_none() {
                    continue;
                }
                let rebuild = actions.clone().any(|a| a == Action::Rebuild);
                let restart = actions.any(|a| matches!(a, Action::Restart | Action::SyncRestart));
                let _lease = self.lease(store)?;
                let mut current = store.resolve(&owners[name].id)?;
                ensure!(
                    current.generation == owners[name].generation && current.state == "running",
                    "service {name} changed while watching; start watch again"
                );
                if rebuild {
                    let options = UpOptions {
                        build: BuildPolicy::Always,
                        dependencies: false,
                        ..Default::default()
                    };
                    current = self
                        .up_locked(
                            store,
                            std::slice::from_ref(name),
                            &options,
                            &mut |_| {},
                            cancelled,
                        )?
                        .pop()
                        .context("watch rebuild interrupted")?;
                    report(&format!("Rebuilt {name}"));
                }
                let root = WatchRoot::new(&self.directory)?;
                let mut synced = false;
                for (rule, next) in rules.iter_mut().zip(scans) {
                    if rule.rule.target.is_some() && (rebuild || rule.files != next) {
                        if current.id != owners[name].id {
                            rule.synced.clear();
                        }
                        rule.sync(&root, store, &current, &next, rebuild)?;
                        synced = true;
                    }
                    rule.files = next;
                }
                if synced {
                    report(&format!("Synced {name}"));
                }
                if restart && !rebuild {
                    let grace = Duration::from_millis(current.config.stop_timeout_ms);
                    store.stop_recorded(&current.id, grace, None)?;
                    current = self.start_member(store, &current)?;
                    report(&format!("Restarted {name}"));
                }
                owners.insert(name.clone(), current);
            }
        }
        Ok(())
    }
}
