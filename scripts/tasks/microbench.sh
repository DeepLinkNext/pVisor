#!/usr/bin/env bash
set -euo pipefail
cd "$MISE_PROJECT_ROOT"
selector=all
quick=()
if [[ $# -gt 0 && $1 != --quick ]]; then selector=$1; shift; fi
if [[ ${1:-} == --quick ]]; then quick=(--quick); shift; fi
if (( $# )); then echo 'usage: mise run microbench -- [all|list|core|io|DOMAIN|METRIC] [--quick]' >&2; exit 2; fi
runner="$CARGO_TARGET_DIR/release/pvisor-benchmarks"
build() {
  cargo build --release --locked --manifest-path benchmark/criterion/Cargo.toml --bin pvisor-benchmarks
}
if [[ "$selector" == list ]]; then
  build
  exec "$runner" vm/guest-kernels --micro list
fi
vm=${PVISOR_BENCH_BINARY:-"$CARGO_TARGET_DIR/release/examples/vm_api_case"}
for path in "$vm" "${PVISOR_BENCH_LINUX_FW:?set PVISOR_BENCH_LINUX_FW}" \
    "${PVISOR_BENCH_FIRECRACKER:?set PVISOR_BENCH_FIRECRACKER}" "${PVISOR_BENCH_FC_KERNEL:?set PVISOR_BENCH_FC_KERNEL}"; do
  [[ -f "$path" ]] || { echo "Missing artifact: $path" >&2; exit 1; }
done
cpus=${CPU_LIST:-$(python3 - <<'PY'
import os, pathlib
cores = {}
for cpu in sorted(os.sched_getaffinity(0)):
    key = pathlib.Path(f"/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list").read_text()
    cores.setdefault(key, str(cpu))
print(",".join(list(cores.values())[:4]))
PY
)}
build
mkdir -p benchmark/vm/.data
batch=$(mktemp -d "$PWD/benchmark/vm/.data/micro.XXXXXX")
echo "Evidence: $batch"
export PVISOR_BENCH_GUEST="$batch/probe" PVISOR_BENCH_STARTUP_GUEST="$batch/startup-probe"
cc -O2 -static -pthread -Wall -Wextra -Werror benchmark/vm/probe.c -o "$PVISOR_BENCH_GUEST"
cc -O2 -static -Wall -Wextra -Werror benchmark/vm/startup_probe.c -o "$PVISOR_BENCH_STARTUP_GUEST"
git rev-parse HEAD > "$batch/source-revision"
lscpu > "$batch/lscpu"
cat /proc/pressure/{cpu,memory,io} > "$batch/pressure-before"
trap 'cat /proc/pressure/{cpu,memory,io} > "$batch/pressure-after"' EXIT
taskset -c "$cpus" "$runner" vm/guest-kernels --micro "$selector" "${quick[@]}" \
  --binary "$vm" --output "$batch/result"
echo "Report: $batch/result/report.md"
