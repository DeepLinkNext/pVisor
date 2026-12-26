# 历史证据工具

新测量使用[当前入口](../README.md)和[注册表](../registry.csv)。这里仅保留核验旧结果、
分析和维护历史展示所需的工具与测试，不维护另一套构建、调度和采样代码。

历史报告中的 `benchmark/<实验族>/<脚本>` 是当时的命令路径，不是当前入口。
审核时仍校验原始 argv、时钟、输入与摘要，不将 `history/` 替换进旧记录，也不移动
原始 `.data/`。部分审计器会加载批次 `harness/` 中的校验函数，只能用于可信来源的
冻结批次。缺失原始源码或制品时，不能用当前文件补齐证据。

## Filesystem

- [原生操作审计](filesystem/audit.py)和 [fixture](filesystem/workload.py)服务于
  [B-FS-TOOLS](../REGISTRY.md#b-fs-tools) 的历史 Python 命令时钟。
- [曲线](../filesystem/CURVES.md)、[分层负载](../filesystem/WORKLOADS.md)、目录缓存和
  guest writeback 的分析器及发布检查在 `filesystem/`。例如
  `read_cache_curves.py --analyze BATCH --no-plots` 核验完成收据并生成派生表，
  不再准备或运行实验。分析和发布工具可能写出派生文件，不要将它们当作只读查看器。
- [现役负载](../filesystem/README.md)保留 V2 guest、场景定义、启动器及 WAL CI 工具。

## Memory

[plot_pool.py](memory/plot_pool.py) 和 [analyze_pool.py](memory/analyze_pool.py)
核验已有的 [B-MEMORY-SCALE](../REGISTRY.md#b-memory-scale) 记录。相邻模块保留内存
映射、文件身份和 Docker 所有权校验，不启动 Docker、systemd 或虚拟机。
新实验使用[原生准备工具](../memory/README.md)。

## Startup

[audit.py](startup/audit.py)、[subjects.py](startup/subjects.py) 和
[publish.py](startup/publish.py) 处理 [B-STARTUP](../REGISTRY.md#b-startup) 的历史
Ready/Exit 记录；镜像和同一 stage 的审计、分析只读入各自批次的时钟。
当前固件诊断、OverlayBD 环境准备和采样要求见 [startup/README.md](../startup/README.md)。

## 离线验证

```sh
python3 benchmark/docs.py check
mise run test-py -- discover -s benchmark/history/filesystem
mise run test-py -- discover -s benchmark/history/memory
mise run test-py -- discover -s benchmark/tests
```

`mise run test-benchmark-tools` 同时覆盖以上 Python 契约、共享支持模块、网络及 Rust 测试。
这些测试不产生产品性能结果。发布范围遵循 [REGISTRY.md](../REGISTRY.md#data-rules)。
