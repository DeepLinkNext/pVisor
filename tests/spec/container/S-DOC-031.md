# S-DOC-031：F02 拒绝旧的容器网络设置


**语义**：即便未指定执行器，也不能忽略 `[container]` 网络设置或 `--container-network none`。

**理由**：忽略旧的隔离网络请求可能会让命令在宿主网络上执行。

**违反示例**：旧网络设置被静默丢弃，命令执行或创建了运行记录。

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" doc S-DOC-031 --timeout 180 <<'CASE'
> require_python3
> case_setup
> assert_task_refused 125 'unknown flag: --container-network' --config ./pvisor.toml --container-network none
> printf '[container]\nnetwork = "none"\n' > legacy.toml
> assert_task_refused 1 'unknown field `container`' --config legacy.toml
> CASE
PASS S-DOC-031
```
