# S-DOC-033：F04 逐项拒绝旧的 OCI 挂载和身份参数


**语义**：原生 OCI 的平台、工作目录、用户、只读根文件系统和挂载参数都不能被其他执行器接受。

**理由**：逐项传入旧参数，避免第一个解析错误掩盖其他参数被意外接受的问题。

**违反示例**：任何一个旧参数被忽略，或允许了意外的共享写入。

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" doc S-DOC-033 --timeout 180 <<'CASE'
> require_python3
> case_setup
> assert_task_refused 125 'unknown flag: --container-platform' --config ./pvisor.toml --container-platform linux/amd64
> assert_task_refused 125 'unknown flag: --container-workdir' --config ./pvisor.toml --container-workdir /workspace
> assert_task_refused 125 'unknown flag: --container-user' --config ./pvisor.toml --container-user 1000:1000
> assert_task_refused 125 'unknown flag: --container-read-only-rootfs' --config ./pvisor.toml --container-read-only-rootfs
> assert_task_refused 125 'unknown flag: --container-mount' --config ./pvisor.toml \
>   --container-mount "source=\"$WS\",target=\"/workspace\",read_only=false"
> printf '[[container.mounts]]\nsource = "."\ntarget = "/workspace"\n' > mounts.toml
> assert_task_refused 1 'unknown field `container`' --config mounts.toml
> CASE
PASS S-DOC-033
```
