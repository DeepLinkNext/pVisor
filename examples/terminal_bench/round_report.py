"""Report tagged test.sh attempts separately from the single-trace baseline."""

import json
import sys
from collections import Counter, defaultdict
from pathlib import Path

from status import ARMS, delta

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tb"))
from verify import attempts, verify

LABELS = {"exact": "一致", "equivalent": "等价", "different": "不同", "unverified": "未确认"}


def file_verdict(checks, runs, outputs, arm):
    outcomes = {checks[name][arm] for name in outputs}
    missing = [name for name in ("docker", arm) if set(outputs) - runs[name]["files"].keys()]
    if missing:
        prefix = "不同且" if "different" in outcomes else ""
        if len(missing) == 2:
            return (
                "均缺失"
                if not runs["docker"]["files"] and not runs[arm]["files"]
                else prefix + "两端缺项"
            )
        return prefix + ("基线缺项" if missing[0] == "docker" else "缺项")
    return next(
        LABELS[code]
        for code in ("different", "unverified", "equivalent", "exact")
        if code in outcomes
    )


def verdict(directory, config, runs, outputs):
    try:
        result = verify(directory, config)
    except (OSError, ValueError, KeyError, TypeError):
        return "记录不可验证", ("—", "—"), ("—", "—"), "— / —", "未确认"
    checks = result["checks"]
    files = tuple(file_verdict(checks, runs, outputs, a) for a in ARMS[1:])
    terminal = tuple(LABELS[checks["terminal"][a]] for a in ARMS[1:])
    checkpoints = " / ".join(LABELS[checks["checkpoints"][a]] for a in ARMS[1:])
    official = {"passed": "通过", "not confirmed": "未确认", "not evaluated": "未评分"}[
        result["official"]
    ]
    state = "对照通过" if result["consistent"] else "需排查"
    if result["warnings"]:
        state += "（告警）"
    return state, files, terminal, checkpoints, official


def summary_table(groups):
    lines = [
        "| 模式 | 后端 | 完整/已运行 | 配对题数 | 配对总秒数 | 相对 Docker | 扣除规定等待（秒） | 文件同/可比 | 终端同/可比 |",
        "|---|---|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for kind, records in groups.items():
        paired = [r for r in records if r[1] is not None]
        wait = sum(r[1] for r in paired)
        totals = [sum(runs[a]["seconds"] for runs, *_ in paired) for a in ARMS]
        for i, (arm, label) in enumerate(zip(ARMS, ("Docker", "Linux FW", "RNGK"))):
            runs = [runs[arm] for runs, *_ in records if arm in runs]
            complete = sum(r["complete"] for r in runs)
            seconds = f"{totals[i]:.3f}" if paired else "—"
            net = f"{totals[i] - wait:.3f}" if paired else "—"
            relative = delta(totals[i], totals[0]) if i and paired else "—"
            ratios = []
            for column in (2, 3):
                counts = Counter(r[column][i - 1] for r in paired) if i else Counter()
                same = counts["一致"] + counts["等价"]
                comparable = same + counts["不同"]
                ratios.append(f"{same}/{comparable}" if comparable else "—")
            lines.append(
                f"| {kind} | {label} | {complete}/{len(runs)} | {len(paired)} | {seconds} | "
                f"{relative} | {net} | {ratios[0]} | {ratios[1]} |"
            )
    return lines


def render_round(root, round_id):
    latest = {}
    builds = set()
    for directory, data in attempts(root.glob("*/.work/*/summary.json"), round_id):
        builds.add(data["binary_sha256"])
        latest.setdefault(data["number"], (directory, data))
    if len(builds) > 1:
        raise ValueError("mixed binaries in TB_ROUND")
    rows = []
    groups = defaultdict(list)
    finished = passed = 0
    for number, (directory, data) in sorted(latest.items()):
        mode = data["mode"]
        task = directory.parents[1]
        config = json.loads((task / "task.json").read_bytes())
        runs = {r["backend"]: r for r in data["runs"]}
        times = [
            f"{runs[a]['seconds']:.3f}" if a in runs and "seconds" in runs[a] else "—" for a in ARMS
        ]
        for arm in ARMS[1:]:
            valid = all(runs.get(a, {}).get("complete") for a in ("docker", arm))
            times.append(delta(runs[arm]["seconds"], runs["docker"]["seconds"]) if valid else "—")
        files = terminal = ("—", "—")
        checkpoints = "— / —"
        wait = None
        official = "—"
        if data.get("error") or any(not r["complete"] for r in runs.values()):
            state = "执行异常" if runs else "准备异常"
        elif set(runs) != set(ARMS):
            state = f"待完成 {len(runs)}/3"
        else:
            finished += 1
            wait = data.get("wait", 0)
            outputs = config["outputs"] + (
                config.get("solution_outputs", []) if mode == "solution" else []
            )
            state, files, terminal, checkpoints, official = verdict(
                directory, config, runs, outputs
            )
            passed += official == "通过"
        kind = {"solution": "独立验收", "--sync-commands": "同步", "checked-probe": "探针"}.get(
            mode, "探针" if "image_trial" in data else "回放"
        )
        groups[kind].append((runs, wait, files, terminal))
        rows.append(
            f"| {number} | `{task.name}` | {kind} | {state} | "
            + " | ".join(times)
            + f" | {' / '.join(files)} | {' / '.join(terminal)} | {checkpoints} | {official} | `{directory.name}` |"
        )
    return "\n".join(
        [
            f"## 本轮结果：`{round_id}`",
            "",
            f"本轮共 **{len(rows)}** 题，**{finished}** 题三端执行完整，**{passed}** 题三端官方验收通过。",
            "",
            *summary_table(groups),
            "",
            "仅三端执行完整的题参与配对。文件和终端的“同”包含一致和等价，缺失或未确认不计入可比数。",
            "",
            "### 逐题结果",
            "",
            "每题只列最近一次三端尝试。耗时单位为秒，不含镜像准备；正数表示比 Docker 慢。",
            "文件、终端、调用/用例按 **Linux FW / RNGK** 对比 Docker。对照通过不代表官方验收通过。",
            "",
            "| # | 题目 | 模式 | 对照 | Docker | Linux FW | RNGK | FW/Docker | RNGK/Docker | 文件 | 终端 | 调用/用例 | 官方 | 记录 |",
            "|---:|---|---|---|---:|---:|---:|---:|---:|---|---|---|---|---|",
            *rows,
            "",
            f"CLI SHA-256：`{next(iter(builds), '—')}`。",
        ]
    )
