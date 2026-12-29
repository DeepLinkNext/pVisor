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

[历史证据校验](memory/pool_evidence.py)保留 [B-MEMORY-SCALE](../REGISTRY.md#b-memory-scale)
的内存映射、文件身份和 Docker 所有权检查，不启动 Docker、systemd 或虚拟机。
新实验使用[原生准备工具](../memory/README.md)。

## Startup

[audit.py](startup/audit.py)、[subjects.py](startup/subjects.py) 和
[publish.py](startup/publish.py) 处理 [B-STARTUP](../REGISTRY.md#b-startup) 的历史
Ready/Exit 记录，仍供文档校验和发布工具调用。
当前固件诊断、OverlayBD 环境准备和采样要求见 [startup/README.md](../startup/README.md)。

## 按旧版本核验

以下工具只处理特定历史批次。核验时取同一提交的完整源码树，保留相对导入和支持模块；
另需原批次证据和冻结制品。当前 Criterion 数据不能作为这些工具的输入。

- [文件系统诊断与绘图](https://github.com/DeepLinkNext/pVisor/tree/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/history/filesystem)：
  `directory_names_analysis.py`、`workloads_v2_diagnostics.py`、
  `workloads_v2_mixed_analysis.py`、`workloads_v2_progress.py`。
- [镜像和同一 stage 的审计与分析](https://github.com/DeepLinkNext/pVisor/tree/57d08f0960630651cd1d05588d8fa2a8c1d29a5a/benchmark/history/startup)：
  `image_compare_analysis.py`、`image_lazy_analysis.py`、
  `stage_lazy_analysis.py`、`stage_lazy_audit.py`。

在有完整 Git 历史的仓库根目录运行以下命令，可将工具及其依赖解压到新目录，
不切换当前分支（Python 3.12 或更高版本）：

```sh
snapshot=$(mktemp -d) &&
git archive --output="$snapshot/source.tar" 57d08f0960630651cd1d05588d8fa2a8c1d29a5a &&
python3 -m tarfile --filter data -e "$snapshot/source.tar" "$snapshot/src" &&
printf '%s\n' "$snapshot/src/benchmark/history"
```

## 离线验证

```sh
python3 benchmark/docs.py check
mise run test-py -- discover -s benchmark/history/filesystem
mise run test-py -- discover -s benchmark/history/memory
mise run test-py -- discover -s benchmark/tests
```

`mise run test-benchmark-tools` 同时覆盖以上 Python 契约、共享支持模块、网络及 Rust 测试。
这些测试不产生产品性能结果。发布范围遵循 [REGISTRY.md](../REGISTRY.md#data-rules)。
