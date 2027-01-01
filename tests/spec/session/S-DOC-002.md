# S-DOC-002：A02 显式启动任务，拒绝隐式 Host 执行


建议场景：适合第一次使用 pVisor、确认命令和 Session 身份。

**语义**：顶层任务选项不能隐式启动 Host 命令。`run --config` 和显式 `spawn` 都输出当前工作目录，两次运行各自生成记录。

**理由**：显式选择任务入口，避免把容器选项误解为在宿主直接执行的授权。

**违反示例**：省略入口仍执行命令，或两个显式入口的工作目录输出不同。

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" doc S-DOC-002 --timeout 180 <<'CASE'
> require_python3
> case_setup
> expect_exit 125 pvisor --stdio inherit -- /bin/sh -c 'touch launched' 2>"$CASE_ROOT/error"
> grep -Fq 'run --config' "$CASE_ROOT/error"
> assert_absent launched
> test -z "$(find "$PVISOR_RUN_HOME" -mindepth 1 -print)"
> case_run success <<'CASE_COMMAND'
> pvisor run --config ./pvisor.toml --stdio inherit -- /bin/pwd > configured.txt
> pvisor spawn --stdio inherit -- /bin/pwd > explicit.txt
> CASE_COMMAND
>
> diff configured.txt explicit.txt
> test "$(cat configured.txt)" = "$(cd "$PVISOR_CASE_WORKSPACE" && pwd -P)"
> test "$(find "$PVISOR_RUN_HOME" -name run-bundle.json | wc -l)" -eq 2
> bundle_expect run.agent pwd
> CASE
PASS S-DOC-002
```
