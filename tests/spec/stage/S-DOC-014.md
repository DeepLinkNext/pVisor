# S-DOC-014：C03 显式丢弃持久 stage 的改动


建议场景：适合隔离文件变更、保留 stage 或验证 whole-rootfs 的任务。

准备：Linux user/mount namespace 或 macOS Seatbelt 可用。

**语义**：stage 目录保留，运行记录的文件系统状态变为 `discarded`；原 workspace 没有新文件。

**理由**：非交互脚本必须先审查剩余改动，再用 `pvisor drop --reviewed ID` 丢弃对应清单。

**违反示例**：drop 后记录仍标为 staged，或原工作区得到 result.txt。

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" doc S-DOC-014 --timeout 180 <<'CASE'
> require_python3
> require_stage
> case_setup
> case_run success <<'CASE_COMMAND'
> pvisor run --config ./pvisor.toml --stage "$CASE_ROOT/stage-drop" -- /bin/sh -c 'printf changed > result.txt'
> CASE_COMMAND
>
> expect_refused pvisor drop "$CASE_ROOT/stage-drop" </dev/null 2>"$CASE_ROOT/refused"
> grep -Fq 'drop --reviewed' "$CASE_ROOT/refused"
> assert_changes "$CASE_ROOT/stage-drop" <<'CHANGES'
> added result.txt
> CHANGES
> id=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["review_context"]["review_id"])' < "$CASE_ROOT/review.json")
> pvisor drop "$CASE_ROOT/stage-drop" --reviewed "${id:?}"
> record_expect overlay.state discarded "$PVISOR_CASE_ROOT/stage-drop"
> test ! -e result.txt
> test -f "$PVISOR_CASE_ROOT/stage-drop/run-bundle.json"
> CASE
PASS S-DOC-014
```
