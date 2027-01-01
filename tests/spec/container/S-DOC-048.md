# S-DOC-048：J03 拒绝将旧的 OCI 组合配置改派到 VM


**语义**：指定 `--vm`、持久 stage 和输出采集，仍必须拒绝含原生 OCI 执行器、只读根和隔离网络的旧配置。

**理由**：CLI 覆盖参数不能抹去配置文件中已不支持的执行边界。

**违反示例**：启动 Host 或 VM、修改旧配置、创建 stage 或写入结果文件。

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" doc S-DOC-048 --timeout 180 <<'CASE'
> require_python3
> case_setup
> cat > legacy.toml <<'TOML'
> [run]
> executor = "container"
> [container]
> read_only_rootfs = true
> network = "none"
> image = "example.invalid/test:latest"
> TOML
> assert_task_refused 1 'unknown variant `container`' --config legacy.toml --vm --name container-full --stdio capture
> CASE
PASS S-DOC-048
```
