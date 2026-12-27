# 按需加载加速容器启动

## Motivation {#motivation}

当本地没有镜像时，按需加载可以让 Agent 更早拿到第一条命令的结果。比如，在 Python 镜像里用 Shell 查看系统版本，完整拉取会把用不到的 Python 解释器和标准库也下载下来。pVisor 先获取 [Image Pack](../reference/shared-image-cache.md#publish-a-local-image) 的元数据，等程序读到文件时，再下载对应的压缩数据块。

在同一份 Python 镜像里运行 Shell 命令，Docker 从开始拉取到返回首条输出用了 1.44 秒，传输了 41.31 MiB。pVisor 按需加载时，默认 Linux 固件用了 253 ms，传输了 1.26 MiB；RNGK 用了 171 ms，传输了 1.33 MiB。

## 实验设计 {#interpretation}

从空缓存开始，把拉取镜像和执行命令到首条正确输出的时间相加，记为首次启动时间。它衡量新机器拿到任务后，多久能返回第一个结果。启动时间越短，Agent 等待环境就绪的时间越少。

### 实验环境 {#environment}

测试主机为 Ryzen 7 9700X，运行 Fedora Linux/KVM。Docker 29.10.2 和 pVisor 0.4.0 从本机 HTTPS 服务读取同源镜像，不限速。Docker 限制为 2 CPU、512 MiB，禁用额外 swap。每台 pVisor VM 配置 2 vCPU、512 MiB，分别使用 Linux 固件和实验性 Rust 内核（RNGK）。

Docker 完整拉取 OCI 镜像，pVisor 从已发布的 Image Pack V1 按需加载。RNGK 的目录索引在发布时生成，首次启动时下载。每次都用 `run --rm` 创建新实例，先从空缓存启动，再复用本地缓存运行一次。每项任务预热 3 轮，随机交替测 30 轮。

### 测试任务 {#workloads}

先在 Alpine 3.20 和 Python 3.12 slim 镜像中运行同一条 Shell 命令，读取系统版本。再用同一份 Python 镜像启动解释器，解析 JSON 并校验 SQLite 查询结果。这样，首次读取依赖的等待也计入启动时间。

## 实验数据和分析 {#results}

### 首次启动要等多久？ {#application-comparison}

从空缓存到首条正确输出，单位为毫秒，每项取 30 轮的中位数。Image Pack 在测试前发布。

| 执行方式 | Alpine 跑 Shell | Python 镜像跑 Shell | Python 镜像跑 SQLite 查询 |
| --- | ---: | ---: | ---: |
| Docker 完整拉取 | 238 | 1437 | 1474 |
| pVisor Linux 按需加载 | 190 | 253 | 519 |
| pVisor RNGK 按需加载 | 133 | 171 | 377 |

同样是跑 Shell，从 Alpine 换到更大的 Python 镜像，Docker 的启动时间增加了约 1.2 秒，pVisor Linux 增加了 63 ms，RNGK 增加了 38 ms。

### 启动过程中下载了多少？ {#transfer}

从拉取镜像到首次运行正常退出，统计 HTTPS 响应正文，包括目录索引等元数据。单位为 MiB，每项取 30 轮的中位数。

| 任务 | Docker 完整拉取 | pVisor Linux 按需加载 | pVisor RNGK 按需加载 |
| --- | ---: | ---: | ---: |
| Alpine 跑 Shell | 3.46 | 0.91 | 0.92 |
| Python 镜像跑 Shell | 41.31 | 1.26 | 1.33 |
| Python 镜像跑 SQLite 查询 | 41.31 | 4.77 | 4.84 |

Docker 执行两条命令都要下载 41.31 MiB。按需加载时，只有执行 SQLite 查询才需要读取 Python 解释器和依赖库，两种内核都多下载了约 3.5 MiB。

### 再次运行同一条命令 {#local-access}

复用缓存后，所有任务都没有再次下载镜像内容。此时执行 Python 查询，Docker 最快：新实例的启动中位数为 132 ms，pVisor Linux 为 333 ms，RNGK 为 190 ms。

### 来源与复现 {#preparation}

[完整实验数据](../assets/benchmarks/image-pack.provenance.json) · [实验手册](https://github.com/DeepLinkNext/pVisor/blob/main/benchmark/storage/image-pack.md) · [镜像已在本地时的启动延迟](startup.md) · [V2 历史数据](../lab-notes/lazy-image-v2-results.md)
