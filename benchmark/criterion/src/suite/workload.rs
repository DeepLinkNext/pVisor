use crate::vm_matrix::{self, DIRECT_START, Tier, domain};
use anyhow::{Result, ensure};
use std::{collections::BTreeMap, fs, io::Read, path::Path};

const MARKER: &str = "printf 'PATHS_READY\\nPATHS_OK\\n'";
const REPAIR: &str = include_str!("../../../suite/e2e/repair-test.sh");
const PACK: &str = include_str!("../../../suite/e2e/pack-verify.sh");
const BROKEN: &str = "total=$(($1 - $2))\necho \"$total\"\n";
const FIXED: &str = "total=$(($1 + $2))\necho \"$total\"\n";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Case {
    Micro(String),
    Run,
    RunBind,
    Repair,
    Pack,
}

impl Case {
    pub fn name(&self) -> &str {
        match self {
            Self::Micro(metric) => metric,
            Self::Run => "run",
            Self::RunBind => "run-bind",
            Self::Repair => "repair-test",
            Self::Pack => "pack-verify",
        }
    }

    pub fn layer(&self) -> &'static str {
        match self {
            Self::Micro(_) => "micro",
            Self::Run | Self::RunBind => "runtime",
            Self::Repair | Self::Pack => "e2e",
        }
    }

    pub fn question(&self) -> &'static str {
        match self {
            Self::Micro(metric) => vm_matrix::domain(metric),
            Self::Run => "First output and normal exit without mounts",
            Self::RunBind => "Same command with the task's input and output mounts",
            Self::Repair => "Find, reproduce, patch and test a fault",
            Self::Pack => "Archive, unpack and compare the tree",
        }
    }

    pub fn controls(&self) -> &'static [&'static str] {
        match self {
            Self::Repair => &[
                "process-fork-wait",
                "ipc-pipe-roundtrip",
                "fs-metadata-tree",
            ],
            Self::Pack => &["fs-metadata-tree", "disk-warm-read", "process-fork-wait"],
            _ => &[],
        }
    }

    pub fn script(&self) -> &str {
        match self {
            Self::Run | Self::RunBind => MARKER,
            Self::Repair => REPAIR,
            Self::Pack => PACK,
            Self::Micro(_) => unreachable!("micro uses the static probe"),
        }
    }
}

fn scenario(selector: &str) -> Option<Case> {
    match selector {
        "repair" => Some(Case::Repair),
        "pack" => Some(Case::Pack),
        _ => None,
    }
}

fn probes(selector: &str, direct: bool) -> Vec<(String, u32)> {
    let tier = match selector {
        "core" => Tier::Core,
        "io" => Tier::Io,
        _ => Tier::All,
    };
    let task = scenario(selector);
    let mut cases = Vec::new();
    if direct && matches!(selector, "all" | "startup" | DIRECT_START) {
        cases.push((DIRECT_START.to_owned(), 4));
    }
    for (name, cpus) in vm_matrix::workloads(tier) {
        let short = name.trim_end_matches("-4vcpu");
        if matches!(selector, "all" | "micro" | "core" | "io")
            || selector == domain(&name)
            || selector == short
            || selector == name
            || task
                .as_ref()
                .is_some_and(|task| task.controls().contains(&short))
        {
            cases.push((name, cpus));
        }
    }
    cases.sort_by_key(|(metric, _)| (domain(metric), metric.clone()));
    cases
}

pub(crate) fn vm_cases(selector: &str, layer: Option<&str>) -> Result<Vec<(String, u32)>> {
    let mut cases = probes(selector, true);
    if let Some(layer) = layer {
        cases.retain(|(metric, _)| match layer {
            "micro" => metric != DIRECT_START,
            "runtime" => metric == DIRECT_START,
            _ => false,
        });
    }
    ensure!(
        !cases.is_empty(),
        "no matching VM case for {selector:?}; use vm-micro --list"
    );
    Ok(cases)
}

pub fn path_cases(selector: &str, layer: Option<&str>) -> Result<Vec<Case>> {
    let scenario = scenario(selector);
    let mut cases: Vec<_> = probes(selector, false)
        .into_iter()
        .filter(|(_, cpus)| *cpus == 4)
        .map(|(metric, _)| Case::Micro(metric))
        .collect();
    for case in [Case::Run, Case::RunBind, Case::Repair, Case::Pack] {
        if selector == "all"
            || selector == case.layer()
            || selector == case.name()
            || scenario
                .as_ref()
                .is_some_and(|task| case.layer() == "runtime" || task == &case)
        {
            cases.push(case);
        }
    }
    if let Some(layer) = layer {
        cases.retain(|case| case.layer() == layer);
    }
    ensure!(
        !cases.is_empty(),
        "no matching suite case for {selector:?}; use suite --list"
    );
    Ok(cases)
}

pub struct Fixture(BTreeMap<String, String>);

impl Fixture {
    pub fn prepare(dir: &Path) -> Result<Self> {
        fs::create_dir(dir)?;
        let mut files = BTreeMap::new();
        for i in 0..128 {
            let name = format!("tool-{i:03}.sh");
            let body = if i == 73 {
                BROKEN.to_owned()
            } else {
                format!("echo tool-{i:03}\n")
            };
            fs::write(dir.join(&name), &body)?;
            files.insert(name, body);
        }
        Ok(Self(files))
    }

    pub fn check_input(&self, dir: &Path) -> Result<()> {
        ensure!(
            fs::read_dir(dir)?.count() == self.0.len(),
            "changed input tree"
        );
        for (name, expected) in &self.0 {
            check_file(&dir.join(name), expected)?;
        }
        Ok(())
    }

    pub fn check_output(&self, case: &Case, work: &Path) -> Result<()> {
        let expected = usize::from(matches!(case, Case::Repair | Case::Pack));
        ensure!(
            fs::read_dir(work)?.count() == expected,
            "unexpected output tree"
        );
        match case {
            Case::Repair => check_file(&work.join("fixed.sh"), FIXED)?,
            Case::Pack => {
                let path = work.join("package.tar");
                ensure!(path.symlink_metadata()?.is_file(), "not a regular archive");
                let mut archive = tar::Archive::new(fs::File::open(path)?);
                let mut remaining = self.0.clone();
                for entry in archive.entries()? {
                    let mut entry = entry?;
                    let name = entry.path()?.to_string_lossy().into_owned();
                    let name = name.strip_prefix("./").unwrap_or(&name);
                    let expected = remaining
                        .remove(name)
                        .ok_or_else(|| anyhow::anyhow!("unexpected or duplicate entry: {name}"))?;
                    ensure!(
                        entry.header().entry_type().is_file()
                            && entry.size() == expected.len() as u64,
                        "invalid archive entry: {name}"
                    );
                    let mut actual = String::new();
                    entry.read_to_string(&mut actual)?;
                    ensure!(actual == expected, "wrong archive content: {name}");
                }
                ensure!(remaining.is_empty(), "incomplete archive");
            }
            _ => {}
        }
        Ok(())
    }
}

fn check_file(path: &Path, expected: &str) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.is_file() && fs::read_to_string(path)? == expected,
        "wrong file: {}",
        path.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn plan(selector: &str) -> Result<Vec<Case>> {
        path_cases(selector, None)
    }

    #[test]
    fn subsystem_plans_partition_all_cases() {
        let plan = |selector| vm_cases(selector, None);
        let all = plan("all").unwrap();
        assert_eq!(all.len(), 45);
        let domains: std::collections::BTreeSet<_> =
            all.iter().map(|(metric, _)| domain(metric)).collect();
        let union: Vec<_> = domains
            .iter()
            .flat_map(|name| plan(name).unwrap())
            .collect();
        assert_eq!(all, union);
        assert_eq!(plan("core").unwrap().len(), 22);
        assert_eq!(plan("io").unwrap().len(), 22);
        assert_eq!(plan("smp").unwrap(), plan("ipc-wake-cross-vcpu").unwrap());
        assert_eq!(plan("smp").unwrap()[0].1, 2);
        assert_eq!(plan("memory-discard-4vcpu").unwrap().len(), 1);
        assert!(plan("unknown").is_err());
    }

    #[test]
    fn layer_routes_partition_the_plan_without_changing_the_scenario() {
        for selector in ["all", "repair", "pack"] {
            let combined: Vec<_> = ["micro", "runtime", "e2e"]
                .into_iter()
                .flat_map(|layer| path_cases(selector, Some(layer)).unwrap())
                .collect();
            assert_eq!(combined, plan(selector).unwrap());
        }
        assert_eq!(path_cases("repair", Some("e2e")).unwrap(), [Case::Repair]);
        assert!(path_cases("run", Some("micro")).is_err());
        assert_eq!(
            vm_cases("all", Some("runtime")).unwrap(),
            [(DIRECT_START.to_owned(), 4)]
        );
        assert_eq!(vm_cases("all", Some("micro")).unwrap().len(), 44);
        assert!(vm_cases("startup", Some("micro")).is_err());
    }

    #[test]
    fn layers_reuse_the_four_cpu_micro_plan_without_vmm_startup() {
        let micro = plan("micro").unwrap();
        assert_eq!(micro.len(), 22);
        assert_eq!(plan("core").unwrap().len(), 11);
        assert_eq!(plan("io").unwrap().len(), 11);
        assert_eq!(plan("smp").unwrap(), plan("ipc-wake-cross-vcpu").unwrap());
        for case in &micro {
            assert_eq!(plan(case.name()).unwrap(), std::slice::from_ref(case));
        }
        assert_eq!(
            plan("all").unwrap(),
            [micro, plan("runtime").unwrap(), plan("e2e").unwrap()].concat()
        );
        assert!(plan("startup").is_err());
        assert!(plan("typo").is_err());
    }

    #[test]
    fn each_scenario_contains_its_controls_and_one_real_task() {
        for (name, task) in [("repair", Case::Repair), ("pack", Case::Pack)] {
            let cases = plan(name).unwrap();
            assert_eq!(&cases[3..], &[Case::Run, Case::RunBind, task.clone()]);
            for control in task.controls() {
                assert!(cases.contains(&plan(control).unwrap()[0]));
            }
            let vm = vm_cases(name, None).unwrap();
            assert_eq!(vm.len(), 6);
            assert_eq!(
                vm.into_iter()
                    .filter(|(_, cpus)| *cpus == 4)
                    .map(|(name, _)| Case::Micro(name))
                    .collect::<Vec<_>>(),
                cases[..3]
            );
        }
    }

    #[test]
    fn real_workflows_require_exact_artifacts_and_intact_inputs() -> Result<()> {
        for task in plan("e2e")? {
            let batch = tempfile::tempdir()?;
            let input = batch.path().join("input");
            let work = batch.path().join("work");
            let fixture = Fixture::prepare(&input)?;
            fs::create_dir(&work)?;
            let output = Command::new("sh")
                .args(["-c", task.script(), "paths"])
                .arg(&input)
                .arg(&work)
                .output()?;
            assert!(output.status.success(), "{output:?}");
            assert_eq!(output.stdout, b"PATHS_READY\nPATHS_OK\n");
            fixture.check_input(&input)?;
            fixture.check_output(&task, &work)?;
            fs::write(fs::read_dir(&work)?.next().unwrap()?.path(), b"bad")?;
            assert!(fixture.check_output(&task, &work).is_err());
            fs::write(input.join("tool-073.sh"), FIXED)?;
            assert!(fixture.check_input(&input).is_err());
        }
        Ok(())
    }
}
