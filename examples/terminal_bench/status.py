"""Print the most recent all-backend attempt per task without modifying results."""
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def latest(task):
    attempts = sorted(task.glob(".work/*/summary.json"), key=lambda p: p.stat().st_mtime, reverse=True)
    for path in attempts:
        data = json.loads(path.read_text())
        if data.get("selection", "all") == "all":
            return data
    return None


def row(task):
    number = json.loads((task / "task.json").read_text())["number"]
    data = latest(task)
    if not data:
        return number, task.name, "—", "—", "—", "no run"
    runs = data["runs"]
    cells = [
        f"{r['seconds']:.3f}" if r["complete"] else f"{r['calls']}/{data['expected']} incomplete"
        for r in runs
    ]
    status = data.get("error") or ("unfinished" if len(runs) < 3 else
                                  " / ".join(r["comparison"] for r in runs[1:]))
    return number, task.name, *cells, *(["—"] * (3 - len(cells))), status.replace("|", "\\|")


if __name__ == "__main__":
    print("| # | Task | Docker s | Linux FW s | RNGK s | FW / RNGK vs Docker |")
    print("|---:|---|---:|---:|---:|---|")
    for values in sorted(row(f.parent) for f in ROOT.glob("*/task.json")):
        print("| " + " | ".join(map(str, values)) + " |")
