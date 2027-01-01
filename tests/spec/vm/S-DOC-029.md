# S-DOC-029：E06 拒绝 executor 冲突


建议场景：适合需要 VM guest kernel、独立 rootfs 或更强隔离的任务。

**语义**：`--vm` 不能和旧的 `--executor host` 参数混用。Host 配置不接受 VM 专属的 `--rootfs`，拒绝时说明需要 VM。

**理由**：用 `run.executor` 选择执行器，既检查旧参数的诊断，也检查配置与 rootfs 的冲突。

**违反示例**：--vm 与 --executor host 的冲突被忽略并启动了工作负载。

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" doc S-DOC-029 --timeout 180 <<'CASE'
> require_python3
> case_setup
> printf '[run]\nexecutor = "host"\n' > host.toml
> assert_task_refused 125 'unknown flag: --executor' --config host.toml --vm --executor host --rootfs host
> assert_task_refused 1 "--rootfs requires --vm or run.executor = 'vm'" --config host.toml --rootfs host
> CASE
PASS S-DOC-029
```
