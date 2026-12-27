//! Benchmark: B-LAZY-STARTUP (benchmark/REGISTRY.md#b-lazy-startup), user-facing.
//! Motivation: how soon can a fresh worker return a checked result?
//! Conclusion sought: cold and repeat latency and bytes with OCI versus Image Pack.
//! Design: five randomized paths per round, same pinned image, private stores.
use crate::filesystem::support::{Rng, checked, clean, load, output, required, run, save, sha};
use crate::startup::observe_ready;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(90);
const ARMS: [&str; 5] = ["docker", "linux-oci", "linux-pack", "rngk-oci", "rngk-pack"];
const PYTHON: &str = r#"python -B -c 'import json,sqlite3,sys
assert sys.version_info[:2] == (3,12)
db=sqlite3.connect(":memory:")
assert db.execute("select ? * 7",(json.loads("[6]")[0],)).fetchone()==(42,)'"#;

struct Lab {
    binary: PathBuf,
    docker: PathBuf,
    oci: String,
    source: String,
    release: String,
    workload: String,
    log: fs::File,
    blobs: BTreeMap<String, u64>,
}

impl Lab {
    fn client(&self, arm: &str, store: &Path) -> Command {
        let docker = arm == "docker";
        let mut cmd = Command::new(if docker { &self.docker } else { &self.binary });
        clean(&mut cmd);
        cmd.env_remove("DOCKER_CONTEXT");
        if !docker {
            cmd.env("XDG_CACHE_HOME", store.join("cache"));
            cmd.env("PVISOR_DOCKER_HOME", store).env(
                "PVISOR_GUEST_KERNEL",
                if arm.starts_with("rngk") {
                    "rust-native"
                } else {
                    "linux"
                },
            );
        }
        cmd
    }

    fn trial(&mut self, dir: &Path, arm: &str) -> Result<Value> {
        fs::create_dir(dir)?;
        let store = tempfile::tempdir_in(dir)?;
        let client = || self.client(arm, &store.path().join("home"));
        let docker = arm == "docker";
        let lazy = arm.ends_with("-pack");
        let name = if lazy { "fixture:pack" } else { &self.oci };
        if docker {
            ensure!(
                checked(client().args(["image", "ls", "-aq"]))?
                    .trim()
                    .is_empty(),
                "dedicated Docker store must be empty before pull"
            );
        }
        let mut pull = client();
        pull.args(["image", "pull", name]);
        if lazy {
            pull.args(["--from", &self.source]);
        }
        let release = match arm {
            "docker" => self.release.trim(),
            "linux-oci" | "linux-pack" => "6.12.109",
            _ => "5.13.0",
        };
        let script = format!(
            "test \"$(uname -r)\" = '{release}'\ntest ! -e /tmp/probe\nprintf ok >/tmp/probe\ntest \"$(cat /tmp/probe)\" = ok\n{}\nprintf 'PACK_READY\\n'",
            self.workload
        );
        let mut samples = json!({});
        let mut log = self.log.try_clone()?;
        log.seek(SeekFrom::End(0))?;
        for state in ["cold", "warm"] {
            let dest = dir.join(state);
            fs::create_dir(&dest)?;
            let mut cmd = client();
            cmd.args([
                "run",
                "--rm",
                "--network",
                "none",
                "--cpus",
                "2",
                "--memory",
                "512m",
            ]);
            if docker {
                cmd.args(["--memory-swap", "512m", "--pull", "never"]);
            }
            cmd.args(["--entrypoint", "/bin/sh", name, "-ec", &script]);
            let pull_time = if state == "cold" {
                run(&mut pull, &dir.join("pull"), TIMEOUT, &[])?.0
            } else {
                Duration::ZERO
            };
            let result = observe_ready(cmd, &dest, b"PACK_READY", TIMEOUT)?;
            ensure!(
                fs::read(dest.join("stdout"))? == b"PACK_READY\n",
                "unexpected output"
            );
            ensure!(
                checked(client().args(["ps", "-aq"]))?.trim().is_empty(),
                "instance leaked"
            );
            let mut trace = String::new();
            log.read_to_string(&mut trace)?;
            fs::write(dest.join("responses.jsonl"), &trace)?;
            let (bytes, content) = traffic(&trace, lazy)?;
            if state == "cold" {
                ensure!(content > 0, "no cold image content");
                if !lazy {
                    verify_blobs(&trace, &self.blobs)?;
                }
            } else {
                ensure!(content == 0, "unexpected warm content: {content}");
            }
            samples[state] = json!({"bytes":bytes,"content_bytes":content,
                "pull_ns":pull_time.as_nanos(),"ready_ns":pull_time.as_nanos()+result.ready_ns as u128,
                "exit_ns":pull_time.as_nanos()+result.exit_ns as u128});
        }
        if docker {
            run(
                client().args(["image", "rm", name]),
                &dir.join("remove"),
                TIMEOUT,
                &[],
            )?;
        }
        save(dir.join("sample.json"), &samples)?;
        Ok(samples)
    }
}

// Docker may retain the manifest after removing an image by digest.
// Require the config and every compressed layer, independently of metadata hits.
fn verify_blobs(trace: &str, expected: &BTreeMap<String, u64>) -> Result<()> {
    let mut received = BTreeMap::new();
    for line in trace.lines() {
        let entry: Value = serde_json::from_str(line)?;
        if let Some(digest) = entry["path"]
            .as_str()
            .context("missing path")?
            .strip_prefix("/v2/fixture/blobs/")
        {
            ensure!(entry["offset"] == 0, "partial OCI blob");
            let bytes = entry["bytes"].as_u64().context("missing blob size")?;
            ensure!(
                received.insert(digest.to_owned(), bytes).is_none(),
                "duplicate OCI blob"
            );
        }
    }
    ensure!(&received == expected, "incomplete OCI pull: {received:?}");
    Ok(())
}

fn traffic(trace: &str, lazy: bool) -> Result<(u64, u64)> {
    let mut total = 0;
    let mut content = 0;
    for line in trace.lines() {
        let entry: Value = serde_json::from_str(line)?;
        let key = entry["path"].as_str().context("missing request path")?;
        ensure!(key.starts_with("/v2/") != lazy, "mixed source traffic");
        let bytes = entry["bytes"].as_u64().context("missing bytes")?;
        total += bytes;
        if key.contains("/blobs/") {
            content += bytes;
        }
    }
    Ok((total, content))
}

pub fn measure() -> Result<()> {
    let out = output()?;
    let binary = required("PVISOR_BENCH_BINARY")?;
    let docker = required("PVISOR_BENCH_DOCKER")?;
    let root = required("PVISOR_PACK_LAB")?;
    let pack = required("PVISOR_PACK_SOURCE")?;
    let oci = required("PVISOR_PACK_OCI")?;
    let port: u16 = env::var("PVISOR_PACK_PORT")?.parse()?;
    let host = env::var("DOCKER_HOST")?;
    ensure!(
        host.starts_with("unix:///") && root.components().any(|p| p.as_os_str() == ".data"),
        "require a private local lab under .data"
    );
    let mut info = Command::new(&docker);
    info.env_remove("DOCKER_CONTEXT")
        .args(["info", "--format", "{{json .}}"]);
    let info: Value = serde_json::from_str(&checked(&mut info)?)?;
    ensure!(
        info["DockerRootDir"].as_str() == root.join("engine").to_str()
            && info["SecurityOptions"]
                .as_array()
                .context("Docker security options")?
                .iter()
                .any(|v| v == "name=rootless"),
        "wrong Docker store or not rootless"
    );
    let digest = sha(&oci.join("manifest.json"))?;
    let manifest = load(oci.join("manifest.json"))?;
    let revision = sha(&pack.join("image.json"))?;
    let image = load(pack.join("image.json"))?;
    ensure!(
        image["digest"] == format!("sha256:{digest}")
            && image["id"] == manifest["config"]["digest"]
            && image["platform"] == "linux/amd64"
            && pack.file_name().is_some_and(|v| v == revision.as_str())
            && load(pack.join("format.json"))?["format_version"] == 1,
        "publication identity mismatch"
    );
    let mut blobs = BTreeMap::new();
    for obj in manifest["layers"]
        .as_array()
        .context("missing layers")?
        .iter()
        .chain([&manifest["config"]])
    {
        blobs.insert(
            obj["digest"].as_str().context("missing digest")?.to_owned(),
            obj["size"].as_u64().context("missing object size")?,
        );
    }
    let case = env::var("PVISOR_PACK_CASE")?;
    let workload = match case.as_str() {
        "shell" => ". /etc/os-release\ntest -n \"$ID\"",
        "python" => PYTHON,
        _ => anyhow::bail!("expected shell or python"),
    };
    let id = sha(&binary)?;
    let mut lab = Lab {
        oci: format!("127.0.0.1:{port}/fixture@sha256:{digest}"),
        source: format!("https://127.0.0.1:{port}/{revision}"),
        release: fs::read_to_string("/proc/sys/kernel/osrelease")?,
        workload: workload.into(),
        log: fs::File::open(required("PVISOR_PACK_LOG")?)?,
        binary,
        docker,
        blobs,
    };
    let mut rng = Rng(821);
    save(
        out.join("manifest.json"),
        &json!({"benchmark_id":"B-LAZY-STARTUP","case":case,
        "pvisor":id,"docker":sha(&lab.docker)?,"engine":info["ServerVersion"],
        "host_kernel":lab.release,"oci":lab.oci,"source":lab.source,"image":image,
        "observer":sha(&env::current_exe()?)?,"runner":include_str!("pack.rs"),
        "affinity":checked(Command::new("taskset").args(["-pc",&std::process::id().to_string()]))?,
        "seed":821,"warmup":3,"rounds":30}),
    )?;
    let mut rows = Vec::new();
    for n in 0..33 {
        let dir = out.join(format!("{n:02}"));
        fs::create_dir(&dir)?;
        let mut order = ARMS;
        rng.shuffle(&mut order);
        save(dir.join("order.json"), &json!(order))?;
        let mut row = json!({});
        for arm in order {
            row[arm] = lab
                .trial(&dir.join(arm), arm)
                .with_context(|| format!("round {n}: {arm}"))?;
        }
        if n >= 3 {
            rows.push(row);
        }
    }
    ensure!(sha(&lab.binary)? == id, "binary changed");
    save(out.join("rounds.json"), &json!(rows))?;
    println!("Image Pack: 30 verified rounds in {}", out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retained_manifest_does_not_excuse_missing_layers() {
        let config = r#"{"path":"/v2/fixture/blobs/config","offset":0,"bytes":5}"#;
        let layer = r#"{"path":"/v2/fixture/blobs/layer","offset":0,"bytes":7}"#;
        let blobs = BTreeMap::from([("config".into(), 5), ("layer".into(), 7)]);
        verify_blobs(&format!("{layer}\n{config}"), &blobs).unwrap();
        assert!(verify_blobs(config, &blobs).is_err());
        assert!(verify_blobs(&format!("{layer}\n{config}\n{layer}"), &blobs).is_err());
    }
    #[test]
    fn counts_metadata_but_distinguishes_content() {
        let trace = "{\"path\":\"/rev/meta/root\",\"bytes\":4}\n{\"path\":\"/rev/data/blobs/a\",\"bytes\":7}\n";
        assert_eq!(traffic(trace, true).unwrap(), (11, 7));
        assert!(traffic(trace, false).is_err());
        assert!(traffic("{}", true).is_err());
    }
}
