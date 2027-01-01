# S-DOC-047：J02 VM + image rootfs + stage + OverlayNet + Gateway


建议场景：适合上线前验证多项能力组合的端到端任务。

准备：Linux；可访问 /dev/kvm；为脚本设置 PVISOR_CASE_IMAGE；PVISOR_CASE_AGENT 指向 guest 中也可执行的 Agent。

**语义**：VM 以请求的内存运行，保留 stage，启用 Gateway 路由但不创建 `.capture` 轨迹目录。

**理由**：组合验证镜像启动、暂存区、smoltcp 网络和 Gateway 路由。CI 使用 `/usr/bin/true` 验证启动，不访问示例上游。

**违反示例**：VM 未保留 stage、Gateway 未启动、产生本地轨迹，或丢失 4GiB 内存请求。

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" doc S-DOC-047 --timeout 180 <<'CASE'
> require_python3
> require_linux
> require_kvm
> require_image
> require_agent
> case_setup
> case_run success <<'CASE_COMMAND'
> cat > vm.toml <<'TOML'
> [run]
> executor = "vm"
> [gateway]
> mode = "route"
> [[gateway.routes]]
> name = "default"
> upstream = "https://example.com/v1"
> TOML
> pvisor run --config vm.toml --name vm-full \
>   --rootfs "image=$CASE_IMAGE" \
>   --stage "$CASE_ROOT/vm-full" \
>   --overlaynet auto \
>   --memory 4GiB \
>   --cpu 4 \
>   -- "$CASE_AGENT"
> CASE_COMMAND
>
> bundle_expect run.agent vm-full
> bundle_expect run.executor.isolation virtual_machine
> bundle_expect network.interception.driver vm-smoltcp
> bundle_expect filesystem.state staged
> bundle_expect resources.requested.memory_bytes 4294967296
> bundle_expect run.state completed
> record_get gateway_listen | grep -Eq '^127\.0\.0\.1:[0-9]+$'
> assert_absent "$PVISOR_CASE_ROOT/vm-full/.capture"
> CASE
PASS S-DOC-047
```
