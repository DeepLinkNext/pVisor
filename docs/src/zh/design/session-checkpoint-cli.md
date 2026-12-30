# Session 检查点与分叉

工作区检查点为新命令保存文件。执行检查点保存运行中 VM 的状态，使其中的进程能继续执行。
`resume` 保留 Session 身份，`fork` 创建独立的 Session。命令与示例见
[检查点与分叉](../guides/fork-checkpoint.md)。

## 实现与验收边界 {#10-当前实现与验收边界}

| 操作 | 对源 Session 的影响 | 保留的状态 |
| --- | --- | --- |
| 工作区检查点 | 要求 Session 已停止 | upper 层、冲突前像、代次和外部 lower 引用，不含进程内存 |
| 执行检查点 | 通过在线 owner 的私有控制 socket 捕获，源执行继续运行 | 同一[一致性切面](environment-snapshot.md#consistent-cut)内的 CPU、RAM、设备与文件 |
| 挂起 | 封存执行检查点并等待原生终止确认 | 只有终止回执与 Session、Execution 和请求匹配，才发布挂起恢复点 |
| 恢复 | 只允许继续当前挂起恢复点 | 保留 Session，创建拥有独立租约、记录和 Bundle 的新 Execution |
| 执行分叉 | 捕获运行中的源执行，或选用已发布检查点或挂起恢复点 | 私有 RAM 与 upper 层、来源关系和持久分支引用 |

原生执行捕获要求 Linux x86_64 或 Apple Silicon macOS、完整自有的 rootfs、私有 RAM 且无网络设备。
不支持宿主根目录 `/`、可写 RAM backing、内存池或冷页压缩。运行时拒绝不兼容的配置，不会自行修改。
恢复要求相同的宿主启动周期、二进制和固件，保留捕获时的 guest 环境。
`--eager-ram` 在启动前读完全部 RAM。Linux 本地恢复默认按需加载；macOS 本地恢复始终只物化一次 RAM。
详见 [CLI 限制](../reference/cli.md#full-vm-execution-checkpoints)。

## 归属与重试

`session.json`（版本 4）保存生命周期与请求状态。`execution-session-root.json` 将 Execution
关联到根 Session。请求接收、检查点发布与原生终止分别提交。重复已接收的请求 ID 不会再次启动 VM
或捕获；更改已绑定参数会被拒绝。超时不撤销请求。恢复准备在接收 `ExecutionHandle` 前失败时，
挂起恢复点仍可重试。PID 消失不能代替回执。交接中断后重试前，先核对[失败语义](failure-semantics.md)。

工作区清单（schema 3）绑定种类、Execution、代次、文件系统层与访问策略。工作区分支使用同一
文件系统上的硬链接，写回前按原始前像核对宿主文件。执行元数据使用独立的锁，因此父 VM 运行时
仍可选择已发布的检查点。工作区内的 stage 使用独立捕获存储。只有经启动绑定认证、对 guest
隐藏的管理目录才可排除在捕获范围外。

存储层校验内容、兼容性和归属。导入基底的封印要求版本 2 的摘要绑定内容索引。
删除前检查恢复点、分支引用和读者租约。`drop` 和 `kill --session` 不释放分支引用。
`gc` 只处理 Session 所属存储中的未引用 RAM 对象、待提交对象、墓碑和工作区事务，
不跨 Session 删除已发布的检查点。

## 硬件验证

Linux x86_64 KVM/FUSE 验收覆盖捕获、恢复、分叉、打开的文件描述符、内存连续性、
请求重试身份和删除保护。默认不运行这组实机测试。

```bash
PVISOR_TEST_LIBRARY_DIR=/path/to/firmware mise run test -- pvisor-cli -- --test session_execution_vm --run-ignored only --test-threads 1
```
