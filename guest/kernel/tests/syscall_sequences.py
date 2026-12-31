# SPDX-License-Identifier: MPL-2.0
"""Compare stateful syscall sequences in fresh Linux FW and RNGK VMs."""

import argparse
import csv
import random
from collections import Counter
from pathlib import Path

from syscall_chaos import compare

STEPS = {
    "xattr": 17,
    "times": 6,
    "map": 14,
    "groups": 7,
    "dumpable": 7,
    "priority": 6,
    "process": 3,
    "pipe": 10,
    "stream": 18,
    "dgram": 18,
    "seqpacket": 18,
    "listener": 3,
    "epoll": 11,
    "seals": 7,
}
SCENARIOS = [
    f"{fs}.{case}" for fs in ("root", "shm") for case in ("file", "xattr", "times", "map")
] + [name for name in STEPS if name not in ("xattr", "times", "map")]
DIRECTED = ("adswpctbrlmwuxp", "swrdbtpcw", "lmwuxsprtb", "apcps")


def schedule(seed, rounds, selected):
    rng = random.Random(seed)
    for turn in range(rounds):
        nonce = rng.randrange(1 << 16)
        if turn < len(DIRECTED):
            ops = DIRECTED[turn]
        else:
            actions = rng.choices("acdswptrb", k=24)
            for index, op in zip(sorted(rng.sample(range(28), 4)), "lmux", strict=True):
                actions.insert(index, op)
            ops = "".join(actions)
        names = SCENARIOS.copy()
        random.Random(nonce).shuffle(names)
        yield [
            f"{name}:{nonce}:{ops if name.endswith('.file') else '-'}"
            for name in names
            if not selected or name in selected
        ]


def parse(output, batch):
    lines = iter(output.splitlines())
    header = next(lines, "")
    if not header.startswith("aarch64 ") or len(header.split()) != 2:
        raise ValueError(f"unexpected kernel: {header}")
    results = {}
    for token in batch:
        if next(lines, None) != f"begin {token}" or token in results:
            raise ValueError(f"expected start of {token}")
        name, _, ops = token.split(":")
        case = name.split(".")[-1]
        count = len(ops) if case == "file" else STEPS[case]
        steps = []
        for i in range(count):
            op, rc, state = next(lines, "").split()
            if op in ("begin", "end") or (case == "file" and ops[i] != op):
                raise ValueError(f"unexpected operation {op} at {token} step {i}")
            steps.append((op, int(rc), state))
        if next(lines, None) != f"end {token}":
            raise ValueError(f"expected end of {token}")
        results[token] = steps
    if next(lines, None) is not None:
        raise ValueError("trailing guest output")
    return header, results


def verdict(left, right):
    if left[0] != right[0]:
        raise ValueError(f"misaligned operations: {left[0]} and {right[0]}")
    if left[1] != right[1]:
        return "different_return"
    return "same" if left[2] == right[2] else "different_state"


def recheck(args, differences):
    with (args.output / "isolated.csv").open("w", newline="") as file:
        writer = csv.writer(file)
        writer.writerow(("scenario", "token", "identical_traces"))
        for name, (token, linux, rngk) in differences.items():
            label = "isolated-" + name.replace(".", "-")
            left, right = compare(args, label, [token], parse)
            same = (linux, rngk) == (left[token], right[token])
            writer.writerow((name, token, same))
            file.flush()
            print(f"{name}: identical replay={same}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runner", type=Path, required=True)
    parser.add_argument("--probe", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--seed", type=int, default=291)
    parser.add_argument("--rounds", type=int, default=12)
    parser.add_argument("--timeout", type=int, default=45)
    parser.add_argument("--only", nargs="+", choices=SCENARIOS)
    parser.add_argument("--recheck", action="store_true")
    args = parser.parse_args()
    if not 1 <= args.rounds <= 100 or not 1 <= args.timeout <= 300:
        parser.error("expected 1–100 rounds and 1–300 seconds per VM")
    args.output.mkdir(parents=True, exist_ok=False)
    totals = Counter()
    differences = {}
    with (args.output / "results.csv").open("w", newline="") as file:
        writer = csv.writer(file)
        writer.writerow(
            (
                "seed",
                "round",
                "scenario",
                "token",
                "step",
                "op",
                "linux_rc",
                "rngk_rc",
                "linux_state",
                "rngk_state",
                "verdict",
            )
        )
        for turn, batch in enumerate(schedule(args.seed, args.rounds, args.only)):
            left, right = compare(args, turn, batch, parse)
            for token in batch:
                name = token.split(":")[0]
                for i, (a, b) in enumerate(zip(left[token], right[token], strict=True)):
                    status = verdict(a, b)
                    totals[status] += 1
                    if status != "same":
                        differences.setdefault(name, (token, left[token], right[token]))
                    writer.writerow(
                        (args.seed, turn, name, token, i, a[0], a[1], b[1], a[2], b[2], status)
                    )
            file.flush()
            print(f"round {turn}, cumulative {dict(totals)}", flush=True)
    if args.recheck:
        recheck(args, differences)
    return int(bool(differences))


if __name__ == "__main__":
    raise SystemExit(main())
