"""Linux x86-64 KVM syscall cost experiment. Use matching native VM and kernel bundle."""

import argparse
import itertools
import json
import os
from pathlib import Path
import random
import shutil
from statistics import median, quantiles
import subprocess
import tempfile


HERE = Path(__file__).resolve().parent


def isolated(executable, stub):
    result = subprocess.run([executable, stub], capture_output=True, text=True, timeout=15)
    if result.returncode:
        raise RuntimeError(result.stderr)
    rows = [{} for _ in range(16)]
    for line in result.stdout.splitlines():
        block, case, value = line.split()
        rows[int(block)][case] = float(value)
    if any(len(row) != 8 for row in rows):
        raise ValueError("incomplete isolated run")
    return rows


def guest(binary, probe, runtime, redirect, *, verify=False):
    env = {k: v for k, v in os.environ.items() if not k.startswith("PVISOR_")}
    env.update(
        PVISOR_GUEST_KERNEL="rust-native",
        PVISOR_DIAG_NATIVE_TIMER="auto" if runtime else "deadline",
        PVISOR_RNGK_VDSO_REDIRECT=str(redirect),
        PVISOR_RNGK_SYSCALL_PROFILE=str(int(verify)),
    )
    with tempfile.TemporaryDirectory(dir=probe.parent) as tmp:
        root = Path(tmp)
        (root / "etc").mkdir()
        (root / "etc/hosts").write_text("127.0.0.1 localhost\n::1 localhost\n")
        shutil.copy2(probe, root / "probe")
        mode = ("on" if redirect else "off") if verify else "bench"
        cmd = [binary, "--rootfs", root, "--cpus", "1", "--memory", "256",
               "--task-stdio", "--", "/probe", mode]
        p = subprocess.run(cmd, env=env, input="", text=True, capture_output=True, timeout=20)
        if p.returncode:
            raise RuntimeError(f"exit {p.returncode}: {p.stderr[-500:]}")
        if verify:
            if p.stdout.strip() != "VDSO_REDIRECT_OK":
                raise ValueError("missing redirect verification")
            if redirect:
                cmd[-1] = "gateway"
                p = subprocess.run(cmd, env=env, input="", text=True, capture_output=True,
                                   timeout=20, check=True)
                if p.stdout.strip() != "GATEWAY_OK":
                    raise ValueError("missing gateway verification")
            return
        values = {}
        for line in p.stdout.splitlines():
            name, value, unit = line.split()
            if unit != "ns" or name in values:
                raise ValueError(line)
            values[name] = float(value)
        if len(values) != 10:
            raise ValueError("incomplete guest run")
        return values


def summarize(raw):
    rows = raw["isolated"]
    print("Isolated KVM: ns/iteration including loop and result check")
    for case in rows[0]:
        print(f"{case:20} {median(r[case] for r in rows):7.2f}")
    print("Isolated paired increments (ns), p25 / p50 / p75")
    for case, baseline in [
        ("D_swapgs", "C_transition"), ("E_save", "D_swapgs"),
        ("F_sample", "E_save"), ("stackless_model", "D_swapgs"),
    ]:
        diff = [r[case] - r[baseline] for r in rows]
        print(f"{case} - {baseline}", *(round(q, 2) for q in quantiles(diff, n=4)))

    rows = raw["rngk"]
    print("RNGK ns/call: wall H, wall G, tickless H, tickless G; paired tickless G-H")
    for case in rows[0]["tickless-H"]:
        times = [median(row[f"{mode}-{path}"][case] for row in rows)
                 for mode in ("wall", "tickless") for path in ("H", "G")]
        diff = median(row["tickless-G"][case] - row["tickless-H"][case] for row in rows)
        print(f"{case:16}", *(f"{x:7.2f}" for x in times), f"{diff:+7.2f}")
    for path in ("H", "G"):
        delta = [row[f"tickless-{path}"]["SYS_getpid"] - row[f"wall-{path}"]["SYS_getpid"]
                 for row in rows]
        print(f"getpid {path} tickless - wall (ns), p25 / p50 / p75:",
              *(round(q, 2) for q in quantiles(delta, n=4)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path, help="native vm_api_case built with --features test_utils")
    parser.add_argument("--bundle", required=True, type=Path, help="in-tree kernel build output")
    parser.add_argument("--output", required=True, type=Path, help="fresh evidence directory")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    stub = (args.bundle.resolve().parent / "source/vdso/redirect.bin").resolve(strict=True)
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    executable, probe = output / "isolated", output / "probe"
    cc = ["cc", "-O2", "-Wall", "-Wextra", "-Werror"]
    subprocess.run([*cc, HERE / "syscall_cost.c", HERE / "syscall_cost.S", "-o", executable],
                   check=True)
    subprocess.run([*cc, "-static", "-pthread", "-mno-red-zone",
                    HERE / "vdso_redirect.c", "-o", probe], check=True)
    raw = dict(binary=str(binary), stub=str(stub), affinity=sorted(os.sched_getaffinity(0)),
               isolated=isolated(executable, stub), rngk=[])
    arms = {"wall-H": (0, 0), "wall-G": (0, 1), "tickless-H": (1, 0), "tickless-G": (1, 1)}
    for flags in arms.values():
        guest(binary, probe, *flags, verify=True)
        guest(binary, probe, *flags)
    orders = list(itertools.permutations(arms))
    random.Random(410).shuffle(orders)
    for order in orders:
        raw["rngk"].append({arm: guest(binary, probe, *arms[arm]) for arm in order})
    (output / "samples.json").write_text(json.dumps(raw, indent=2))
    summarize(raw)


if __name__ == "__main__":
    main()
