# S-DOC-042：H02 拒绝已移除的 Gateway 录制选项


建议场景：迁移旧配置，确认录制请求不会被静默忽略。

**语义**：CLI 或 TOML 请求 Gateway 录制时必须在任务启动前报错。不执行命令，不写轨迹或结果。`--record-destination` 仍须拒绝。

**理由**：检查每个退役选项，避免将不支持的录制请求当作普通路由或直接执行。

**违反示例**：旧参数被接受、配置被改写，或拒绝后出现任务、结果文件或 `.capture`。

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
> assert_task_refused 125 "invalid value 'capture' for '--gateway-mode" --config ./pvisor.toml --gateway-mode capture
> assert_task_refused 125 'unknown flag: --gateway-level' --config ./pvisor.toml --gateway-level summary
> assert_task_refused 125 'unknown flag: --gateway-debug' --config ./pvisor.toml --gateway-debug
> printf '[gateway]\nmode = "capture"\n' > capture.toml
> assert_task_refused 1 'unknown variant `capture`' --config capture.toml
> printf '[gateway]\nmode = "route"\nlevel = "dialogue"\n' > level.toml
> assert_task_refused 1 'unknown field `level`' --config level.toml
> test -z "$(find "$CASE_ROOT" -name .capture -print)"
> CASE
PASS S-DOC-042
```
