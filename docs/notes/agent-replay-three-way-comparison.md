# pVisor Agent Replay 三路对比测试报告

本报告基于 DeepSWE benchmark（`deep-swe-1-1`）的 Original-113 trace 组，在相同资源、镜像、命令、超时和环境条件下，比较 Docker、pVisor Linux firmware guest 与 pVisor Rust native guest（RNGK）的功能一致性和执行性能。每个后端完整执行 113 条轨迹、16,697 个命令。

## 综合结果

括号内为相对 Docker 的倍数：大于 1 表示更慢，小于 1 表示更快。Docker 列为基准总计。

| 指标 | Docker | pVisor Linux | pVisor RNGK |
|---|---:|---:|---:|
| 有效完成轨迹（共 113 条） | 113 | 113 | 113 |
| 最终补丁与 Docker 一致（共 113 条） | 113 | 113 | 113 |
| 每步状态一致（vs Docker） | 16,697/16,697（100%） | 16,689/16,697（99.95%） | 16,694/16,697（99.98%） |
| 测试摘要一致（vs Docker） | 1,602/1,602（100%） | 1,557/1,602（97.19%） | 1,586/1,602（99.00%） |
| 超时步数 | 5 | 5 | 4 |
| 步 guest 总耗时（s） | 38,893.7 | 59,358.4（1.53×） | **38,103.6（0.98×）** |
| 非超时步总耗时（s） | 35,893.7 | 56,358.3（1.57×） | **35,703.5（0.99×）** |
| 步 guest 中位耗时（s） | 0.033 | 0.066（2.02×） | **0.016（0.49×）** |
| 步 guest p95（s） | 11.00 | 20.06（1.82×） | 11.48（1.04×） |
| 步 guest p99（s） | 28.76 | 34.31（1.19×） | 29.02（1.01×） |
| 单轨迹 total_s 中位（s） | 222.8 | 342.3（1.54×） | 201.5（0.90×） |
| 阶段墙钟（113 条轨迹） | 56m05s | 1h38m01s（1.75×） | 53m41s（0.96×） |

三个阶段的墙钟合计为 3h27m47s。测试摘要的分母 1,602 是任一后端识别出测试摘要的步骤数；三端同时严格一致为 1,551/1,602（96.82%）。严格 `aligned`（补丁一致且无状态/测试摘要差异）为 91/113，`joint`（`aligned` 且有测试摘要）为 62/113。

总体来看，pVisor RNGK 的步总耗时与 Docker 基本持平（0.98×，非超时 0.99×），单步中位耗时约为 Docker 的一半，p95/p99 接近 Docker；相对 pVisor Linux，RNGK 的步总耗时约为其 0.64×，112/113 条轨迹更快。Linux firmware 整体慢于 Docker（步总耗时 1.53×，中位 2.02×）。

## 测试配置

### 被测后端

| 后端 | 实现 | Guest 内核 |
|---|---|---:|
| Docker | Docker 29.9.3（容器共享宿主机内核） | 6.8.0-49-generic |
| pVisor Linux | pVisor VM + Linux firmware guest | 6.12.109 |
| pVisor RNGK | pVisor VM + Rust native guest kernel | 5.13.0 |

### 构建指纹

| 对象 | SHA-256 |
|---|---|
| `pvisor` 可执行文件 | `c2c434f58d7290218d52e11fb92e412ffee58ea2d1a7907b0a11cf89ba412abb` |
| 内嵌 RNGK kernel `kernel.bin` | `42bffccb6f35d2908e6a201ed4ca191b1be74c548977a6f5711749277dd4325b` |
| 内嵌 Linux firmware kernel `kernel.bin` | `1a865f0409c1f9de6d6b61631c018e478ecc004b5347d7f3262908868d81ae24` |

测试结果与上述构建对应。后续如果源码或内核发生变化，需要记录新的构建指纹并重新生成三端结果，不能直接与本报告混用。

### 测试环境和资源

- 独占的 x86_64 KVM 测试机，Linux 6.8.0-49-generic，255 逻辑 CPU，约 503 GiB 内存，`/dev/shm` 为 252 GiB tmpfs。
- 每个实例限制为 4 vCPU / 8 GiB RAM，同时运行 24 条 trace。
- 单步超时为 600s。
- 三端使用相同的 Image Pack 和镜像 digest；镜像及运行目录位于宿主机 tmpfs，并在测试开始前完成预热，执行过程不冷拉镜像。
- 测试为离线回放（`--network none`），不包含模型推理，只执行 trace 中的命令并检查输出、测试摘要和最终 Git 补丁。

## 测试方法

### 数据与执行

- Benchmark：DeepSWE（dataset：`deep-swe-1-1`）
- Trace 组：Original-113（113 条轨迹，16,697 条命令/后端）
- Image Pack manifest SHA-256：`3d0b9c817e5fc6aabf9cd53a7bc0c100f3295d0e76580b7cd3cdccff7f2ee0b2`
- 每条轨迹对应一个独立的 Docker 容器或 pVisor VM，整条轨迹的所有步骤在同一个实例中串行执行，步骤之间不重建实例。
- 每个步骤以 root 身份在实例内通过 `/bin/sh -c` 执行，工作目录由 trace 决定，测试中无网络。单步超时后终止该步骤的进程组及其后代。
- 保存每一步的 stdout/stderr 和 SHA-256，并校验命令 SHA、receipt 和输出长度；最终通过临时 Git index 计算整条轨迹的 patch SHA。
- 环境变量由 trace 定义并原样注入三个后端，命令本身不做修改。
- 执行采用整臂分阶段方式：先跑完全部 Docker，再跑完全部 Linux，最后跑完全部 RNGK。同一阶段内 24 条轨迹并发执行。

### 后端差异

除以下项目外，三端配置保持一致：

- Docker 使用隔离的 Docker daemon/containerd，共享宿主机内核。
- pVisor Linux 使用 `PVISOR_GUEST_KERNEL=linux`。
- pVisor RNGK 使用 `PVISOR_GUEST_KERNEL=rust-native`，并启用 `PVISOR_REQUIRE_ROOT_WAL=1`、`PVISOR_WAL_SYNC=tree`。
- 测试未启用 `PVISOR_FS_PROFILE`、`RUST_LOG`、`PVISOR_VM_FS_DELTA_PERCENT` 等额外开关，也没有单独对某个后端设置 CPU 绑核或缓存参数。

### 复现步骤

准备 DeepSWE Original-113 的 trace pack 和对应 inputs，将全部镜像预热到 Docker 与 pVisor 的 tmpfs 镜像存储，然后对三个后端依次执行：

```bash
export RUN_ROOT=/path/to/fresh-run
export PACK=/path/to/pack
export INPUTS=/path/to/inputs
export PVISOR_BIN_DIR=/path/to/dir-containing-pvisor
export IMAGE_STORE=/path/to/tmpfs-image-store
export TMP_ROOT=/path/to/tmpfs-runtime

for arm in docker linux rngk; do
  DOCKER_HOST=unix:///path/to/isolated-docker.sock \
  TMPDIR="$TMP_ROOT" \
  python3 -Bu replay113_phase_v3.py \
    --pack "$PACK" --inputs "$INPUTS" \
    --bin "$PVISOR_BIN_DIR" \
    --out "$RUN_ROOT/phases/$arm" \
    --arm "$arm" --slots 1-113 \
    --jobs 24 --preload-workers 16 \
    --cpus 4 --memory 8g \
    --image-store "$IMAGE_STORE" --tmp-root "$TMP_ROOT"
done
```

脚本文件名中的 `v3` 是历史命名，与测试版本无关。每个后端的输出写入独立目录，三个阶段依次运行；如果某个后端执行失败或出现缺失步骤，需要重新完整跑三个后端，不混用部分结果。合并后检查 113 条轨迹均完成且已清理、每后端 16,697 步、三端最终补丁一致，再统计状态、测试摘要、超时和耗时指标。

## 结果分析

### 性能

三个后端的单轨迹 `total_s` 中位分别为：Docker 222.8s、Linux 342.3s、RNGK 201.5s；113 条轨迹的阶段墙钟分别为 56m05s、1h38m01s、53m41s，总计 3h27m47s。墙钟主要由最长的几条轨迹决定，单步和单轨迹分布更能反映常规命令开销。

- RNGK vs Docker：步总耗时 38,103.6s vs 38,893.7s（0.98×），非超时总耗时 35,703.5s vs 35,893.7s（0.99×），步中位 0.016s vs 0.033s（0.49×），逐轨迹总耗时中位比 1.001×；RNGK 总耗时低于 Docker 的轨迹为 53/113。p95 为 11.48s vs 11.00s（1.04×），p99 为 29.02s vs 28.76s（1.01×）。
- RNGK vs Linux：步总耗时 38,103.6s vs 59,358.4s（0.64×），步中位 0.016s vs 0.066s（0.24×），逐轨迹总耗时中位比 0.599×，112/113 条轨迹 RNGK 更快。
- Linux vs Docker：步总耗时 59,358.4s vs 38,893.7s（1.53×），非超时总耗时 56,358.3s vs 35,893.7s（1.57×），步中位 0.066s vs 0.033s（2.02×），p95 20.06s vs 11.00s（1.82×）。

主要长尾轨迹如下（单位：秒）：

| 轨迹 | 任务 | Docker | Linux | RNGK |
|---|---|---:|---:|---:|
| O085 | `quill-shared-toolbar-focus` | 273.7 | 4,552.2 | 343.1 |
| O059 | `happy-dom-abort-pending-body-reads` | 723.7 | 946.6 | 748.7 |
| O111 | `yaegi-go-embed-directives` | 610.4 | 1,241.7 | 765.5 |
| O106 | `valibot-recursive-schema-composition` | 366.0 | 574.4 | 371.8 |
| O077 | `pebble-durability-wait-apis` | 2,545.8 | 2,890.3 | 2,552.5 |
| O086 | `scc-bounded-memory-spilling` | 142.4 | 241.9 | 330.6 |

O085 是 RNGK 相对 Docker 的主要差距来源：该轨迹的 6 个完整 Vitest/Chromium 步骤中，Docker 约 7.8–9.3s/步，RNGK 约 13.1–14.2s/步，Linux 约 500–521s/步；O085 总耗时 RNGK 为 343.1s，是 Docker 的 1.25×、Linux 的 0.08×。O077 是最长的单条轨迹，决定了阶段墙钟的尾部。

### 功能一致性

三端均有效完成 113/113 条轨迹，最终 Git patch 完全一致 113/113；没有 trace 报错、缺失步骤或未清理实例。

超时情况：

- 三端共同超时 4 步：`O003#87`、`O044#167`、`O091#54`、`O096#30`。
- `O100#34` 在 Docker 和 Linux 上 600s 超时，RNGK 正常完成。
- 超时步数：Docker 5、Linux 5、RNGK 4，均未改变最终补丁。

每步 `(rc, timeout)` 与 Docker 不一致的共 9 步：

- `O045#154`：Linux 返回 1，Docker/RNGK 为 0。
- `O052#88`：命令在 `sleep 5` 后检查后台 `go vet` 日志，Docker 完成而 Linux/RNGK 未完成。
- `O062#175`：日志文件存在性差异，Linux 返回 1，Docker/RNGK 为 0。
- `O067#88`、`O069#106`：Linux 日志文件存在性差异。
- `O079#185`：命令在 `sleep 25` 后检查后台 `go build` 产物，Linux/RNGK 未命中产物，Docker 命中。
- `O079#187`、`O079#188`：Linux 日志文件存在性差异。
- `O100#34`：Docker/Linux 超时，RNGK 正常完成。

这些差异来自 trace 中日志文件是否生成、后台构建完成时间等异步行为，不改变最终补丁；其中带固定 `sleep` 的命令本身存在时序竞争，后续复测时差异步可能变化。

测试摘要提取与 Docker 不一致的共 51 步，主要来自 Go test/Vitest 失败计数、并发输出顺序和日志 grep 结果；涉及 O013、O038、O040、O077、O086、O041、O069、O056 等轨迹。只按时间/日期/耗时归一化后，输出一致率为 Linux 15,003/16,697（89.85%）、RNGK 15,097/16,697（90.42%）。

## 结论

- 功能方面，三端 113 条轨迹全部完成且最终补丁一致，状态一致率 99.95% 以上；剩余状态与测试摘要差异主要来自日志和异步进程，不是最终结果差异。
- 性能方面，pVisor RNGK 的步总耗时与 Docker 持平略快（0.98×），中位命令耗时约为 Docker 的一半，p95/p99 接近；相对 pVisor Linux 全面更快（0.64×，112/113 条更快）。
- Linux firmware 整体仍慢于 Docker（1.53×）和 RNGK；O085 多进程 Chromium/Vitest 是 RNGK 与 Docker 的主要剩余差距（1.25×），也是 Linux 的长尾瓶颈。
- 本报告数据对应上述构建指纹和测试配置；如果并发、每实例 CPU/内存、超时、数据集、开关或构建发生变化，需要重新执行三端全量测试后再比较。
