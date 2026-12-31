# S-DOC-042：H02 JSON 记录


建议场景：适合接入 Gateway、模型路由或记录轨迹的任务。

**语义**：启用 Gateway 捕获后，任务目录中的 `.capture/events.trace.jsonl` 非空。首行是 JSON 格式头，后续记录按顺序包含本次任务的开始和结束事件。已退役的 `--record-destination` 必须在启动前被拒绝。

**理由**：即使命令没有发送模型请求，也能从 Gateway 轨迹核对捕获的起止边界，不需要通用执行日志。

**违反示例**：事件文件为空、首行不是 JSON 对象、事件缺失或属于其他任务，或旧参数仍可启动命令。

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" doc S-DOC-042 --timeout 180 <<'CASE'
> require_python3
> case_setup
> status=0
> pvisor --record-destination "$CASE_ROOT/events.jsonl" -- /bin/sh -c 'touch launched' >"$CASE_ROOT/retired.log" 2>&1 || status=$?
> test "$status" -eq 125
> grep -q -- '--record-destination' "$CASE_ROOT/retired.log"
> test ! -e launched
> test ! -e "$CASE_ROOT/events.jsonl"
> case_run success <<'CASE_COMMAND'
> pvisor run --session --gateway-mode capture --gateway-level summary -- "$CASE_TRUE"
> CASE_COMMAND
>
> trace="$(record_get storage)/.capture/events.trace.jsonl"
> test -s "$trace"
> python3 - "$trace" "$(record_get run_id)" <<'PY'
> import json, sys
> with open(sys.argv[1], encoding="utf-8") as stream:
>     header = json.loads(next(stream))
>     assert header["format"] == "pvisor.trace/6" and header["journal"]
>     names = []
>     for offset, row in enumerate(map(json.loads, stream)):
>         assert row["position"] == {"journal": header["journal"], "offset": offset}
>         assert row["event"]["trace_id"] == sys.argv[2]
>         names.append(row["event"]["data"]["name"])
>     assert names == ["session.started", "session.ended"], names
> PY
> CASE
PASS S-DOC-042
```
