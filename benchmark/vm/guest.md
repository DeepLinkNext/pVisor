# VM guest 回归门禁

Benchmark: B-VM-GUEST-ENG ([注册表](../REGISTRY.md#b-vm-guest-eng))，engineering A/B。
实现：[Criterion 入口](../criterion/src/vm_guest.rs)、[guest 探针](probe.c)。

## 门禁判据

每个分片在同一台 Linux x86_64/KVM 主机上顺序测量目标提交和待合并版本。每个版本都跑
pvisor-vm + Linux 固件、pvisor-vm + 嵌入式 Rust native kernel、固定的 Firecracker；
每个后端保留原有 17 项并增加 5 项，再用 4 vCPU 跑一次同组负载。每版共 132 项：
88 个独立的产品门禁和 44 个必测参照。每项只与同后端、同 vCPU 数的基线比较。
每项取 Criterion 的 `median.point_estimate`（ns/整项操作，越小越好）。
两个 pVisor 后端各自和自己的基线比：**顺序比较中任意一项超过基线的 115% 时，
在同一 runner 上用 16 对平衡 AB/BA 试次复核；复核的配对变化下四分位
（16 对中第 4 小值，保守的 95% 下界）也超过 115% 才失败**，不按平均分抵消。
复核只针对未通过项，阈值不变，也不重跑已通过项。
Firecracker 的两个读数用来识别宿主波动，不要求 pVisor 快于它。三个后端都必须给出有效结果；
缺 KVM、缺制品、超时、校验失败、缺少估计值都不放行。

CI 将 `core`（CPU、系统调用、进程、IPC、同步、定时器、FD、内存）与 `io`
（磁盘、tmpfs 和文件树）分配给两台独立 runner 并行运行，每片 11 项 × 两档 CPU × 三后端。
30 分钟是每片硬上限，不含排队和前置构建；不跨 runner 比较绝对读数。
分片减少关键路径上的 VM 启动次数，但总 runner 用量可能增加。
分支保护应要求聚合 `CI`，或同时要求 `VM guest regression gate` 和
`VM io regression gate`。PR 的 **Conversation** 中分别更新两张 22 行表，并排显示各后端的基线 → 候选
中位耗时（ms/整项）和变化率；顺序比较超过阈值的 pVisor 项会标红，平衡复核确认未超阈值的项按普通通过展示，并在表头注明复核数量。
末两列是候选版本的 RNGK 耗时除以 Linux FW 和 Firecracker 耗时，小于 1 表示 RNGK 耗时更低。
只用于排查差距，不影响门禁，也不代表随机配对的跨后端结论。
若本次测量未产出完整报告，评论会给出运行链接而不是显示通过。评论不改变门禁结果。
[benchmark CI](../../.github/workflows/pvisor-benchmark.yml) 在同仓库 PR 的 VM 门禁结束后直接调用
[评论工作流](../../.github/workflows/vm-guest-comment.yml)，不需要先合并 PR。运行时表与启动表由
`github-actions[bot]` 分别发布，后续提交更新原评论。只有发布作业需要写 PR 评论的权限；
fork 和 Dependabot 使用默认分支的 `workflow_run` 发布路径，该工作流合入默认分支后生效。
作业摘要仍显示每项判定；`vm-guest-<run_id>` 和 `vm-io-<run_id>` 制品保留构建
SHA、制品哈希、逐次命令与日志、Criterion 样本及 `comparison/report.md` 和 `comparison.json`。
若 CI 在测量阶段失败，先看失败 cell 的 `stderr.log`、`stdout.log` 和 `exit.json`。

**启用必需检查前先做 A/A 校准：** 将基线、候选指向同一份 VM 与固件制品，完整运行一次。
若门禁报红，这不是代码变慢的证据。核对两组 `manifest.json` 中的哈希与 CPU 亲和性，
对照该项的 Criterion `sample.json`、Firecracker 读数及宿主负载记录。保留失败批次；
在固定资源的空闲 runner 上建立稳定基线，不用参照项抵消失败或事后提高阈值。

## 测量内容

每次操作在新 VM 中执行，256 MiB、相同的静态探针，用 guest 的 `CLOCK_MONOTONIC` 计时。
无后缀项仍用 1 vCPU（`ipc-wake-cross-vcpu` 为 2 vCPU）；`-4vcpu` 行要求 guest 实际报告 4 个在线
vCPU。它们对比同一个负载在 4 vCPU 配置下的表现，不代表负载本身并行使用 4 核。
启动、关机、准备目录/镜像、挂载和文件内容回读校验不计入。
两版各用自身的默认定时器策略；候选默认开启的单核完全 tickless 和多核空闲 tickless 都纳入门禁，
多核忙时保留 CPU 记账 tick。
每个 cell 用 Flat 采样，10 个统计样本，100 ms 预热和 1 秒目标测量预算；
不丢慢样本。它不是跨机器的排行榜，也不衡量 VM 启动、内存占用或尾延迟。

| 指标 | 一次计时操作 |
| --- | --- |
| `cpu-integer` | 800 万次有数据依赖的 xorshift32；检查最终值 |
| `syscall-getpid` | 131,072 次直接 `SYS_getpid`，每次检查 PID，测进入和返回 guest 内核的成本 |
| `process-fork-wait` | 128 次 fork、子进程退出和 waitpid，逐次核对 PID 和退出码 |
| `sync-futex-roundtrip` | 固定在同一 vCPU 的两个线程交换 4,096 次私有 futex；首次握手、建线程和 join 不计时 |
| `timer-arm-cancel` | 同一单调时钟 timerfd 上 8,192 轮设置与取消；校验返回的旧状态，不测到期精度 |
| `fd-dup-close` | 预置 256 个管道读端副本，32,768 轮关闭并复用中间槽，计时后核对数据 |
| `memory-discard` | 对已写入的 16 MiB 匿名映射分 256 段执行 `MADV_DONTNEED`；计时外读回验零 |
| `ipc-pipe-roundtrip` | 两个进程经两条管道完成 4,096 次单字节请求/应答，每次验证应答；不含 fork、首次握手及 waitpid；4 vCPU 版不约束两个进程的放置 |
| `memory-copy` | 在已触页的两个 16 MiB 缓冲区间复制 16 次；验证目标字节 |
| `memory-map-touch` | 私有匿名映射 32 MiB，并对每个 4 KiB 页首次写一个字节；不含读回校验和解除映射 |
| `disk-write-fsync` | 每次 4 KiB，顺序写 4 MiB 并 `fsync`；回读逐字节校验 |
| `disk-warm-read` | 预热后按顺序 `pread` 完整 4 MiB，每次 4 KiB |
| `disk-shuffled-read` | 相同文件和预热条件下，乱序 `pread` 所有 4 KiB 块 |
| `disk-shuffled-overwrite-fsync` | 乱序 `pwrite` 已有 4 MiB 文件中的所有块，计入末尾一次 `fsync` |
| `tmpfs-write` | 每次 4 KiB，顺序写 4 MiB，不含 `fsync` |
| `tmpfs-read` | 读取刚写入的 4 MiB 文件，每次 4 KiB，校验内容 |
| `tmpfs-shuffled-read` | 在预热的 tmpfs 文件中乱序 `pread` 所有 4 KiB 块 |
| `tmpfs-shuffled-overwrite` | 乱序覆写已有 tmpfs 文件中的所有 4 KiB 块，不含 `fsync` |
| `tmpfs-metadata` | 1,024 轮创建、关闭、重命名、`stat` 和删除；检查最终路径不存在 |
| `tmpfs-dirscan` | 对含 512 个文件的目录执行 16 次完整的打开、遍历、复制名称、关闭；逐轮在计时外校验名称集合 |
| `ipc-wake-cross-vcpu` | 2/4 vCPU；子进程在 `fork` 时继承另一个 vCPU 的掩码，计时前确认两端实际位于不同 vCPU，再经两条管道完成 4,096 次单字节请求/应答。不继承掩码的旧基线可重试放置，仍须实际跨核 |
| `fs-metadata-tree` | 在 `/work` 上创建 32 个目录 × 32 个空文件，逐项 `stat`，再删除并检查不存在 |

定位读写负载都先填满文件并完整读回一次；磁盘文件在预热前另做一次 `fsync`。
乱序负载用相同的固定种子打乱块顺序，每个偏移恰好访问一次，最后检查长度与全部字节。
这些读数是**缓存预热后的文件访问**，不是冷读或物理设备随机 IOPS；磁盘覆写也不是每块一次持久化。
管道往返测的是 IPC 和调度，不是跨核扩展能力或网络延迟。

tmpfs 在 guest 内单独挂载，用 `statfs` 验证 `TMPFS_MAGIC`，不假设 `/tmp` 是 tmpfs。
磁盘项要求证据目录在宿主磁盘上的 ext4、XFS 或 btrfs。四个 `disk-*` 项和
`fs-metadata-tree` 都在 `/work` 测。基线保留独立的 virtio-fs `/work` overlay；候选 Rust
native RNGK 把整棵 rootfs 作为不可变 lower，以独占 upper/work 调用 `stage_rootfs`，从而测
WAL rootfs stage。Linux 固件使用同一 rootfs overlay 配置，但不启用 RNGK WAL。
各 VM 都使用新 stage，不含 review/apply；退出后验证 lower 中的 `/work` 未被修改。
Firecracker 仍使用独占 ext4 镜像、virtio-blk 和 Writeback 模式以传递 flush。各后端的
stage 路径不同，这组门禁用于检查候选变化，不作为等价 stage 实现的基准排名。
这里测的是各自文件路径的读写，不是裸盘带宽或断电持久性。

## 本地三后端分类对照 {#microbench}

工程诊断 B-VM-GUEST-ENG，复用[三后端随机区组](guest-kernels.md)的运行与统计协议。
这里比较同一套制品的三种后端，**不是** PR 的两版 Stage 回归门禁。pVisor 的文件树与
磁盘负载使用普通 virtio-fs，Firecracker 使用 ext4/virtio-blk；既不测 WAL 又不测断电持久性。
启动项测宿主启动 VMM 到观察到首条用户命令标记，不含 daemon 预热。

先按[本地复现](#本地复现)准备 VM API runner、Linux 固件和固定版本的 Firecracker 与 Linux 内核。
任务只构建测量工具和静态探针，不自动下载或替换被测制品。无需准备制品即可列目录。

```bash
mise run microbench -- list
export PVISOR_BENCH_LINUX_FW=/prepared/libkrunfw.so.5
export PVISOR_BENCH_FIRECRACKER=/prepared/firecracker
export PVISOR_BENCH_FC_KERNEL=/prepared/vmlinux
# 可选：PVISOR_BENCH_BINARY 覆盖 target/release/examples/vm_api_case
# 可选：CPU_LIST=2,3,4,5；默认在当前允许的 CPU 中选 4 个不同物理核
mise run microbench                              # all，22 项 × 两档 CPU + 直接启动
mise run microbench -- core                      # 只跑内核机制分片
mise run microbench -- io                        # 只跑文件与存储分片
mise run microbench -- memory                    # 只跑内存子系统
mise run microbench -- sync-futex-roundtrip      # 单一负载的两档 CPU
mise run microbench -- memory-discard-4vcpu --quick
```

| 子系统选择器 | 项目 |
|---|---|
| `cpu` / `syscall` | 整数运算 / getpid |
| `process` / `sync` / `timer` | fork 回收 / 同核 futex / timerfd 设置取消 |
| `ipc` / `smp` | 普通管道 / 强制跨核管道（2、4 vCPU） |
| `memory` | 拷贝、首次触页、匿名页丢弃 |
| `vfs` | FD 复用、文件树、tmpfs 元数据及目录遍历 |
| `storage` / `tmpfs` | 磁盘文件 / 内存文件数据路径 |
| `startup` | 4 vCPU 直接启动 |

`core` 和 `io` 沿用 CI 的调度分片；例如 `vfs` 下的 FD 复用属于 `core`，文件树属于 `io`。
完整模式每项先预热一组，再执行 30 个三后端平衡随机区组。`--quick` 只跑 6 个正式区组，
不计算区间，也不做回归判定。每台 VM 均执行正确性检查。任何一项失败即停止，不生成完整报告。

每次在 `benchmark/vm/.data/micro.*/result/` 生成 `report.md` 总表、按子系统命名的
Markdown 分表、`summary.json`、`manifest.json` 和逐次原始证据。表中两列比值取各臂
中位数之比；最后一列是同一区组内 RNGK 减 Firecracker 的配对差中位数及符号区间，
区间跨零时不要仅凭比值下结论。每项区间未做多重比较校正。

## 本地复现

需要可读写的 `/dev/kvm`、`e2fsprogs`、支持静态链接的 C 编译器和两套被测制品。
在**各自版本**的 checkout 里分别准备 Linux 固件和 Rust kernel。构建宿主 GNU 目标的
VM API 运行器时保留各自 checkout 中的 `vm_api_case`：基线适配器挂载原 `/work` overlay，
候选适配器通过 `stage_rootfs` 选择 WAL rootfs stage。两个版本使用相同的
`--stage-workspace` 命令行和 workload；比较工具不会读取旧的直通 `vm_guest` 基线。

```sh
mise run fw -- build --target x86_64-unknown-linux-musl  # 记下输出的 Linux 固件文件路径
native="$(mise run kernel -- build --prepare-toolchain)"
PVISOR_BUILD_NATIVE_KERNEL_BUNDLE="$native" mise exec -- \
  cargo build --release --locked -p pvisor-vm --example vm_api_case
```

从候选 checkout 运行下列 Bash 命令。`BASE_VM`、`BASE_FW`、`CANDIDATE_VM`、
`CANDIDATE_FW` 分别指向两版的 `target/release/examples/vm_api_case` 与对应 Linux 固件。
Firecracker 和 ELF Linux 内核需预先准备；CI 固定 v1.13.1 x86_64 和上游 CI
内核 6.1.141，下载地址及 SHA-256 见 [workflow](../../.github/workflows/pvisor-benchmark.yml)。

```bash
set -euo pipefail
mkdir -p benchmark/vm/.data
batch="$(mktemp -d "$PWD/benchmark/vm/.data/gate.XXXXXX")"
export PVISOR_BENCH_GUEST="$batch/probe"
cc -O2 -static -pthread -Wall -Wextra -Werror benchmark/vm/probe.c -o "$PVISOR_BENCH_GUEST"
export PVISOR_BENCH_FIRECRACKER=/prepared/firecracker
export PVISOR_BENCH_FC_KERNEL=/prepared/vmlinux-6.1.141

measure() {
  PVISOR_BENCH_LINUX_FW="$3" mise run benchmark -- vm/guest --binary "$2" \
    --output "$batch/$1" --criterion-output "$batch/criterion" -- --save-baseline "$1"
}
measure main "$BASE_VM" "$BASE_FW"
measure candidate "$CANDIDATE_VM" "$CANDIDATE_FW"
mise run benchmark-compare -- "$batch/criterion" --suite vm-guest --output "$batch/comparison"
```

默认运行完整矩阵。只跑单片时，在测量、比较和复核前统一设置
`export PVISOR_BENCH_GUEST_TIER=core` 或 `io`。每片使用独立新目录。
共享同一候选 harness、探针、Firecracker 和对照内核；每对版本使用新批次，避免读取上次残留结果。
不要沿用未测 4 vCPU 的基线：用新探针和矩阵对目标提交重新测量，否则比较会失败。
不要在测量机上同时构建或执行另一个 benchmark。顺序 cohort 中的百分比仅用于门禁，
不能当作随机配对的因果结论。失败后保留证据，不反复执行择优。

CI 仅在原 runner 上对未通过的 pVisor 项执行复核。`vm/guest --diagnose "$batch"` 校验探针、两版
VMM 和固件哈希，在新 VM 中交替执行 16 对试次；先后顺序在每四对内平衡。
`PVISOR_BENCH_REVISION_BUILDS` 指向 CI 下载的两个 `benchmark-build-*` 目录，
其他输入路径与测量相同。未通过项的配对变化下四分位不超过阈值时门禁通过，否则失败；
`comparison.sequential.json` 保留原始顺序结果，`paired-diagnostic/` 保存全部原始试次。
若单 vCPU Rust native 热读或乱序读触发复核，`paired-read-handoff/` 另保存同一
runner 上两版在 `auto`、`1` 和 `0` 下的各 16 对试次；每组随机交替模式，
并用独立 VM 记录交接协商、
命中、未命中和内联次数。该诊断不参与门禁判定。
交接诊断仍测普通直通根：它是传输对照，不解释 Stage 负载的变化。

**同一候选的 handoff 对照。** 在上述批次首次执行 `--diagnose` 前另设：

```sh
export PVISOR_BENCH_HANDOFF_PROBE="$batch/handoff-probe"
cc -O2 -static -Wall -Wextra -Werror benchmark/vm/handoff_probe.c -o "$PVISOR_BENCH_HANDOFF_PROBE"
```

仅在单 vCPU RNGK 热读或乱序读触发复核时，诊断在同一候选上随机交替显式 `0`、`1`、`auto`，每项 15 组，分别测原始四个
共享磁盘负载和 256 次热 `pread`（连续／每次先等待 1 ms）。guest 读计时不含等待；
VMM 用户态与内核态 CPU 时间包含 VM 启停及校验，不能解释为单个请求的 CPU 成本。
每项另用非计时 VM 核验协商并记录全程路径计数。`handoff/summary.md` 在 CI
作业摘要展示，原始样本随制品保留；`off/fallback` 不是成功测到开启后的性能。
