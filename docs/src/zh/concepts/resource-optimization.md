# 镜像与内存优化

先确定隔离要求和文件语义，再比较相同宿主资源预算下正确完成的任务数。分别记录失败和结果未知的尝试。对于编程任务，除了启动耗时，还要计入最终项目的复测时间。

| 观察到的现象 | 可以尝试 | 同时检查 |
| --- | --- | --- |
| 一条短命令要等待大型镜像下载 | 用 `pvisor image pull --from` 导入[已发布的 Image Pack](../reference/shared-image-cache.md#publish-a-local-image)。 | 完整扫描仍要读取整个镜像。对比[冷启动和缓存命中](../benchmarks/lazy-image-startup.md)。 |
| 多台 VM 加载相同的库 | 在受支持的宿主上用 `pvisor run -M` 开启共享池。 | 写入会分离共享页。对比[整组 PSS 和读回耗时](../benchmarks/vm-memory/index.md)，评估跨负载共享风险。 |
| VM 等待模型返回下一步指令 | 在受支持的配置上尝试[卸载空闲内存](lifecycle.md)。 | 测量恢复到能继续工作的时间。 |
| 多个分支读取同一份源码 | 比较[工作区检查点](resource-reuse.md)与每次新建工作区。 | 计入创建、[文件访问](../benchmarks/filesystem.md)、审查和清理的时间。共享的基础文件必须保持可用。 |

对单台 VM，尝试[实验性 vCPU 卸载](../design/experimental/vcpu-idle-offload/index.md)前，先同时测量空闲 CPU 占用和恢复时间。对整个节点，在实际负载下[统计完成的任务数](../benchmarks/density.md)。仅凭内存能容纳的空闲 VM 数量无法推算这个结果。

## Host 管理内容，guest 执行任务 {#resource-layers}

Host 负责镜像获取、校验与缓存，通过文件接口响应 guest 的读取；Host 侧的 Runtime 与存储组件在支持的配置下管理 RAM 基底、共享页和压缩内容。guest 保留任务执行所需的内核、工具进程与私有状态。

这种分工让多个执行环境共用 Host 的内容服务，各自的文件与内存修改仍保持独立，见[共享工作集与按需加载](../design/daemon/shared-working-set.md)。

## 按需加载、共享与压缩 {#resource-mechanisms}

三种机制分别处理未访问的内容、重复的内容和需要保留的冷内容：

| 机制 | 如何减少开销 | 对 Agent 执行的作用 |
| --- | --- | --- |
| **按需加载** | 访问时再读取或解码镜像内容、[检查点 RAM](resource-reuse.md#execution-checkpoints)，减少提前准备的数据 | 工具调用只需使用环境中的一部分；恢复或分支也不必立即读取全部保存状态 |
| **共享与去重** | 复用不可变镜像内容，或在支持的 RAM 路径上共享相同页；写入时保留私有修改 | 多个任务或尝试可以复用相似环境与起点，减少重复副本 |
| **压缩** | 以较少字节保存可压缩的冷内容，需要时解码恢复 | 暂时不活跃但仍需保留的状态，即使无法共享，也可能降低占用 |

多个 VM 命中同一个[镜像缓存](../reference/shared-image-cache.md)，只说明宿主可以复用镜像内容，并不意味着 VM 已经共享内存页。启用[内存共享](../design/memory-optimization/index.md)后，相同页可以共享读取，写入时保留私有修改。冷压缩则要在再次访问时解码并恢复内存，既消耗 CPU，也需要恢复缓冲。

## 与生命周期管理协同 {#lifecycle-and-cost}

[沙箱生命周期管理](lifecycle.md)根据等待进展和 guest 状态决定**何时暂停、卸载和恢复**；上述机制决定内容**如何加载、复用与存储**。Offload 请求回收驻留页，保存到后备存储的内容是否压缩则取决于具体配置。

例如，多个任务可以复用相同的只读镜像内容，同时按各自的等待情况暂停或卸载。内容复用与生命周期管理按支持配置组合，并非默认同时启用。

评估并发容量时，除了 guest RAM，还要计入 Host 缓存、共享池、私有写入和恢复缓冲，并同时观察任务耗时与吞吐。局部压缩比或单实例内存下降不能直接换算为新增 VM 数，见[VM 内存基准](../benchmarks/vm-memory/index.md)与[并发密度](../benchmarks/density.md)。
