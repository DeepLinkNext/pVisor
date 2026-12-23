"""Print the latest all-backend attempts or refresh the live Markdown section."""

import argparse
import fcntl
import json
import os
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent / "tasks"
REPORT = ROOT.parent / "terminal-bench-single.md"
MULTI_REPORT = ROOT.parent / "terminal-bench-multi.md"
START = "<!-- default-replay:start -->"
END = "<!-- default-replay:end -->"
ARMS = ("docker", "linux-fw", "rngk")


def latest(task):
    attempts = sorted(
        task.glob(".work/*/summary.json"), key=lambda p: p.stat().st_mtime, reverse=True
    )
    for path in attempts:
        data = json.loads(path.read_text())
        if (
            not data.get("round")
            and data.get("selection", "all") == "all"
            and data.get("mode") != "solution"
        ):
            return data
    return None


def row(task):
    config = json.loads((task / "task.json").read_text())
    number, name = config["number"], config["trial"].partition("__")[0]
    data = latest(task)
    if not data:
        return number, name, "—", "—", "—", "no run"
    runs = data["runs"]
    cells = [
        f"{r['seconds']:.3f}" if r["complete"] else f"{r['calls']}/{data['expected']} incomplete"
        for r in runs
    ]
    status = data.get("error") or (
        "unfinished" if len(runs) < 3 else " / ".join(r["comparison"] for r in runs[1:])
    )
    return number, name, *cells, *(["—"] * (3 - len(cells))), status.replace("|", "\\|")


def comparison(ref, other, outputs):
    if not ref or not other:
        return "待测"
    if not ref["complete"] or not other["complete"]:
        return "未完成"
    if not outputs:
        return "未配置"
    both = ref["files"].keys() & other["files"].keys()
    if any(ref["files"][key] != other["files"][key] for key in both):
        return "不同"
    if len(both) == len(outputs):
        return "一致"
    if ref["files"].keys() != other["files"].keys():
        return "取得范围不同"
    return f"部分一致 {len(both)}/{len(outputs)}" if both else "均未取得"


def delta(seconds, baseline):
    if baseline <= 0:
        return "—"
    change = round((seconds / baseline - 1) * 100, 1)
    return f"{change:+.1f}%" if change else "0.0%"


def render(records):
    builds = {d["binary_sha256"] for _, _, d in records}
    if len(builds) != 1:
        raise ValueError("Refusing to pool missing or mixed builds")
    rows, paired = [], []
    for number, name, data in sorted(records):
        runs = {r["backend"]: r for r in data["runs"]}
        ref = runs.get("docker")
        times, files, frames = [], [], []
        for arm in ARMS:
            r = runs.get(arm)
            if not r:
                times.append("—")
            else:
                seconds = f"{r['seconds']:.3f}" if "seconds" in r else "—"
                times.append(
                    f"{seconds} ({r['calls']}/{data['expected']})" + ("" if r["complete"] else " ✗")
                )
            if arm != "docker":
                files.append(comparison(ref, r, data["outputs"]))
                comparable = ref and ref["complete"] and r and r["complete"]
                match = r.get("frame_matches") if comparable else None
                frames.append({True: "一致", False: "不同"}.get(match, "—"))
        if data.get("error"):
            state = "运行异常" if runs else "准备异常"
        elif len(runs) < 3:
            state = "待完成"
        elif not all(r["complete"] for r in runs.values()):
            state = "未完整"
        elif "image_trial" in data:
            state = "独立探针"
        else:
            state = "完整"
            paired.append((runs, data["wait"]))
        for arm in ("rngk", "linux-fw"):
            other = runs.get(arm)
            if ref and ref["complete"] and other and other["complete"]:
                times.append(delta(other["seconds"], ref["seconds"]))
            else:
                times.append("—")
        rows.append(
            f"| {number} | `{name}` | {state} | "
            + " | ".join(times)
            + f" | {' / '.join(files)} | {' / '.join(frames)} |"
        )

    recorded = sum(len(d["runs"]) for _, _, d in records)
    lines = [
        "## 默认参数复验（四组并行）",
        "",
        f"二进制 SHA-256 `{next(iter(builds))}`。各题最新尝试中已记录 **{recorded}** 次后端运行，"
        f"**{len(paired)}** 题三端完整回放。只列已启动的题目，每题取最近一次三端尝试。",
        "",
    ]
    if paired:
        totals = [sum(runs[a]["seconds"] for runs, _ in paired) for a in ARMS]
        wait = sum(w for _, w in paired)
        lines += [
            "| 后端 | 配对累计秒数 | 相对 Docker | 减去规定等待后（秒） |",
            "|---|---:|---:|---:|",
        ]
        for label, value in zip(("Docker", "Linux FW", "RNGK"), totals):
            relative = "基线" if label == "Docker" else delta(value, totals[0])
            lines.append(f"| {label} | {value:.3f} | {relative} | {value - wait:.3f} |")
        lines.append("")
    lines += [
        "保留原始等待，部分轨迹额外同步提示符。耗时含启动与等待，不含镜像准备和产物提取。"
        "完整仅表示回放器完成调用，不代表命令全部执行或解题正确。仅汇总同轮三端完整的原题，不含独立探针。",
        "",
        "下表各端为秒数（已记录调用/预期调用）。文件与末帧按 Linux FW / RNGK 对 Docker 分列。"
        "“均未取得”包含文件不存在或复制失败，不代表文件一致。“待完成”包括正在运行或中断的尝试。",
        "",
        "相对耗时 =（后端耗时 / Docker 耗时 − 1）× 100%。正数表示更慢，负数表示更快；该后端或 Docker 未完成时显示 —。",
        "",
        "| # | 题目 | 回放 | Docker | Linux FW | RNGK | RNGK/Docker | Linux FW/Docker | 文件 | 末帧 |",
        "|---:|---|---|---:|---:|---:|---:|---:|---|---|",
        *rows,
    ]
    return "\n".join(lines)


def update(report=REPORT, root=ROOT, *, round_id=None, multi=False):
    (root / ".work").mkdir(exist_ok=True)
    with (root / ".work/report.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        original = report.read_text()
        start, end = (
            ("<!-- tb-round:start -->", "<!-- tb-round:end -->") if round_id else (START, END)
        )
        if (
            original.count(start) != 1
            or original.count(end) != 1
            or original.index(end) < original.index(start)
        ):
            raise ValueError("invalid live report markers")
        if round_id:
            from round_report import render_round

            section = render_round(root, round_id, multi=multi)
        else:
            records = [
                (d["number"], d["trial"].partition("__")[0], d)
                for task in root.iterdir()
                if (task / "task.json").is_file() and (d := latest(task))
            ]
            if not records:
                return
            section = render(records)
        new = (
            original.split(start)[0] + start + "\n" + section + "\n" + end + original.split(end)[1]
        )
        if new == original:
            return
        with tempfile.NamedTemporaryFile("w", dir=report.parent, delete=False) as out:
            out.write(new)
        tmp = Path(out.name)
        try:
            tmp.chmod(report.stat().st_mode)
            if report.read_text() != original:
                raise RuntimeError("report edited during refresh")
            os.replace(tmp, report)
        finally:
            tmp.unlink(missing_ok=True)
        print(section.splitlines()[2], flush=True)


def watch_results(round_id=None, *, multi=False):
    # Watch only the task, run list and run directories, never the unpacked rootfs.
    from watchfiles import watch

    report = MULTI_REPORT if multi else REPORT
    while True:
        paths = {f.parent for f in ROOT.glob("*/task.json")}
        paths.update(ROOT.glob("*/.work"))
        paths.update(ROOT.glob("*/.work/run-*"))
        if multi:
            paths.update(p.parent for p in ROOT.glob("*/.work/batch-*/*/summary.json"))
        update(report, round_id=round_id, multi=multi)
        for changes in watch(
            *paths, recursive=False, watch_filter=None, yield_on_timeout=True, rust_timeout=60000
        ):
            names = {Path(path).name for _, path in changes}
            if (
                not changes
                or ".work" in names
                or any(n.startswith(("run-", "batch-")) for n in names)
            ):
                break
            if "summary.json" in names:
                update(report, round_id=round_id, multi=multi)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--update", action="store_true", help="refresh the selected Markdown report")
    mode.add_argument(
        "--watch", action="store_true", help="refresh as results arrive (needs watchfiles)"
    )
    parser.add_argument("--round", help="select the TB_ROUND shown in the report")
    parser.add_argument("--multi", action="store_true", help="report multi-trajectory batches")
    args = parser.parse_args()
    if (args.round or args.multi) and not (args.watch or args.update):
        parser.error("--round and --multi require --watch or --update")
    if args.watch or args.update:
        args.round = args.round or os.getenv("TB_ROUND")
        if not args.round:
            parser.error("select the report round with --round or TB_ROUND")
    if args.watch:
        watch_results(args.round, multi=args.multi)
    if args.update:
        update(MULTI_REPORT if args.multi else REPORT, round_id=args.round, multi=args.multi)
        raise SystemExit
    print("| # | Task | Docker s | Linux FW s | RNGK s | FW / RNGK vs Docker |")
    print("|---:|---|---:|---:|---:|---|")
    for values in sorted(row(f.parent) for f in ROOT.glob("*/task.json")):
        print("| " + " | ".join(map(str, values)) + " |")
