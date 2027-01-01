# Image Pack V1: first result on an empty worker

Benchmark: B-LAZY-STARTUP ([registry](../REGISTRY.md#b-lazy-startup)), user-facing.
The [Rust runner](../criterion/src/storage/pack.rs) uses fixed rounds in the
Criterion binary, not adaptive iteration counts or regression baselines.

Compare Docker OCI, pVisor OCI and pVisor Image Pack. Run both pVisor paths
with Linux FW and RNGK in the same release executable. Each of three warmups
and 30 retained rounds shuffles the five paths, seed 821. A cold trial adds
the elapsed time of `image pull` (including `--from` for the published pack)
to `run --rm` through the first correct line. The immediate repeat times only
`run --rm` in a new instance using the same image cache. Record normal exit
and response body bytes through completion separately. Include metadata,
exclude TLS, headers, service setup, client reset and cleanup. Keep slow trials.

## Prepare a private lab

Use Linux amd64/KVM, a release `pvisor` with both kernels, `skopeo`, Python
3.11+ and a dedicated empty rootless Docker daemon with working cgroup v2 CPU
and memory delegation. Do not use the workstation Docker socket. The runner
checks the daemon root and removes only its own digest after a successful pair.
Use the classic overlay2 store so image removal also releases layer content.
The Docker daemon must reach the host loopback in its pull namespace.
The measured guest releases are Linux `6.12.109` and RNGK `5.13.0`; the
probe checks `uname -r` inside every new instance.

```bash
mkdir -p benchmark/storage/.data
export PVISOR_PACK_LAB=$(mktemp -d "$PWD/benchmark/storage/.data/pack.XXXXXX")
export PVISOR_BENCH_BINARY="$PWD/target/release/pvisor"
export PVISOR_BENCH_DOCKER=$(command -v docker)
export PVISOR_PACK_OCI="$PVISOR_PACK_LAB/oci"
export PVISOR_PACK_PORT=18573
export PVISOR_PACK_LOG="$PVISOR_PACK_LAB/requests.jsonl"
image=python:3.12-slim
skopeo copy --preserve-digests --override-arch amd64 \
  "docker://docker.io/library/$image" "dir:$PVISOR_PACK_OCI"
digest=$(sha256sum "$PVISOR_PACK_OCI/manifest.json" | cut -d' ' -f1)
ref="docker.io/library/${image%:*}@sha256:$digest"
export PVISOR_DOCKER_HOME="$PVISOR_PACK_LAB/publisher"
"$PVISOR_BENCH_BINARY" image pull "$ref"
"$PVISOR_BENCH_BINARY" image publish "$ref" --to "file://$PVISOR_PACK_LAB/pub"
export PVISOR_PACK_SOURCE=$(realpath "$PVISOR_PACK_LAB"/pub/*)
```

Supply a disposable TLS certificate for `127.0.0.1` via `SSL_CERT_FILE` and
its private key via `KEY` outside the repository. Trust it only in the lab
clients and private daemon. Start that daemon with `--data-root` set to
`$PVISOR_PACK_LAB/engine`, a private exec root and a private Unix socket.
Set `DOCKER_HOST` to that socket (`unix:///…`), unset `DOCKER_CONTEXT`.
Serve only the verified OCI objects and the corresponding static publication:

```bash
taskset -c 2,3 python3 benchmark/storage/pack_source.py \
  "$PVISOR_PACK_OCI" "$PVISOR_PACK_SOURCE" "$SSL_CERT_FILE" "$KEY" \
  --port "$PVISOR_PACK_PORT" >"$PVISOR_PACK_LOG" &
```

The server and log must be exclusive to this run. Do not run concurrent
clients. No bandwidth or RTT shaping is applied. Keep host caches intact.
Each pVisor pair has its own `PVISOR_DOCKER_HOME` and `XDG_CACHE_HOME`.
Docker may retain the manifest, but the config and every compressed layer
must be transmitted on each cold pull. The repeat must fetch no content blobs.

```bash
export PVISOR_PACK_CASE=python
taskset -c 4,5 mise run benchmark -- runtime/image-pack \
  --output "$PVISOR_PACK_LAB/results-$PVISOR_PACK_CASE"
```

Repeat with `shell` on the same image and in a separate Alpine 3.20 lab.
The shell checks `/etc/os-release`; Python 3.12 parses JSON and evaluates
a SQLite query. Both check the kernel and private writes before the marker.
Docker gets two CPUs, 512 MiB and no extra swap. Each VM gets two vCPUs and
512 MiB guest RAM. Verify daemon limits separately; a CPU quota is not a
cpuset. Never combine batches or infer WAN behavior from loopback.

Every successful batch has `manifest.json` and `rounds.json`; per-trial
directories retain arguments, response offsets and sizes, stdout and stderr.
Report paired cold latency differences within each workload and kernel,
with 95% bootstrap intervals. Stop the fixture and private daemon after use.
Recompute the compact evidence summary in workload order:

```bash
python3 benchmark/storage/pack_report.py "$ALPINE_SHELL" "$PYTHON_SHELL" "$PYTHON_QUERY"
```

For publications with `guest_index_v1`, the report checks the complete index
response against the descriptor length and publication path. Only a cold
RNGK client should request the index, exactly once. Include it in transfer.

`cold_ms` and `warm_ms` are Ready medians. Each `pack_minus_oci_ms` (same
kernel) or `pack_minus_docker_ms` (Docker baseline) array
contains the median paired difference followed by its lower and upper
95% percentile bounds (5,000 resamples, seed 821). Inspect distributions
and review the source identities before publishing.
