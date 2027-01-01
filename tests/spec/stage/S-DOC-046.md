# S-DOC-046：J01 Host 暂存、禁止网络、标准输出和资源限制


建议场景：适合上线前验证多项能力组合的端到端任务。

准备：Linux user/mount namespace 和 FUSE 可用。

**语义**：原 workspace 不变；stage 记录 `result.txt`，结果保存 stdout 和资源请求，网络标记为禁止连接。不创建 Gateway 轨迹。

**理由**：组合使用 Host stage、禁止网络、输出采集和资源限制。标准输出采集不需要录制模型对话。

**违反示例**：result.txt 穿透工作区，输出、资源或网络证据缺失，或产生本地轨迹。

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" doc S-DOC-046 --timeout 180 <<'CASE'
> require_python3
> require_stage
> case_setup
> case_run success <<'CASE_COMMAND'
> pvisor run --config ./pvisor.toml --name host-full \
>   --stage "$CASE_ROOT/host-full" \
>   --overlaynet-deny-all \
>   --stdio capture \
>   --memory 512MiB \
>   --max-processes 64 \
>   --overlayfs-max-size 2GiB \
>   --max-cpu-time 30s \
>   -- /bin/sh -c 'pwd; printf changed > result.txt'
> CASE_COMMAND
>
> bundle_expect run.agent host-full
> test "$(bundle_get run.output.stdout)" = "$(record_get overlay.merged_dir)"
> bundle_expect network.policy.mode no-network
> bundle_expect safety.network_non_bypassable true
> bundle_expect safety.filesystem_changes_staged true
> bundle_contains filesystem.changes result.txt
> bundle_expect resources.requested.memory_bytes 536870912
> bundle_expect resources.requested.processes 64
> bundle_expect resources.requested.cpu_time_ms 30000
> test ! -e result.txt
> bundle_expect run.state completed
> bundle_expect run.exit_code 0
> assert_absent "$PVISOR_CASE_ROOT/host-full/.capture"
> CASE
PASS S-DOC-046
```
