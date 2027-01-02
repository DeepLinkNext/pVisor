"""Normalize public agent trajectories into command/edit replay plans."""

import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent
TASKS = ROOT / "tasks"


def load_json(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def parse_args(raw):
    if isinstance(raw, dict):
        return raw
    if isinstance(raw, str):
        try:
            value = json.loads(raw)
        except json.JSONDecodeError:
            return {"command": raw}
        return value if isinstance(value, dict) else {"command": raw}
    return {}


def first_cwd(actions, fallback):
    for action in actions:
        for key in ("path", "command"):
            value = action.get(key)
            if isinstance(value, str) and value.startswith("/"):
                parts = value.split()
                token = parts[0] if key == "command" else value
                if token.startswith("/") and token.count("/") >= 1:
                    root = "/" + token.strip("/").split("/")[0]
                    if root not in ("/bin", "/usr", "/opt", "/tmp", "/dev", "/proc"):
                        return root
    return fallback


def add_bash(actions, ident, command):
    if command:
        actions.append(dict(id=ident, kind="bash", command=command))


def add_edit(actions, ident, path, old, new, replace_all=False):
    if path:
        actions.append(
            dict(
                id=ident,
                kind="edit",
                path=path,
                old=old or "",
                new=new or "",
                replace_all=replace_all,
            )
        )


def add_write(actions, ident, path, content):
    if path:
        actions.append(dict(id=ident, kind="write", path=path, content=content or ""))


def add_skip(actions, ident, reason):
    actions.append(dict(id=ident, kind="skip", reason=reason))


def from_openai_messages(messages):
    actions = []
    index = 0
    for message in messages:
        for call in message.get("tool_calls") or []:
            index += 1
            function = call.get("function") or {}
            name = (function.get("name") or call.get("name") or "").strip()
            args = parse_args(
                function.get("arguments") if "arguments" in function else call.get("arguments")
            )
            ident = call.get("id") or f"call-{index}"
            lower = name.lower()
            if (
                lower in {"bash", "shell", "execute_bash"}
                or "command" in args
                and lower
                not in {
                    "str_replace_editor",
                    "edit",
                    "write",
                }
            ):
                add_bash(actions, ident, args.get("command") or args.get("cmd"))
            elif lower in {"edit"}:
                add_edit(
                    actions,
                    ident,
                    args.get("path") or args.get("filePath") or args.get("file_path"),
                    args.get("old_string") or args.get("old_str") or args.get("oldText"),
                    args.get("new_string") or args.get("new_str") or args.get("newText"),
                    bool(args.get("replace_all")),
                )
            elif lower in {"write"}:
                add_write(
                    actions,
                    ident,
                    args.get("path") or args.get("filePath") or args.get("file_path"),
                    args.get("content") or args.get("contents") or args.get("file_text"),
                )
            elif lower == "str_replace_editor":
                command = args.get("command")
                path = args.get("path")
                if command == "str_replace":
                    add_edit(actions, ident, path, args.get("old_str"), args.get("new_str"))
                elif command == "create":
                    add_write(actions, ident, path, args.get("file_text"))
                elif command == "insert":
                    add_skip(actions, ident, "insert-not-replayed")
                else:
                    add_skip(actions, ident, f"editor-{command or 'unknown'}")
            else:
                add_skip(actions, ident, f"tool-{name or 'unknown'}")
    return actions


def from_rebench(traj):
    actions = []
    for event in traj.get("events") or []:
        if event.get("type") != "tool_call":
            continue
        ident = str(event.get("seq") or len(actions) + 1)
        name = event.get("tool") or ""
        args = event.get("input") or {}
        lower = name.lower()
        if lower in {"bash", "shell", "bash_terminal"}:
            add_bash(actions, ident, args.get("command") or args.get("cmd"))
        elif lower == "edit":
            add_edit(
                actions,
                ident,
                args.get("file_path") or args.get("path"),
                args.get("old_string") or args.get("old_str"),
                args.get("new_string") or args.get("new_str"),
                bool(args.get("replace_all")),
            )
        elif lower == "write":
            add_write(
                actions,
                ident,
                args.get("file_path") or args.get("path"),
                args.get("content") or args.get("contents"),
            )
        else:
            add_skip(actions, ident, f"tool-{name or 'unknown'}")
    return actions


def from_claude_native(path):
    actions = []
    index = 0
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        event = json.loads(line)
        message = event.get("message") or {}
        content = message.get("content") if isinstance(message, dict) else None
        if not isinstance(content, list):
            continue
        for block in content:
            if not isinstance(block, dict) or block.get("type") != "tool_use":
                continue
            index += 1
            ident = block.get("id") or f"call-{index}"
            name = block.get("name") or ""
            args = block.get("input") or {}
            if name == "Bash":
                add_bash(actions, ident, args.get("command"))
            elif name == "Edit":
                add_edit(
                    actions,
                    ident,
                    args.get("file_path"),
                    args.get("old_string"),
                    args.get("new_string"),
                    bool(args.get("replace_all")),
                )
            elif name == "Write":
                add_write(actions, ident, args.get("file_path"), args.get("content"))
            else:
                add_skip(actions, ident, f"tool-{name}")
    return actions


def from_codex_exec(path):
    actions = []
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        event = json.loads(line)
        item = event.get("item") or {}
        if event.get("type") != "item.completed":
            continue
        ident = item.get("id") or f"item-{len(actions) + 1}"
        if item.get("type") == "command_execution":
            add_bash(actions, ident, item.get("command"))
        elif item.get("type") == "file_change":
            add_skip(actions, ident, "codex-file-change-without-patch")
    return actions


def from_pi_native(path):
    actions = []
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        event = json.loads(line)
        if event.get("type") != "tool_execution_start":
            continue
        ident = event.get("toolCallId") or f"pi-{len(actions) + 1}"
        name = (event.get("toolName") or "").lower()
        args = event.get("args") or {}
        if name == "bash":
            add_bash(actions, ident, args.get("command"))
        elif name == "edit":
            add_edit(
                actions,
                ident,
                args.get("path"),
                args.get("oldText") or args.get("old_string"),
                args.get("newText") or args.get("new_string"),
            )
        elif name == "write":
            add_write(actions, ident, args.get("path"), args.get("content"))
        else:
            add_skip(actions, ident, f"tool-{name}")
    return actions


def swebench_image(instance):
    return "swebench/sweb.eval.x86_64." + instance.replace("__", "_1776_")


def rebench_image(instance, multilingual=False):
    if multilingual:
        return "swerebenchv2/" + instance.lower() + ":v0.3.2"
    return "swerebench/sweb.eval.x86_64." + instance.replace("__", "_1776_")


def scaleswe_image(instance):
    return "aweaiteam/scaleswe:" + instance


def source_path(number, name):
    return TASKS / str(number) / name


CASES = [
    dict(
        number=1,
        id="brane-claude-sympy-20590",
        collection="agentbrane-swebench-lite",
        image=swebench_image("sympy__sympy-20590"),
        cwd="/testbed",
        loader=lambda: from_claude_native(source_path(1, "source.jsonl")),
    ),
    dict(
        number=2,
        id="brane-codex-sympy-15345",
        collection="agentbrane-swebench-lite",
        image=swebench_image("sympy__sympy-15345"),
        cwd="/testbed",
        loader=lambda: from_codex_exec(source_path(2, "source.jsonl")),
    ),
    dict(
        number=3,
        id="brane-pi-django-11815",
        collection="agentbrane-swebench-lite",
        image=swebench_image("django__django-11815"),
        cwd="/testbed",
        loader=lambda: from_pi_native(source_path(3, "source.jsonl")),
    ),
    dict(
        number=4,
        id="rebench-claude-qwenpaw-3278",
        collection="swe-rebench-leaderboard",
        image=rebench_image("agentscope-ai__qwenpaw-3278"),
        cwd="/QwenPaw",
        loader=lambda: from_rebench(load_json(source_path(4, "source.json"))["trajectory"]),
    ),
    dict(
        number=5,
        id="rebench-codex-anyio-1134",
        collection="swe-rebench-leaderboard",
        image=rebench_image("agronholm__anyio-1134"),
        cwd="/testbed",
        loader=lambda: from_rebench(load_json(source_path(5, "source.json"))["trajectory"]),
    ),
    dict(
        number=6,
        id="rebench-swelike-vera-662",
        collection="swe-rebench-leaderboard",
        image=rebench_image("aallan__vera-662_interface"),
        cwd="/vera",
        loader=lambda: from_rebench(load_json(source_path(6, "source.json"))["trajectory"]),
    ),
    dict(
        number=7,
        id="rebench-go-gentle-ai-595",
        collection="swe-rebench-leaderboard",
        image=rebench_image("Gentleman-Programming__gentle-ai-595", multilingual=True),
        cwd="/gentle-ai",
        loader=lambda: from_rebench(load_json(source_path(7, "source.json"))["trajectory"]),
    ),
    dict(
        number=8,
        id="rebench-java-arcadedb-4281",
        collection="swe-rebench-leaderboard",
        image=rebench_image("ArcadeData__arcadedb-4281", multilingual=True),
        cwd="/arcadedb",
        loader=lambda: from_rebench(load_json(source_path(8, "source.json"))["trajectory"]),
    ),
    dict(
        number=9,
        id="rebench-python-nanobot-4048",
        collection="swe-rebench-leaderboard",
        image=rebench_image("HKUDS__nanobot-4048", multilingual=True),
        cwd="/nanobot",
        loader=lambda: from_rebench(load_json(source_path(9, "source.json"))["trajectory"]),
    ),
    dict(
        number=10,
        id="openswe-claude-h5netcdf-218",
        collection="open-swe-traces",
        image=scaleswe_image("h5netcdf_h5netcdf_pr218"),
        cwd="/testbed",
        loader=lambda: from_openai_messages(load_json(source_path(10, "source.json"))["messages"]),
    ),
    dict(
        number=11,
        id="openswe-opencode-odxtools-50",
        collection="open-swe-traces",
        image=scaleswe_image("mercedes-benz_odxtools_pr50"),
        cwd="/testbed",
        loader=lambda: from_openai_messages(load_json(source_path(11, "source.json"))["messages"]),
    ),
    dict(
        number=12,
        id="openswe-openhands-tappy-69",
        collection="open-swe-traces",
        image=scaleswe_image("python-tap_tappy_pr69"),
        cwd="/workspace/python-tap__tappy__1.0",
        loader=lambda: from_openai_messages(load_json(source_path(12, "source.json"))["messages"]),
    ),
    dict(
        number=13,
        id="openswe-sweagent-pyjwt-875",
        collection="open-swe-traces",
        image=scaleswe_image("jpadilla_pyjwt_pr875"),
        cwd="/testbed",
        loader=lambda: from_openai_messages(load_json(source_path(13, "source.json"))["messages"]),
    ),
    dict(
        number=14,
        id="openswe-miniswe-pyjwt-552",
        collection="open-swe-traces",
        image=scaleswe_image("jpadilla_pyjwt_pr552"),
        cwd="/testbed",
        loader=lambda: from_openai_messages(load_json(source_path(14, "source.json"))["messages"]),
    ),
]


def plan_for(case):
    actions = case["loader"]()
    cwd = case["cwd"] if case["cwd"] else first_cwd(actions, "/testbed")
    return dict(
        id=case["id"],
        collection=case["collection"],
        image=case["image"],
        cwd=cwd,
        timeout=90,
        actions=actions,
    )


def main():
    out = ROOT / ".work" / "extracted"
    out.mkdir(parents=True, exist_ok=True)
    mismatches = 0
    for case in CASES:
        plan = plan_for(case)
        path = out / f"{case['id']}.json"
        encoded = json.dumps(plan, indent=2, ensure_ascii=False) + "\n"
        path.write_text(encoded, encoding="utf-8")
        pinned = (TASKS / str(case["number"]) / "replay.json").read_text(encoding="utf-8")
        same = encoded == pinned
        if not same:
            mismatches += 1
        print(case["number"], case["id"], len(plan["actions"]), "match" if same else "DIFF")
    if mismatches:
        raise SystemExit(f"{mismatches} extracted plans differ from pinned replay.json")


if __name__ == "__main__":
    main()
