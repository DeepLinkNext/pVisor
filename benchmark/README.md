# pVisor benchmarks

从一个任务出发：**同一镜像、同一工作区，Docker、pVisor + Linux FW 和
pVisor + RNGK 各要等多久？** 先看完整任务是否正确，再看启动和单项操作能否解释差距。
跨后端比较、版本回归和机制诊断回答不同的问题，不共用成绩。

## 按问题找实验

| 想知道什么 | 查看目录 | 示例负载 |
|---|---|---|
| 哪个重复操作最耗时？ | `mise run benchmark -- micro --list` | `micro/paths` 容器内探针，`micro/vm` 直接 VM 探针 |
| 一次启动、运行或访问要多久？ | `mise run benchmark -- runtime --list` | `runtime/paths` 容器命令，`runtime/startup` 八后端，`runtime/vm` VM 首命令 |
| 何时能拿到通过检查的产物？ | `mise run benchmark -- e2e --list` | `e2e/paths` 修复或打包，`e2e/filesystem` 九种执行模式的工具工作流 |
| 内存、磁盘或并发预算够吗？ | `mise run benchmark -- capacity --list` | `capacity/pool` 内存共享，`capacity/image-store` 镜像库存，`capacity/filesystem` 工作集与并发 |

目录分开列出已实现和未就绪的负载。**只给层名不会批量执行。** 选择一条 `层/负载`，
先用 `--list` 查看计划或注册信息，按对应手册备好环境，再去掉 `--list` 测量。
`--list` 不检查本机资源。单独使用 `--list` 输出完整[注册表 CSV](registry.csv)；
前五列是原注册信息，后面依次是 `workloads`（`|` 分隔）、`gate`、`question`。

```sh
mise run benchmark -- e2e/paths --case repair --list       # 只看修复任务
mise run benchmark -- runtime/paths --case repair --list   # 同一任务的两个启动对照
mise run benchmark -- micro/paths --case repair --list     # 三个关联探针
mise run benchmark -- micro/vm --case repair --list        # 绕过 CLI，复查两档 CPU
mise run benchmark -- capacity/filesystem --case R03 --list
```

同一个实验可以回答多层问题。`*/paths` 取该层与 `--case` 的交集，不删减后端。
`*/filesystem` 只选择返回给 Criterion 的时钟，仍执行[完整的 19 × 9 矩阵](filesystem/README.md#user-workloads)。
`runtime/` 和 `capacity/` 下的 `native-container`、`lazy-container` 分别要求[启动或内存指标](storage/README.md)。
它们不是可互换的结果。原有 `suite`、`vm-micro`、`startup/timing` 和组件路径仍可用。

## 三条产品路径，一份分层报告

```sh
mise run benchmark -- suite --list
mise run benchmark -- suite --case repair --list
mise run benchmark -- vm-micro --case repair --list
```

列出计划不需要 KVM、镜像或产品制品。`suite` 从完整任务看三条容器路径，
`vm-micro` 用同名操作在 VM API 下复查。按[容器路径](suite/paths.md)或
[VM 机制](suite/vm-micro.md)准备对应制品，去掉 `--list` 即可运行。两者均自动绑定
四个不同物理核，也可指定 `CPU_LIST`；`--quick` 只做探索。

| 层 | 想知道什么 | `--case` | 计时边界 |
|---|---|---|---|
| micro | 哪种重复操作值得排查？ | `micro`、`core`、`io`、子系统或操作名 | 复用 [22 项探针](vm/guest.md#测量内容)；容器内单调时钟，不含启动 |
| runtime | 一次性命令何时有输出、何时返回？挂工作区呢？ | `runtime`、`run`、`run-bind` | 同次 CLI 调用的首条标记、正常退出分别列出 |
| e2e | 实际拿到修复文件或可验证的归档要多久？ | `e2e`、`repair-test`、`pack-verify` | CLI 启动到完整任务退出，宿主独立验收结果 |

**按任务排查**用 `--case repair` 或 `--case pack`。每个计划包含相关的三个探针、
两个启动对照和一个完整任务。省略 `--case` 跑全部 26 项。输出按 `micro/`、`runtime/`、
`e2e/` 分目录；`report.md` 各行给出三臂读数及配对差，链接到逐次证据。
不把三个层次加总，也不从两个中位数相减推导某个组件的成本。

## 其他问题该跑哪套

| 问题 | 入口 | 对照和边界 |
|---|---|---|
| 绕过容器 CLI，内核机制是否仍有差异？ | `mise run benchmark -- vm-micro --list` · [本地微基准](suite/vm-micro.md) | VM API；Linux FW / RNGK / **Firecracker**，两档 CPU 与直接启动，不是 Docker |
| 提交是否引入回归？ | [进程](process/smoke.md) · [VM guest](vm/guest.md) · [启动](vm/startup.md) | 同后端比较两个版本，保留 Stage 门禁与 Firecracker 参照 |
| 哪些结果可用于用户选型？ | [注册和发布规则](REGISTRY.md) · [用户页](../docs/src/zh/benchmarks/index.md) | 只用已审核的 user-facing 实验；三路径套件是本地诊断 |
| 要深入单一资源、跨运行时或重放场景？ | 下表的专项实验 | 各自冻结负载、时钟与采样协议，不拼接成三路径结果 |

## 专项实验与实现

| 目录 | 职责 |
|---|---|
| [`suite/`](suite/paths.md) | 日常诊断：容器任务与 VM 机制对照 |
| [`criterion/`](criterion/README.md) | Rust 执行器、采样、统计和回归门禁 |
| `filesystem/`、`memory/`、`startup/` 等实验族 | 注册描述、当前负载、专用 CI 或诊断工具、复现手册 |
| [`history/`](history/README.md) | 旧证据审计、分析和发布检查；不保留另一套测量入口 |

[registry.csv](registry.csv) 的 `implementation` 指向 Rust 实现。标为
`requires-single-condition-command` 的条目仅在注册表保留标识与设计，不对应空 JSON 文件，
在创建输出前拒绝测量。`criterion-rust`
表示已有实现，不表示当前机器具备 KVM、macOS、固件、镜像、委派 cgroup 等实验前提。
JSON 仅提供定位信息，Markdown 仅说明设计，不执行其中的命令。
用 `mise run benchmark -- --list` 核对入口，再按各实验族手册准备环境。

| 实验族 | Rust 实现与复现手册 |
| --- | --- |
| VM 内核选型 | [三后端随机区组对照](vm/guest-kernels.md)，独立于工程门禁 |
| Rust guest 共享文件 | [工作区搜索、文件树分段与完整发布](vm/shared-paths.md)，工程复测 |
| Ready/Exit、镜像对照与 daemon 预热池 | `startup/timing --list` 查看八个后端和依赖；[startup README](startup/README.md) |
| 原生文件、九运行时与 DAX | [`filesystem/`](criterion/src/filesystem/mod.rs)、[filesystem README](filesystem/README.md) |
| 网络 profile A/B | [`network/`](criterion/src/network/mod.rs)、[network README](network/README.md) |
| 七种轨迹格式准备 | [`replay/`](criterion/src/replay/mod.rs)、[replay README](replay/README.md) |
| allocator、scanner、pool、library | [`memory/`](criterion/src/memory/mod.rs)、[memory README](memory/README.md) |
| 镜像库存、格式、运行、本地/远程按需读取 | [`storage/`](criterion/src/storage/mod.rs)、[storage README](storage/README.md) |

```sh
mise run benchmark -- --list
mise run benchmark -- smoke --binary target/release/pvisor \
  --output benchmark/process/.data/new-smoke
mise run benchmark -- replay --binary target/release/pvisor-replay \
  --output benchmark/replay/.data/new-replay
mise run benchmark -- startup/timing --backend native,docker --list
mise run benchmark -- startup/timing --backend native \
  --output benchmark/startup/.data/new-native
```

同一负载、同一协议的后端是选项，不另建注册项。`startup/timing` 默认全选，
`--backend` 可重复或用逗号分隔。每个后端分别报告 Ready 和 Exit，不与 `suite`
的容器 CLI 计时合并；后者要求每个区组三臂完整，不能用 `--backend` 删减。

制品、镜像和系统权限必须预先准备。入口不自动下载或重建被测产品，也不为未准备模板
猜测命令。专用协议的路径、预算、工具与 metric 配置见各实验族 README。
`--output` 必须是新目录；两个本地诊断默认写到 `benchmark/suite/.data/`，
其他注册实验默认写到 `benchmark/.data/criterion-...`。
同名旧批次不复用。失败现场保留，不删除外部文件或无关服务。

## 测量边界与统计

跨路径、VM 内核选型和本地微基准使用[固定平衡区组](criterion/src/blocks.rs)，
不是 Criterion 基线。需要估计同次对照差值时，先在区组内做差，再统计差值的分布。

回归门禁等自适应实验锁定 **Criterion.rs 0.7.0**。Criterion 负责校准、预热、采样、
估计和基线比较。
Rust 实验控制测量边界：`Bencher::iter_custom` 返回对应 `iters` 次真实操作的总
`Duration`，准备、JSON 解析、正确性校验和证据写入不进入自报值。
Ready 与 Completion 分开，guest 内部阶段不替换成 CLI 全生命周期。

非时间指标使用自定义 `Measurement` / `ValueFormatter`，明确 B、计数及“一次操作”的
含义。逐操作内存窗口值/差值与 cgroup lifetime highwater 不混称为任务峰值。
原始请求/操作分布独立保存；Criterion 的多操作统计样本不是原始操作，
不能从批次均值推算操作 P95/P99，也不能把非加总指标伪装为纳秒或吞吐。

**这是新的统计 cohort。** Criterion 的统计样本数不等于 CLI 调用次数；校准与自适应预热
也会执行操作。旧固定 N3/N30/N60 等次数不再声称逐次兼容，必要正确性预热和最小统计
样本数由各实验保留并说明。完整随机 pair/矩阵仍在一次操作内执行，逐臂记录不丢失。
Criterion 默认基线区间不是随机配对中位数差的置信区间，不自动满足 REGISTRY 的
百分比、双峰或尾延迟发布要求。没有完成这些准入分析时，不发布因果改善结论。

每次预检、预热、校准和测量都校验输出、正常退出、来源与实验隔离条件。失败停止操作，
不作为零、不跳过失败 cell 来缩短矩阵。进程观察和资源所有者保留超时、清理及失败记录。

## 基线与 CI

门禁是比较同一负载两个版本的策略，不是独立的层。用 `mise run benchmark -- --list --gates`
列出所有可比较负载，或用 `mise run benchmark -- runtime --list --gates` 限定层。
`benchmark-compare --entry` 按注册项查找策略，没有策略的实验不能套用进程门禁。
原 `--suite` 仍可用，不与 `--entry` 同传；两者都省略时仍比较进程 smoke。
`runtime/process-nightly` 使用独立的 nightly 基线，不读取 smoke 的样本。支持比较不代表 CI 已调度。

```sh
mise run benchmark -- runtime/process --binary /prepared/main/pvisor \
  --output benchmark/process/.data/main \
  --criterion-output benchmark/process/.data/criterion -- --save-baseline main
mise run benchmark -- runtime/process --binary /prepared/candidate/pvisor \
  --output benchmark/process/.data/candidate \
  --criterion-output benchmark/process/.data/criterion -- --baseline main
mise run benchmark-compare -- benchmark/process/.data/criterion \
  --entry runtime/process --candidate new --output benchmark/process/.data/comparison
```

CI 并行准备基线和候选产品。PR 可复用同一基线提交在 `main` 上通过验证的构建；
不可用时重新构建。两版仍在同一测量机上用候选 harness 顺序执行。
Criterion 保存原始统计与基线比较；Rust 的 `benchmark-compare` 只读取 Criterion
`median.point_estimate` 执行现有 15% 门禁，不另写采样器或统计器。这是工程回归门禁，
不是随机交替 A/B 的用户加速结论。构建 SHA/归档摘要、原始操作和独立诊断继续保留。
每轮完成后（包括门禁失败）另行保留 profile/persistence timing 和 strace，
诊断不替换原始采样或门禁结论；同时记录测量命令前后的宿主压力和 observer cgroup
约束。诊断 trace 的 syscall wall time 包含调度和观测开销，不等同于磁盘服务时间。

## 证据与历史展示

各族在新 `.data/` 中保存配置、来源/制品摘要、冻结源码、实际 argv、stdout/stderr、
退出状态、校验结果、逐操作时钟/资源观察与清理证据；Criterion 输出独立于操作记录。
默认 Criterion 目录可用 `--criterion-output` 指定，不向文档目录写实验成绩。
缺少 source-build receipt 时只声明二进制的字节身份，不声明来自当前源码。

查阅[工程证据索引](evidence/README.md)可按主题找到旧批次原文、失败项和适用范围。
历史原始数据、`.data/`、公开 CSV/JSON 与来源摘要保持原样。`archive.py`、`docs.py`
和 `update.py` 处理展示和归档；文件系统、内存和启动的证据工具见
[`history/`](history/README.md)。旧脚本名标识当时的命令，复现须使用原批次冻结的 harness 和计时边界。

```sh
python3 benchmark/docs.py check
```

站点直接构建普通 Markdown 表格，不加载自定义表格 renderer，也不编译测试工具。
六处原动态表格已内联，`docs.py check` 仍核对 JSON、CSV 与文章中的精确表格。
更新经过审核的数据时必须同步更新双语 Markdown；修改 JSON 不会自动改写文章。
原公开 binding 不接受新的 Criterion cohort；新测量发布仍须独立登记匹配的口径、
完整证据和 REGISTRY 准入。

## 验证

```sh
mise run test -- pvisor-benchmarks -- --manifest-path benchmark/criterion/Cargo.toml
mise run benchmark -- --smoke --criterion-output benchmark/.data/harness-smoke
mise run test-benchmark-tools
mise exec -- cargo check --locked --manifest-path benchmark/criterion/Cargo.toml \
  --features vm-probes --bin pvisor-memory-vm --bin dax-driver --bin startup-stage-mount
```

`--smoke` 是工具自测：故意在测量区间外等待，验证自报时间以及 B/operation 的归一化；
不是产品性能结果。默认测试不运行昂贵 VM/镜像/内存 campaign。编译、fixture smoke、
真实后端单次验证与正式实验必须分别报告，尤其不能将 Linux 单元测试算作 macOS 或
KVM/stock-kernel/Docker 环境验证。

同一制品的重复性检查不证明产品提速。不同计时器的样本不得合并。
