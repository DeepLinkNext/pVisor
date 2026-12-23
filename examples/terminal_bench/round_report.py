"""Report tagged test.sh attempts separately from the single-trace baseline."""

import json
import sys
from collections import Counter, defaultdict
from datetime import datetime
from pathlib import Path

from run import PREPARE_ONLY
from status import ARMS, delta

sys.path.insert(0, str(Path(__file__).resolve().parent / "tasks"))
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


def verdict(directory, config, runs):
    try:
        result = verify(directory, config)
    except (OSError, ValueError, KeyError, TypeError):
        return "记录不可验证", ("—", "—"), ("—", "—"), "— / —", "未确认 / 未确认"
    checks = result["checks"]
    outputs = [key for key in checks if key.startswith("/")]
    files = tuple(file_verdict(checks, runs, outputs, a) for a in ARMS[1:])
    terminal = tuple(LABELS[checks["terminal"][a]] for a in ARMS[1:])
    checkpoints = " / ".join(LABELS[checks["checkpoints"][a]] for a in ARMS[1:])
    pairwise = " / ".join(LABELS[result["vs_docker"][a]] for a in ARMS[1:])
    state = "对照通过" if result["consistent"] else "需排查"
    if result["warnings"]:
        state += "（告警）"
    return state, files, terminal, checkpoints, pairwise


def summary_table(groups, *, multi=False):
    unit = "轨迹" if multi else "题"
    lines = [
        f"| 模式 | 后端 | 完整/已运行 | 配对{unit}数 | 配对总秒数 | 相对 Docker | 扣除规定等待（秒） | 文件同/可比 | 终端同/可比 |",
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


def multi_records(root, round_id):
    """Select one batch per task, never falling back to earlier trials."""
    plan = {}
    records = {}
    for path in root.glob("*/task.json"):
        task = path.parent
        if task.name in PREPARE_ONLY:
            continue
        cfg = json.loads(path.read_bytes())
        number = cfg["number"]
        probe = "image_trial" in cfg
        manifest = json.loads((task / "trajectories/manifest.json").read_bytes())
        plan[number] = (cfg["trial"].partition("__")[0], len(manifest), probe)
        pattern = "run-*/summary.json" if probe else "batch-*/*/summary.json"
        selected = None
        for folder, data in attempts((task / ".work").glob(pattern), round_id):
            batch = folder if probe else folder.parent
            if selected is None:
                selected = batch
            if batch != selected:
                continue
            trial = data["trial"]
            if (
                data["number"] != number
                or trial not in manifest
                or (not probe and folder.name != trial)
            ):
                raise ValueError(f"unexpected trial in {folder}")
            records[number, trial] = (folder, data)
    return plan, records


def progress_table(plan, records, completed, passed, retests):
    totals = Counter()
    statuses = {}
    batches = {}
    for (n, _), (folder, data) in records.items():
        batches[n] = folder.name if plan[n][2] else folder.parent.name
        totals[n] += len(data["runs"])
        if data.get("error") or any(not r["complete"] for r in data["runs"]):
            statuses[n] = "执行异常" if data["runs"] or "manifest" in data else "准备异常"
    lines = [
        "### 逐题进度",
        "",
        "| # | 题目 | 三端完整/计划 | 对照通过/完整 | 已记录端次 | 状态 | 记录 |",
        "|---:|---|---:|---:|---:|---|---|",
    ]
    for n, (name, count, probe) in sorted(plan.items()):
        if n in statuses:
            state = statuses[n]
        elif n not in batches:
            state = "未启动"
        elif completed[n] == count:
            state = "完成" if passed[n] == count else "完成，需排查"
        else:
            state = "未完成" if totals[n] else "准备或首端未完成"
        if probe:
            state = "探针：" + state
        state = retests.get(batches.get(n), {}).get("status", state)
        ratio = f"{passed[n]}/{completed[n]}" if completed[n] else "—"
        record = f"`{batches[n]}`" if n in batches else "—"
        lines.append(
            f"| {n} | `{name}` | {completed[n]}/{count} | {ratio} | {totals[n]} | {state} | {record} |"
        )
    return lines


def render_round(root, round_id, *, multi=False):
    latest = {}
    retests = {}
    if multi:
        plan, latest = multi_records(root, round_id)
        builds = {data["binary_sha256"] for _, data in latest.values()}
        notes = root.parent / "multi-retests.json"
        if notes.exists():
            retests = json.loads(notes.read_bytes()).get(round_id, {})
    else:
        builds = set()
        for directory, data in attempts(root.glob("*/.work/*/summary.json"), round_id):
            builds.add(data["binary_sha256"])
            latest.setdefault((data["number"], ""), (directory, data))
    if len(builds) > 1:
        raise ValueError("mixed binaries in TB_ROUND")
    rows = []
    groups = defaultdict(list)
    if multi:
        groups.update({"回放": [], "同步": [], "探针": []})
    finished, passed = Counter(), Counter()
    for (number, _), (directory, data) in sorted(latest.items()):
        mode = data["mode"]
        task = root / str(number)
        config = json.loads((task / "task.json").read_bytes())
        runs = {r["backend"]: r for r in data["runs"]}
        if multi and not runs and not data.get("error"):
            continue
        times = [
            f"{runs[a]['seconds']:.3f}" if a in runs and "seconds" in runs[a] else "—" for a in ARMS
        ]
        for arm in ARMS[1:]:
            valid = all(runs.get(a, {}).get("complete") for a in ("docker", arm))
            times.append(delta(runs[arm]["seconds"], runs["docker"]["seconds"]) if valid else "—")
        files = terminal = ("—", "—")
        checkpoints = "— / —"
        wait = None
        pairwise = "— / —"
        if data.get("error") or any(not r["complete"] for r in runs.values()):
            state = "执行异常" if runs else "准备异常"
        elif set(runs) != set(ARMS):
            state = f"待完成 {len(runs)}/3"
        else:
            finished[number] += 1
            wait = data.get("wait", 0)
            state, files, terminal, checkpoints, pairwise = verdict(directory, config, runs)
            passed[number] += state.startswith("对照通过")
        kind = {
            "--sync-commands": "同步",
            "--sync-final-shell": "尾同步",
            "checked-probe": "探针",
        }.get(mode, "探针" if "image_trial" in data else "回放")
        groups[kind].append((runs, wait, files, terminal))
        record = (
            directory.parent.name if directory.parent.name.startswith("batch-") else directory.name
        )
        trial = data.get("trial", config["trial"])
        if conclusion := retests.get(record, {}).get("trials", {}).get(trial):
            state = conclusion
        rows.append(
            f"| {number} | `{trial}` | {kind} | {state} | "
            + " | ".join(times)
            + f" | {' / '.join(files)} | {' / '.join(terminal)} | {checkpoints} | {pairwise} | `{record}` |"
        )
    progress = []
    if multi:
        trials = {n: count for n, (_, count, probe) in plan.items() if not probe}
        full = sum(finished[n] == count for n, count in trials.items())
        paired = sum(finished[n] for n in trials)
        matched = sum(passed[n] for n in trials)
        summary = (
            f"本轮计划 **{len(plan)}** 题，**{full}/{len(trials)}** 题完成全部轨迹，"
            f"**{paired}/{sum(trials.values())}** 条轨迹三端完整，**{matched}** 条对照通过。探针单列。"
        )
        if latest:
            stamp = max((folder / "summary.json").stat().st_mtime for folder, _ in latest.values())
            summary += (
                f"最近记录：{datetime.fromtimestamp(stamp).astimezone():%Y-%m-%d %H:%M:%S %z}。"
            )
        progress = [*progress_table(plan, latest, finished, passed, retests), ""]
        scope = "每题取本轮最新批次，不跨批次补齐。只列已有后端结果或已记录异常的轨迹。"
    else:
        summary = f"本轮共 **{len(rows)}** 题，**{finished.total()}** 题三端执行完整，**{passed.total()}** 题三端对照通过。"
        scope = "每题只列最近一次三端尝试。"
    return "\n".join(
        [
            f"## 本轮结果：`{round_id}`",
            "",
            summary,
            "",
            *summary_table(groups, multi=multi),
            "",
            "仅三端执行完整的记录参与配对。文件和终端的“同”包含一致和等价，缺失或未确认不计入可比数。",
            "",
            *progress,
            "### 逐题结果",
            "",
            scope + "耗时单位为秒，不含镜像准备；正数表示比 Docker 慢。",
            "文件、终端、调用和结论按 **Linux FW / RNGK** 对比 Docker。对照通过不代表解题正确。",
            "",
            "| # | 轨迹 | 模式 | 对照 | Docker | Linux FW | RNGK | FW/Docker | RNGK/Docker | 文件 | 终端 | 调用 | 对比 Docker | 记录 |",
            "|---:|---|---|---|---:|---:|---:|---:|---:|---|---|---|---|---|",
            *rows,
            "",
            f"CLI SHA-256：`{next(iter(builds), '—')}`。",
        ]
    )
