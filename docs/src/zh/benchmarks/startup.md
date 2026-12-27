# pVisor 启动一台虚拟机要多久？

## Motivation {#motivation}

`pvisor run` 为每个任务启动一台有独立内核的 VM，首条输出的等待时间接近 `docker run`。对 Agent 来说，验证一段脚本可能比启动环境还快。启动越快，就越适合为每个短任务单独创建环境，用完即销毁。

用本地 Alpine 镜像启动，首条输出的中位等待时间约为十分之一秒：Docker 94 ms，pVisor 默认 Linux 固件 124 ms，实验性 Rust native guest kernel（RNGK）88 ms。

## 实验设计 {#interpretation}

从启动进程到收到第一行正确的 Shell 输出，这段时间记为就绪延迟（Ready）。它反映新环境多快能执行命令。Ready 越短，Agent 越早拿到结果。

### 从命令行启动 {#direct-launch-design}

在同一台 Linux/KVM 主机上，Docker 和两种 pVisor VM 用同一份本地 Alpine 3.20 镜像执行 `run --rm`，打印固定文本。每次都创建新实例，不预留 VM。Docker 限制为 2 CPU、128 MiB，禁用额外 swap；pVisor 配置 2 vCPU、128 MiB 内存。

预热一轮后测 30 轮，每轮随机安排三种配置的启动顺序。逐次检查输出、退出状态和实例清理结果，保留所有慢样本。

### 原生进程与参考 VM {#vm-design}

Native 直接启动宿主 Shell。Firecracker 和 QEMU 各启动一台 2 vCPU、128 MiB 的 VM，使用相同的 Fedora 内核和最小根盘。这些配置独立测量，各预热三次、采集 60 个 Criterion 统计样本，仅供比较量级。

## 实验数据和分析 {#results}

### 各执行方式的启动延迟 {#ready}

| 执行方式 | Ready 中位数（ms） | N |
| --- | ---: | ---: |
| Native | 0.86 | 60 |
| **pVisor VM · RNGK** | **87.77** | 30 |
| Docker | 94.15 | 30 |
| **pVisor VM · Linux FW** | **124.33** | 30 |
| Firecracker | 275.95 | 60 |
| QEMU microvm | 295.30 | 60 |
| QEMU Q35 | 640.72 | 60 |

同轮比较，pVisor 默认 Linux 固件比 Docker 多等约 30 ms。RNGK 与 Docker 的差异没有达到统计显著性。RNGK 最慢一次用了 1.28 秒，详见[启动时间分布](../lab-notes/vm-startup-performance-analysis.md#run-limited)。

### 来源与复现 {#run}

[同镜像试测记录](../lab-notes/vm-startup-performance-analysis.md#run-limited) · [参考 VM 实测记录](../lab-notes/vm-startup-performance-analysis.md#reference-vms) · [复现手册](https://github.com/DeepLinkNext/pVisor/blob/main/benchmark/startup/README.md#prepared-environment-measurements)
