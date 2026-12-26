# 绕过容器 CLI 后，哪些操作仍有差距？

Benchmark: [B-VM-MICRO](../REGISTRY.md#b-vm-micro)，diagnostic。
[Rust 入口](../criterion/src/vm_guest/micro.rs)使用固定随机区组，不是 Criterion 版本回归门禁。

先在[三条产品路径](paths.md)中选出问题负载，再用同一个 `--case` 看直接 VM 对照：

```sh
mise run benchmark -- suite    --case repair --list
mise run benchmark -- vm-micro --case repair --list
```

`repair` 和 `pack` 只取该任务关联的探针，各跑两档 CPU，不在这里运行 CLI 或 E2E。
`micro/vm` 只选 guest 操作（22 项 × 两档 CPU），`runtime/vm` 只选 4 vCPU
直接启动；`vm-micro` 默认包含两者。三种写法均支持 `--list`。
Linux FW 和 RNGK 用相同 `vm_api_case` 及普通 virtio-fs，参照是独占
ext4/virtio-blk 的 **Firecracker**，不是 Docker。结果只能作为排查线索，不能和
容器测量合并，也不代表 Stage、WAL 或断电持久性。

## 准备和执行

按[构建说明](../vm/guest.md#本地复现)准备一版 VM API runner、Linux FW、固定版本的
Firecracker 和 Linux 内核。需要 Linux x86_64/KVM、`e2fsprogs`、静态链接的 `cc` 及
ext4/XFS/btrfs 上的新输出目录。入口只构建测量工具和探针，不下载或修改被测制品。

```bash
export PVISOR_BENCH_LINUX_FW=/prepared/libkrunfw.so.5
export PVISOR_BENCH_FIRECRACKER=/prepared/firecracker
export PVISOR_BENCH_FC_KERNEL=/prepared/vmlinux
# --binary 默认为测量工具旁的 examples/vm_api_case
mise run benchmark -- vm-micro --case repair --quick
mise run benchmark -- vm-micro --case memory-discard-4vcpu
mise run benchmark -- vm-micro
```

默认从允许的 CPU 中选不同物理核上的四个逻辑 CPU，也可设置 `CPU_LIST=2,3,4,5`。
要使用预编译探针，分别指定 `PVISOR_BENCH_GUEST` 和 `PVISOR_BENCH_STARTUP_GUEST`。
旧命令 `mise run microbench -- memory --quick` 仍可用，始终从内嵌源码编译探针，
沿用 `benchmark/vm/.data/micro.*/result/` 输出位置。

## 负载选择与报告

| `--case` | 范围 |
|---|---|
| `all`（默认） | [22 项操作](../vm/guest.md#测量内容) × 两档 CPU，加一项直接启动 |
| `micro` | 两档 CPU 的全部运行时操作，不含直接启动 |
| `core` / `io` | 与 CI 相同的两个分片，各 11 项 × 两档 CPU |
| `cpu` / `syscall` / `process` / `sync` / `timer` | 整数运算、getpid、子进程回收、同核 futex、timerfd |
| `ipc` / `smp` | 普通管道、强制跨核管道（2、4 vCPU） |
| `memory` | 拷贝、首次触页、匿名页丢弃 |
| `vfs` | FD 复用（core）、文件树和 tmpfs 元数据及目录遍历（io） |
| `storage` / `tmpfs` | 磁盘文件、内存文件数据路径 |
| `startup` | 4 vCPU，宿主启动 VMM 到观察到首条用户命令标记，不含 daemon 预热 |

操作名默认选两档，带 `-4vcpu` 后缀只选 4 vCPU。运行时在 guest 内计时，排除启动与退出。
每项先验证一个预热区组，再做 30 个平衡随机区组；`--quick` 为 6 组，不估计区间。
每台 VM 使用新可写根，任一项失败即停。保留全部慢样本，不计算总分。

`report.md` 和各子系统分表展示中位耗时及中位数之比。最后两列为同区组 RNGK 分别减
Linux FW 和 Firecracker 的配对差中位数；正式模式附符号区间，跨零时不能仅凭比值下
结论，未校正多重比较。`summary.json`、制品摘要、实际执行顺序和各臂日志
在同一批次目录。用户选型的固定 17 项协议仍用 [vm/guest-kernels](../vm/guest-kernels.md)。
