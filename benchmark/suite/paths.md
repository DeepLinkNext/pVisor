# Docker、pVisor + Linux FW、pVisor + RNGK：从单项操作到任务交付

Benchmark: [B-PATHS](../REGISTRY.md#b-paths)，diagnostic。
[Rust 入口](../criterion/src/suite/mod.rs)使用固定随机区组，不使用 Criterion 基线。
三条路径都走本地产品 CLI 的 `run --rm`，不需要 Firecracker 或 `vm_api_case`。

## 先选问题

`suite --case repair` 同时列出三个层次。只看其中一层时使用 `micro/paths`、
`runtime/paths` 或 `e2e/paths`，例如 `mise run benchmark -- e2e/paths --case repair --list`。
层与选择器取交集；空集报错，不回退到全套。每个入选用例仍测三条产品路径。

| 选择器 | 对照 | 如何读 |
|---|---|---|
| `repair` | fork/wait、管道往返、文件树；`run`、`run-bind`；`repair-test` | 搜索、命令替换和多次启动工具是否值得细查？ |
| `pack` | 文件树、热读、fork/wait；`run`、`run-bind`；`pack-verify` | 遍历、读取与启动校验工具是否值得细查？ |
| `micro` / `runtime` / `e2e` | 对应层的全部负载 | 也可单选，例如 `io`、`memory`、`disk-warm-read`、`run-bind`、`repair-test` |
| `all`（默认） | 22 个操作、2 个启动对照、2 个任务 | 两个启动对照各有两行时钟，共 28 行；无总分 |

先看 e2e 行的绝对等待和配对差，再看 `run-bind` 是否也出现同向差距。若短命令就有
差距，分别查看 Ready 和 Completion；若只在完整任务出现，沿表中关联的探针继续查。
探针模拟相关操作，不是任务 trace。比如 4 MiB 热读不能说明 128 个小文件的全部读取
成本。需要去掉 CLI 和镜像因素时，将 `suite` 换成 [vm-micro](vm-micro.md)，
保留 `--case repair` 或 `--case pack` 复查相同探针，不能用 Firecracker 数据补 Docker 一列。

## 准备与运行

`mise run benchmark -- suite --list` 只列计划。实测要求空闲的 Linux x86_64/KVM、
四个不同物理核、ext4/XFS/btrfs 上可执行的工作目录、本机 Docker Engine 和同时嵌入
Linux FW、RNGK 的 release `pvisor`。含 micro 时还需要可静态链接 pthread 的 `cc`。
请使用专用 Docker 测试环境和新的 pVisor 私有目录。准备阶段单独完成，不计入样本：

```bash
mise run build -- release product
export PVISOR_BENCH_BINARY="$PWD/target/release/pvisor"
export PVISOR_BENCH_DOCKER="$(command -v docker)"
export DOCKER_HOST=unix:///var/run/docker.sock  # 改成本机测试 daemon 的 Unix socket
unset DOCKER_CONTEXT PVISOR_IMAGE_STORE
mkdir -p benchmark/suite/.data
export PVISOR_DOCKER_HOME="$(mktemp -d "$PWD/benchmark/suite/.data/store.XXXXXX")"
export PVISOR_BENCH_IMAGE=alpine:3.20
"$PVISOR_BENCH_DOCKER" pull --platform linux/amd64 "$PVISOR_BENCH_IMAGE"
"$PVISOR_BENCH_BINARY" pull --platform linux/amd64 "$PVISOR_BENCH_IMAGE"
```

已准备好时直接设置以上路径，复用同一个专用 store，不必重新拉取。`image inspect`
返回的完整配置 ID 必须相同；按该 ID 启动，不按可变 tag 启动。只用本地已完整拉取的
linux/amd64 镜像，不在测量期间修改目录、镜像、daemon 或制品。保留构建收据；哈希
只能标识制品字节。默认从当前允许的 CPU 中自动选取不同物理核上的四个逻辑 CPU；
可按 `lscpu -e` 显式指定 `CPU_LIST=2,3,4,5`。构建完成后再单独启动测量：

```bash
mise run benchmark -- suite --case repair --list
mise run benchmark -- suite --case repair --quick
mise run benchmark -- suite --case pack --quick
mise run benchmark -- suite \
  --output benchmark/suite/.data/all-01
```

`--binary PATH` 可替代 `PVISOR_BENCH_BINARY`。`--output` 必须是 `.data/` 下的新目录；
省略时查看 `Evidence:` 行。`--quick` 和正式运行是不同批次。不要并行运行不同计划。
全套快速模式为 546 次、正式模式为 2,418 次 `run`（含每项预热，另有三次准入检查）。

## 负载和计时

- 三臂均禁用容器网络，指定 4 CPU、256 MiB。Docker 另设相同的 CPU 集合，两个
  pVisor 臂用同一 CLI 分别设置 `PVISOR_GUEST_KERNEL=linux` / `rust-native`。
  预检核对 `uname -r`、输入只读和输出可见；RNGK 的兼容 release 当前为 `5.13.0`，
  这是防止误跑同一路径的检查，不是内核制品摘要。Docker 限额、VM 配置和 daemon
  开销不等价；未独占核心，不清页缓存。
- **micro**：同一份静态 [probe.c](../vm/probe.c)，复用[既有操作及正确性检查](../vm/guest.md#测量内容)
  的 4 CPU 档。`guest` 是容器内 `CLOCK_MONOTONIC` 单项耗时。共享文件走每次独占的
  `/work:rw`，不是 Stage 或裸盘；tmpfs 单独核验文件系统类型。Docker 使用外部
  `--tmpfs` 和宿主 CPU 编号，不授予特权。CLI 外层耗时仅用于检查，不计入该行。
- **runtime**：`run` 与 `run-bind` 执行相同 shell 标记，后者另挂任务的 `/input:ro`
  和 `/work:rw`。同一次启动，从宿主 spawn 前分别到收到首条完整标记、排空输出并
  观察正常退出。Ready 不是内核 boot 时间；Completion 包括 CLI 收尾。
- **e2e**：128 个固定 shell 文件。[修复并测试](e2e/repair-test.sh)搜索缺陷、复现错误，
  写出修复脚本并验证三组输入；[打包并验证](e2e/pack-verify.sh)归档、解包并逐文件比较。
  计时从启动 CLI 到任务正常退出。宿主在计时外独立检查修复文件或归档全部成员、
  输入未变及实例清理。每次只调用一次 `run`，不代表多轮 `exec`、模型推理、真实 SWE
  解题率、网络、选择性合入、并发容量或冷镜像下载。

## 证据和判读

逐项预热一个区组，再按固定种子每六组打乱三臂全部六种顺序。每组每臂一个新实例。
不剔除慢样本。快速模式 6 组只供探索，正式模式 30 组列出同区组差的中位数及
95.72% 符号区间（排序后第 10、21 个差值）。负数表示前者耗时更低；区间含零为
未检出差异。区间未做多重比较校正，先复核原始分布，不从这些样本报告尾延迟。

`manifest.json` 记录宿主、CPU、制品、探针和冻结源码摘要。`preflight/` 是非计时准入；
`<层>/<负载>/<warmup 或组号>/order.json` 记录顺序，各臂保留 argv、日志、时钟、
清理记录和校验通过的 `validated.json`。命令超时 60 秒，任何失败停止并保留
`failure.json`，不补零或复用旧批次。全部通过才生成 `summary.json`、`report.md`。
结果是本地诊断，不改 CI 阈值，不自动写入用户文档。
