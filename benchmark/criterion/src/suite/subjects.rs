use super::workload::Case;
use crate::{
    filesystem::support::{clean, required, run, sha},
    startup, vm_guest,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub const ARMS: [&str; 3] = ["docker", "linux", "rust-native"];
const TIMEOUT: Duration = Duration::from_secs(60);

pub struct Subjects {
    docker: PathBuf,
    pvisor: PathBuf,
    home: PathBuf,
    image: String,
    cpus: String,
    batch: PathBuf,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Sample {
    pub guest_ns: Option<u64>,
    pub ready_ns: Option<u64>,
    pub exit_ns: u64,
}

impl Subjects {
    pub fn prepared(batch: &Path, cpus: &[usize]) -> Result<Self> {
        let mut subjects = Self {
            docker: required("PVISOR_BENCH_DOCKER")?,
            pvisor: required("PVISOR_BENCH_BINARY")?,
            home: required("PVISOR_DOCKER_HOME")?,
            image: String::new(),
            cpus: cpus
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(","),
            batch: batch.to_owned(),
        };
        ensure!(
            subjects.docker != subjects.pvisor,
            "expected two different CLIs"
        );
        ensure!(
            env::var("DOCKER_HOST").is_ok_and(|s| s.starts_with("unix:///")),
            "set DOCKER_HOST to a local unix:/// socket"
        );
        ensure!(
            !batch.as_os_str().as_encoded_bytes().contains(&b':'),
            "ambiguous bind path"
        );
        let tag = env::var("PVISOR_BENCH_IMAGE").unwrap_or_else(|_| "alpine:3.20".into());
        ensure!(
            !tag.is_empty() && !tag.starts_with('-'),
            "invalid image selector"
        );
        for arm in &ARMS[..2] {
            let dir = batch.join("preflight").join(arm);
            let mut version = subjects.cli(arm);
            if *arm == "docker" {
                version.args(["version", "--format", "{{.Server.Version}}"]);
            } else {
                version.arg("--version");
            }
            run(&mut version, &dir.join("version"), TIMEOUT, &[])?;
            let (_, stdout) = run(
                subjects
                    .cli(arm)
                    .args(["image", "inspect", "--format", "{{.Id}}", &tag]),
                &dir.join("image"),
                TIMEOUT,
                &[],
            )?;
            let id = stdout.trim();
            ensure!(
                id.strip_prefix("sha256:").is_some_and(
                    |hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
                ),
                "invalid local image ID for {arm}"
            );
            ensure!(
                subjects.image.is_empty() || subjects.image == id,
                "local image IDs differ"
            );
            subjects.image = id.to_owned();
        }
        Ok(subjects)
    }

    pub fn identity(&self) -> Result<Value> {
        Ok(json!({
            "docker": self.docker, "docker_sha256": sha(&self.docker)?,
            "pvisor": self.pvisor, "pvisor_sha256": sha(&self.pvisor)?,
            "image_config": self.image, "cpuset": self.cpus, "pvisor_home": self.home,
            "docker_host": env::var("DOCKER_HOST")?,
        }))
    }

    fn cli(&self, arm: &str) -> Command {
        let docker = arm == "docker";
        let mut cmd = Command::new(if docker { &self.docker } else { &self.pvisor });
        clean(&mut cmd);
        if docker {
            cmd.env_remove("DOCKER_CONTEXT");
        } else {
            cmd.env("PVISOR_DOCKER_HOME", &self.home)
                .env("PVISOR_GUEST_KERNEL", arm);
            if let Some(store) = env::var_os("PVISOR_IMAGE_STORE") {
                cmd.env("PVISOR_IMAGE_STORE", store);
            }
        }
        cmd
    }

    fn container(&self, arm: &str, label: &str) -> Command {
        let mut cmd = self.cli(arm);
        cmd.args([
            "run",
            "--rm",
            "--network",
            "none",
            "--cpus",
            "4",
            "--memory",
            "256m",
            "--platform",
            "linux/amd64",
            "--label",
            label,
        ]);
        if arm == "docker" {
            cmd.args(["--pull", "never", "--cpuset-cpus", &self.cpus]);
        }
        cmd
    }

    fn with_container<T>(
        &self,
        arm: &str,
        dir: &Path,
        operation: impl FnOnce(Command) -> Result<T>,
    ) -> Result<T> {
        fs::create_dir_all(dir)?;
        let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
        let label = format!("io.pvisor.benchmark={}", uuid.trim());
        let result = operation(self.container(arm, &label));
        let (_, remaining) = run(
            self.cli(arm).args([
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                &format!("label={label}"),
            ]),
            &dir.join("cleanup"),
            TIMEOUT,
            &[],
        )?;
        let id = remaining.trim();
        if !id.is_empty() {
            ensure!(
                id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
                "ambiguous cleanup identity for {label}"
            );
            run(
                self.cli(arm).args(["rm", "-f", id]),
                &dir.join("remove"),
                TIMEOUT,
                &[],
            )?;
            bail!("--rm left a container; removed {id}");
        }
        result
    }

    pub fn verify_kernels(&self) -> Result<()> {
        let host = fs::read_to_string("/proc/sys/kernel/osrelease")?;
        for arm in ARMS {
            let dir = self.batch.join("preflight").join(arm).join("kernel");
            self.with_container(arm, &dir, |mut cmd| {
                let work = dir.join("work");
                fs::create_dir(&work)?;
                self.mount_workspace(&mut cmd, &work);
                cmd.args([
                    "--entrypoint",
                    "/bin/sh",
                    &self.image,
                    "-ec",
                    "test -r /input/tool-073.sh
                     if (echo unexpected > /input/write-test) 2>/dev/null; then exit 1; fi
                     echo bound > /work/check
                     uname -r",
                ]);
                let (_, text) = run(&mut cmd, &dir, TIMEOUT, &[])?;
                ensure!(
                    fs::read(work.join("check"))? == b"bound\n",
                    "missing bind output"
                );
                let release = text.trim();
                // RNGK exposes a Linux-compatible UTS release (net/uts_ns.rs).
                ensure!(
                    !release.is_empty()
                        && text.lines().count() == 1
                        && match arm {
                            "docker" => release == host.trim(),
                            "linux" => release != "5.13.0",
                            "rust-native" => release == "5.13.0",
                            _ => unreachable!(),
                        },
                    "unexpected kernel for {arm}: {release:?}"
                );
                Ok(())
            })
            .with_context(|| format!("kernel preflight: {arm}"))?;
        }
        Ok(())
    }

    fn mount_workspace(&self, cmd: &mut Command, work: &Path) {
        cmd.arg("-v")
            .arg(format!("{}:/work:rw", work.display()))
            .arg("-v")
            .arg(format!("{}:/input:ro", self.batch.join("input").display()));
    }

    pub fn trial(&self, arm: &str, dir: &Path, case: &Case) -> Result<Sample> {
        let work = dir.join("work");
        fs::create_dir_all(&work)?;
        self.with_container(arm, dir, |mut cmd| {
            if let Case::Micro(metric) = case {
                if arm == "docker" && metric.starts_with("tmpfs-") {
                    cmd.args(["--tmpfs", "/ram"]);
                }
                let mode = if arm == "docker" {
                    "--docker"
                } else {
                    "--pvisor"
                };
                cmd.arg("-v")
                    .arg(format!("{}:/work:rw", work.display()))
                    .arg("-v")
                    .arg(format!("{}:/bench:ro", self.batch.join("probe").display()))
                    .args(["--entrypoint", "/bench/probe", &self.image, mode, metric]);
                let (wall, stdout) = run(&mut cmd, dir, TIMEOUT, &[])?;
                let elapsed = vm_guest::duration(&stdout, metric)?;
                ensure!(
                    stdout.lines().count() == 1 && elapsed <= wall,
                    "invalid probe result"
                );
                return Ok(Sample {
                    guest_ns: Some(elapsed.as_nanos().try_into()?),
                    ready_ns: None,
                    exit_ns: wall.as_nanos().try_into()?,
                });
            }
            if !matches!(case, Case::Run) {
                self.mount_workspace(&mut cmd, &work);
            }
            cmd.args([
                "--entrypoint",
                "/bin/sh",
                &self.image,
                "-c",
                case.script(),
                "paths",
                "/input",
                "/work",
            ]);
            let sample = startup::observe_ready(cmd, dir, b"PATHS_READY", TIMEOUT)?;
            let stdout = fs::read(dir.join("stdout"))?;
            ensure!(stdout == b"PATHS_READY\nPATHS_OK\n", "wrong task output");
            Ok(Sample {
                guest_ns: None,
                ready_ns: Some(sample.ready_ns),
                exit_ns: sample.exit_ns,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture(root: &Path) -> Subjects {
        Subjects {
            docker: root.join("docker"),
            pvisor: root.join("pvisor"),
            home: root.join("store"),
            image: format!("sha256:{}", "a".repeat(64)),
            cpus: "2,3,4,5".into(),
            batch: root.to_owned(),
        }
    }

    #[test]
    fn only_docker_gets_daemon_flags_and_both_kernels_use_one_product() {
        let subjects = fixture(Path::new("/fixture"));
        for arm in ARMS {
            let cmd = subjects.container(arm, "test=1");
            let docker = arm == "docker";
            let kernel = cmd
                .get_envs()
                .find(|(key, _)| *key == "PVISOR_GUEST_KERNEL")
                .and_then(|(_, value)| value);
            assert_eq!(kernel, (!docker).then_some(arm.as_ref()));
            assert_eq!(
                cmd.get_program(),
                if docker {
                    &subjects.docker
                } else {
                    &subjects.pvisor
                }
            );
            let argv: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
            for pair in [["--memory", "256m"], ["--cpus", "4"], ["--network", "none"]] {
                assert!(argv.windows(2).any(|args| args == pair));
            }
            for pair in [["--pull", "never"], ["--cpuset-cpus", "2,3,4,5"]] {
                assert_eq!(argv.windows(2).any(|args| args == pair), docker);
            }
        }
    }

    #[test]
    fn bad_output_and_failed_auto_removal_never_yield_a_sample() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let subjects = fixture(temp.path());
        for (name, marker, leftover) in [
            ("marker", "WRONG", ""),
            ("cleanup", "PATHS_OK", "a".repeat(64).as_str()),
        ] {
            let dir = temp.path().join(name);
            fs::write(
                &subjects.docker,
                format!(
                    "#!/bin/sh\ncase $1 in
                    run) printf 'PATHS_READY\\n{marker}\\n';;
                    ps) echo '{leftover}';;
                    rm) test \"$3\" = '{leftover}';;
                    *) exit 1;;
                esac\n"
                ),
            )?;
            fs::set_permissions(&subjects.docker, fs::Permissions::from_mode(0o700))?;
            let error = subjects.trial("docker", &dir, &Case::Run).unwrap_err();
            assert!(dir.join("cleanup/exit.json").is_file());
            if leftover.is_empty() {
                assert!(error.to_string().contains("wrong task output"));
                assert!(!dir.join("remove").exists());
            } else {
                assert!(error.to_string().contains("removed"));
                assert!(dir.join("remove/exit.json").is_file());
            }
        }
        Ok(())
    }
}
