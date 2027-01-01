# S-DOC-032：F03 拒绝原生 OCI 的运行时和根文件系统参数


**语义**：旧的 runtime、rootfs 和 image 参数分别拒绝，不调用外部运行时，不拉取镜像。

**理由**：宿主目录不能被旧的 OCI 参数隐式授权给其他执行器。

**违反示例**：调用了测试运行时、改动了工作区，或仅因镜像不存在才报错。

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" doc S-DOC-032 --timeout 180 <<'CASE'
> require_python3
> case_setup
> printf '#!/bin/sh\ntouch "$CASE_ROOT/runtime-called"\n' > "$CASE_ROOT/bin/runc"
> chmod 755 "$CASE_ROOT/bin/runc"
> assert_task_refused 125 'unknown flag: --container-runtime' --config ./pvisor.toml --container-runtime runc --rootfs host
> assert_absent "$CASE_ROOT/runtime-called"
> assert_task_refused 125 'unknown flag: --container-rootfs' --config ./pvisor.toml --container-rootfs "$WS"
> assert_task_refused 125 'unknown flag: --container-image' --config ./pvisor.toml --container-image example.invalid/test:latest
> CASE
PASS S-DOC-032
```
