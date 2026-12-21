"""Report tagged test.sh attempts separately from the single-trace baseline."""

import json
import sys
from pathlib import Path

from status import ARMS, delta

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tb"))
from verify import verify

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
        return "记录不可验证", "— / —", "— / —", "— / —", "未确认"
    checks = result["checks"]
    files = " / ".join(file_verdict(checks, runs, outputs, a) for a in ARMS[1:])
    terminal = " / ".join(LABELS[checks["terminal"][a]] for a in ARMS[1:])
    checkpoints = " / ".join(LABELS[checks["checkpoints"][a]] for a in ARMS[1:])
    official = {"passed": "通过", "not confirmed": "未通过", "not evaluated": "未评分"}[
        result["official"]
    ]
    state = "对照通过" if result["consistent"] else "需排查"
    if result["warnings"]:
        state += "（告警）"
    return state, files, terminal, checkpoints, official


def render_round(root, round_id):
    attempts = {}
    for path in sorted(root.glob("*/.work/*/summary.json"), key=lambda p: p.stat().st_mtime_ns):
        data = json.loads(path.read_bytes())
        if data.get("round") != round_id or data["selection"] not in (
            "all",
            "solution",
            "sync-commands",
        ):
            continue
        if data.get("backends", list(ARMS)) != list(ARMS):
            continue
        attempts[data["number"], data["mode"]] = (path.parent, data)
    builds = {data["binary_sha256"] for _, data in attempts.values()}
    if len(builds) > 1:
        raise ValueError("mixed binaries in TB_ROUND")
    rows = []
    finished = passed = recorded = 0
    for (number, mode), (directory, data) in sorted(attempts.items()):
        task = directory.parents[1]
        config = json.loads((task / "task.json").read_bytes())
        runs = {r["backend"]: r for r in data["runs"]}
        recorded += len(runs)
        times = [
            f"{runs[a]['seconds']:.3f}" if a in runs and "seconds" in runs[a] else "—" for a in ARMS
        ]
        for arm in ("rngk", "linux-fw"):
            valid = all(runs.get(a, {}).get("complete") for a in ("docker", arm))
            times.append(delta(runs[arm]["seconds"], runs["docker"]["seconds"]) if valid else "—")
        files = terminal = checkpoints = "— / —"
        official = "—"
        if data.get("error") or any(not r["complete"] for r in runs.values()):
            state = "执行异常" if runs else "准备异常"
        elif set(runs) != set(ARMS):
            state = f"待完成 {len(runs)}/3"
        else:
            finished += 1
            outputs = config["outputs"] + (
                config.get("solution_outputs", []) if mode == "solution" else []
            )
            state, files, terminal, checkpoints, official = verdict(
                directory, config, runs, outputs
            )
            passed += official == "通过"
        kind = {"solution": "独立验收", "--sync-commands": "同步"}.get(
            mode, "探针" if "image_trial" in data else "回放"
        )
        rows.append(
            f"| {number} | `{task.name}` | {kind} | {state} | "
            + " | ".join(times)
            + f" | {files} | {terminal} | {checkpoints} | {official} | `{directory.name}` |"
        )
    return "\n".join(
        [
            f"## examples/tb 复测：`{round_id}`",
            "",
            f"本轮已记录 **{recorded}** 次后端运行，**{finished}** 组三端执行完整，**{passed}** 组有三端官方通过证据。",
            f"CLI SHA-256：`{next(iter(builds), '—')}`。每题每模式仅列本轮最近一次三端尝试。",
            "各端耗时单位为秒，不含镜像准备；正数表示耗时更长。文件、终端、调用/用例三列均按 **Linux FW / RNGK** 分别对比 Docker。",
            "“一致”指原始值相同，“等价”指忽略非业务差异后相同。“缺项”表示该后端未取得全部文件，“基线缺项”指 Docker 缺项。",
            "“对照通过”表示 `verify.sh` 未发现错误，不等于官方验收通过。告警表示末帧出现报错或输入未确认。",
            "回放比较调用记录和可观测的 Shell 状态；独立验收比较 pytest 用例及结果。只有官方列表示任务评分。",
            "回放、同步、探针和独立解法不合并计算性能。旧轮次不补入空缺。",
            "",
            "| # | 题目 | 模式 | 综合对照 | Docker | Linux FW | RNGK | RNGK/Docker | Linux FW/Docker | 文件 | 终端 | 调用/用例 | 官方 | 记录 |",
            "|---:|---|---|---|---:|---:|---:|---:|---:|---|---|---|---|---|",
            *rows,
        ]
    )
