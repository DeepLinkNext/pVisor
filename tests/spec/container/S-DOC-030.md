# S-DOC-030：F01 拒绝原生 OCI 执行器


**语义**：`run.executor = "container"` 和旧的 `--executor container` 都必须在启动前被拒绝。

**理由**：不能把退役的原生 OCI 任务默认为 Host 任务。用 `pvisor run IMAGE` 在 VM 中运行镜像。

**违反示例**：执行了命令、修改了输入、创建了任务或镜像存储，或未明确指出不支持的执行器。

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" doc S-DOC-030 --timeout 180 <<'CASE'
> require_python3
> case_setup
> assert_task_refused 125 'unknown flag: --executor' --config ./pvisor.toml --executor container
> printf '[run]\nexecutor = "container"\n' > legacy.toml
> assert_task_refused 1 'unknown variant `container`' --config legacy.toml
> CASE
PASS S-DOC-030
```
