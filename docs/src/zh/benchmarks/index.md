---
description: pVisor 与 Docker、Firecracker、QEMU、Podman 的启动、审查、文件系统、网络与容量实测结果及其测试条件。
---

# pVisor 适合哪些场景？

## Motivation {#motivation}

在新云节点上运行短任务，如果工具只读取部分镜像，适合评估按需加载。已有缓存时，分开比较 VM 启动和工具执行时间。并行运行 Agent 时，同时测量内存占用和完成的任务数。如果任务还要修改项目，把审查和写回也计入总成本。

从空缓存到 Python 镜像中的 Shell 首次输出，pVisor Linux 按需加载预发布的 Image Pack 用时 253 ms，Docker 完整拉取用时 1,437 ms。另一组本地 Alpine 试测中，pVisor Linux 和 Docker 的首次输出中位数分别为 124 ms 和 94 ms。

<!-- measurement-status:start -->

文件系统覆盖九配置、19 项分层负载，每个单元三个独立环境、每环境三轮；计数见[文件系统](filesystem.md)。[惰性加载](lazy-image-startup.md)对比 Docker 完整拉取与两种 pVisor 内核按需读取 Image Pack 的启动时间和传输量。

<!-- measurement-status:end -->

## 实验设计 {#interpretation}

测量产出一个通过校验结果所需的启动、工具执行、合入和资源占用，作为该结果的成本。这个成本决定哪种执行模式适合一个负载；同样结果下成本越低，该负载运行得越便宜。

比较 pVisor VM 的两种内核时，固定负载和资源配置，分别列出默认 Linux 固件与实验性 Rust native guest kernel（RNGK）的结果。[启动延迟](startup.md)用同一份本地镜像对照 Docker、Linux 固件和 RNGK，预热一轮后测 30 轮。原生进程和参考 VM 分开测量，各预热三次、采集 60 个样本。

修复任务每后端 60 个样本、3 次预热；文件系统为九配置、19 项负载，每个单元三个独立环境、每环境三轮；审查流程 30 个样本、3 次预热；网络为 30 个独立批次，小请求取 256 次请求的中位数；容量在共同两核、2 GiB、零 swap 预算下每并发度跑五轮。镜像加载每项负载测 30 轮，每轮先从空缓存启动，再复用缓存启动新实例。CPU、预算和缓存状态按主题记录，不能把不同主题拼成同配置排名。

有效计时都通过正确性校验；失败和未执行的样本单独列出，不按速度剔除。批次不合并。P95 仅作观察参考，少于 30 个样本不展示；不展示公开 P99；分离簇按比例和各簇中位数报告。

### 隔离与资源口径 {#reference-resources}

Image Pack 实验的对照使用独立的 rootless Docker 和 overlay2。Firecracker 与 QEMU 使用私有 ext4，pVisor VM 使用 virtio-fs 且内核不同：这些是完整配置的成本，不是纯 VMM 或安全排名。工程 A/B 留在实验记录，完整数据留在本地批次。

## 实验数据和分析 {#results}

分层文件系统使用 2026-10-25 的复测数据，基于 main `92a4ce4e`；其他主题保留各页注明的批次与范围。各实验分别统计，不拼接样本；文件系统 N=3 为探索性对照，不提供可靠尾延迟。

| 问题 | 实测水位（采样口径见各专题） |
|---|---|
| [启动延迟](startup.md) | 本地 Alpine 镜像试测，首条输出中位数：pVisor RNGK 88 ms，Docker 94 ms，pVisor Linux 固件 124 ms |
| [Repair completion](agent-tasks.md) | staged 0.64 s; Docker 0.81 s; VM 3.25 s; QEMU microvm 1.40 s |
| [分层文件系统任务](filesystem.md#complete-task) | 2026-10-25，N=3，三轮发布：pVisor VM 11.675 s; pVisor VM + writeback 6.171 s; Docker 1.637 s; Firecracker (stock kernel) 5.074 s; QEMU q35 3.170 s; QEMU microvm 3.433 s |
| [Review workflow](supervision-cost.md) | 10,000 files: stage 141 ms; Git 248 ms; reflink 343 ms |
| [网络](network.md) | 八线程小请求：原生 0.69 ms；host proxy 10.09 ms；VM 2.10 ms |
| [活跃容量](density.md) | 2 GiB：stage/Podman 32 路、VM 16 路通过全部五轮 |
| [惰性加载](lazy-image-startup.md) | Python 镜像跑 Shell，首次启动中位数：Docker 完整拉取 1437 ms，pVisor Linux 按需加载 253 ms，RNGK 按需加载 171 ms |

重复运行相似负载时，先比较[页共享与读回耗时](vm-memory/index.md)，再估算活跃任务容量。大项目里只改少量文件时，另行比较[暂存与 Git 工作树](supervision-cost.md)。

网络为 510 个有效批次；容量扫描保留全部 320 个批次，包括 57 个失败。两个实验分别统计，不能合并成一种容量或速度排名。daemon 吞吐、密度与历史成本均未测。

内存压缩带来的净物理内存与有效任务密度、裁剪内核收益、完整 Ubuntu 和 macOS 对照尚未在当前制品上验证；没有相应优势结论。云端、gVisor/Kata 和完整 RL 吞吐没有同条件排名。合入、网络、隔离和回放的专题需按各自证据范围判断，不能由这里的短任务推导。

[端到端任务](agent-tasks.md)结合工具等待、工作区生命周期与 CLI 兼容性分析 Agent 沙箱、容器、VM 和云端的取舍。[强化学习训练](compare-rl-infra.md)把工具成本、活跃容量与历史前缀准备映射到 rollout；完整训练吞吐与 reward 未测。

### 已准备环境 {#reference-env}

启动、文件系统与任务对照共用同一套已准备工具环境，每张表都按摘要固定其制品。表格描述的是当轮固定的制品，不代表第三方当前发布版。

### 完整发行版 {#full-ubuntu}

Ubuntu 使用发行版内核、initrd、systemd 和私有磁盘；pVisor 复用已准备工具目录。该对照回答部署等待，不隔离纯 VMM 成本。

### QEMU 完整发行版 {#full-ubuntu-qemu}

q35 和 microvm 使用同一 Ubuntu 模板；样本和百分位数与其他批次分开。

### 任务与资源 {#product-v1}

合入、网络、隔离与回放使用各自的任务集和批次，都不继承上表的数字。

### 工程实验与数据保留 {#evidence-format}

工程 A/B、带计数器的 profile 和诊断探针保存在[技术分析](../lab-notes/filesystem-performance-analysis.md)，不作为跨产品主表。

Markdown 保留面向用户的表格，仅为必要的用户统计提供共享 CSV 下载；正文已有的静态表、逐轮逐环境记录以及历史和工程中间表不默认另行导出。完整 CSV/JSON、原始报告、逐次样本、日志、制品清单和冻结 harness 保存在对应本地批次或 `benchmark/.data/docs-assets-prune-20261018/` 文档数据归档，不发布到站点。动态 JSON 只保留构建所需的展示表，公开工程图使用 SVG。复现与来源保留规则见[运行手册](https://github.com/DeepLinkNext/pVisor/blob/555e750105e8072e0b85030dfb36226c66dae206/benchmark/pvisor/README.md)。

### 新框架的复测覆盖 {#measurement-coverage}

下表区分新测量与历史证据。仅当指标、输入、配置和正确性门禁一致时才更新相应数据；Ready、完整退出、工具内部计时、内存与正确性互不替代。未准备的实验不会产生新数字，历史结论只适用于原批次。

|  | 数据状态 | 实测范围 |
| --- | --- | --- |
| [agent-tasks](agent-tasks.md) | 历史数据 | 保留原始指标与来源；暂无匹配的新测量 |
| [compare-rl-infra](compare-rl-infra.md) | 历史数据 | 保留原始指标与来源；暂无匹配的新测量 |
| [density](density.md) | 历史数据 | 保留原始指标与来源；暂无匹配的新测量 |
| [filesystem](filesystem.md) | 部分复测 | 九种配置（含Docker、Firecracker、QEMU q35/microvm）；12项机制、4项资源边界、3项完整任务；Ready与退出分开，N3新环境、内部三轮 |
| 总览 | 历史数据 | 保留原始指标与来源；暂无匹配的新测量 |
| [isolation-tests](isolation-tests.md) | 历史数据 | 保留原始指标与来源；暂无匹配的新测量 |
| [lazy-image-startup](lazy-image-startup.md) | 部分复测 | Image Pack V1 与完整 OCI 拉取：两种镜像、三项任务，冷、热各 30 轮 |
| [network](network.md) | 历史数据 | 保留原始指标与来源；暂无匹配的新测量 |
| [replay-fidelity](replay-fidelity.md) | 部分复测 | 固定 task 0 的完整 CLI 时间；20 任务历史分布另列 |
| [startup](startup.md) | 部分复测 | 新实例首条输出；同镜像 Docker 与 pVisor VM 对照为探索性试测 |
| [supervision-cost](supervision-cost.md) | 历史数据 | 保留原始指标与来源；暂无匹配的新测量 |
| [vm-memory](vm-memory/index.md) | 部分复测 | 四实例共享池：三种工作集，空闲 10 秒、读回与私有写入，每项一次 |

文件系统覆盖对应九配置、19项负载的N3协议，四个资源单元不完整；历史 N5/N30 数据不填补新协议的缺失。

### 来源与复现 {#run}

[九配置分层统计](../assets/benchmarks/data/filesystem/layered-references/filesystem-layered-references-levels.csv) · [Ready](../assets/benchmarks/data/filesystem/layered-references/filesystem-layered-references-ready.csv) · [来源摘要](../assets/benchmarks/filesystem-layered-references/provenance.json)

其他主题的完整 CSV/JSON 和原始记录保存在对应本地批次或文档数据归档。

[Reproduction manual](https://github.com/DeepLinkNext/pVisor/blob/555e750105e8072e0b85030dfb36226c66dae206/benchmark/pvisor/README.md)

> 历史批次按各自固定的源码、制品与计时口径解释；当前活动实验和准备状态见 [benchmark 注册表](https://github.com/DeepLinkNext/pVisor/blob/main/benchmark/registry.csv)。
