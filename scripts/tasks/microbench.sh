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
  "$runner" vm/guest-kernels --micro list
  echo 'uksm-cow    Four-VM adaptive physical sharing and live fork (separate memory matrix)'
  exit
fi
if [[ "$selector" == uksm-cow ]]; then
  kernel=${PVISOR_GUEST_KERNEL:-linux}
  case "$kernel" in
    linux|rust-native) ;;
    *) echo 'expected PVISOR_GUEST_KERNEL=linux or rust-native' >&2; exit 2 ;;
  esac
  product=${PVISOR_BENCH_BINARY:-"$CARGO_TARGET_DIR/release/pvisor"}
  daemon=$(dirname "$product")/pvisor-daemon
  for path in "$product" "$daemon"; do
    [[ -x "$path" && -f "$path" ]] || { echo "Missing executable: $path" >&2; exit 1; }
  done
  cargo build --release --locked --manifest-path benchmark/criterion/Cargo.toml \
    --bin pvisor-benchmarks --bin pvisor-memory-worker
  batch=$(mktemp -d "${PVISOR_MEMORY_ROOT:-/var/tmp}/uksm.XXXXXX")
  echo "Evidence: $batch"
  mkdir "$batch/inputs"
  cp "$product" "$batch/inputs/pvisor"
  cp "$daemon" "$batch/inputs/pvisor-daemon"
  fw=${PVISOR_BENCH_LINUX_FW:-"$(dirname "$product")/libkrunfw.so.5"}
  if [[ "$kernel" == linux && ( -f "$fw" || -n ${PVISOR_BENCH_LINUX_FW:-} ) ]]; then
    cp "$fw" "$batch/inputs/libkrunfw.so.5"
  fi
  rustc --edition=2024 --target x86_64-unknown-linux-musl -C linker=rust-lld -O \
    benchmark/memory/uksm_cow_guest.rs -o "$batch/inputs/guest"
  export PVISOR_MEMORY_CONFIG="$batch/config.json"
  preflight=false
  if (( ${#quick[@]} )); then preflight=true; fi
  jq -n --arg inputs "$batch/inputs" --arg output "$batch/run" \
    --arg metric "$kernel/cow/cow-uksm/idle-60/charged" --argjson preflight "$preflight" \
    '{experiment:"uksm_cow", $inputs, $output, $metric, $preflight}' > "$PVISOR_MEMORY_CONFIG"
  exec "$runner" memory/uksm_cow --output "$batch/run" --criterion-output "$batch/criterion"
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
