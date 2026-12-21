# Terminal-Bench：按题号测试、复现和验证

目录名是[报告](../../terminal-bench-single.md)中的题号，不补零。每题的 `task.json`
链接到[原题目录](../terminal_bench/)，共用镜像配置、执行器和 `.work/` 结果。
`test.sh` 运行测试，`reproduce.sh` 重放记录，`verify.sh` **只读取结果，不执行被测代码**。

## 先跑一题，再验证

从仓库根目录执行。运行容器需要 Linux x86-64、可用的 `/dev/kvm`、Docker、
`skopeo`、Bash、GNU `timeout`、Python 3.11+ 和至少 12 GiB 可用空间。
如只验证已有结果，无需编译、联网或启动 Docker。

```bash
mise run build
./examples/tb/12/test.sh
./examples/tb/12/verify.sh
```

默认使用 `target/debug/pvisor`，可用 `PVISOR_BIN` 指定二进制。三端入口只构建一次
镜像，依次启动 Docker、Linux FW、RNGK。#12 测试从数据学习贝叶斯网络、干预并采样。
`verify.sh` 检查三端的边表、样本和 pytest 记录。成功的这轮会显示 `official: passed`，
三个 CSV 均为 `exact`，仅耗时不同的终端为 `equivalent`。

## 测试和复现怎么选

```bash
./examples/tb/7/reproduce.sh prepare    # 仅准备和校验轨迹
./examples/tb/7/reproduce.sh prepare --all-trajectories  # 离线校验本题全部轨迹，不运行
./examples/tb/7/reproduce.sh            # 原始轨迹，依次运行 Docker、Linux FW、RNGK
./examples/tb/7/reproduce.sh --all-trajectories  # 逐条回放，每条都跑三端
./examples/tb/7/reproduce.sh rngk --all-trajectories  # 只在 RNGK 上逐条回放
./examples/tb/7/test.sh                 # 独立修复版，三端官方验收
./examples/tb/7/test.sh rngk            # 只验收 RNGK
./examples/tb/12/test.sh                # 学习贝叶斯网络、干预、采样并验收三个 CSV
./examples/tb/4/reproduce.sh --compare-sync-commands
./examples/tb/1/test.sh docker
```

- `reproduce.sh [all|docker|linux-fw|rngk|prepare]` 使用原始等待回放；三端模式可加
  `--compare-sync-commands` 做同步对照。#13 只运行已收录的静态页面探针。
- `test.sh [all|docker|linux-fw|rngk]` 优先执行本题独立解法（目录中有 `solution.sh`）；
  其余题调用已有回放测试。#1 含上游评分；没有验收器时，退出成功仅表示回放完成，
  不表示任务解答正确。#10、#75 本轮安全审查跳过，编号入口只允许准备输入。
- 每次运行打印结果目录。查看其中的 `summary.json` 和各端 `run.log`。
  #7 修复版还保存 `artifact-0`（源码）与 `artifact-1`（计算结果和通过的用例）。
  不要在宿主直接运行原题的 `solution.sh`。

## 离线验证与排查

```bash
./examples/tb/7/verify.sh             # 与 test.sh 对应：最近一次三端独立解法
./examples/tb/7/verify.sh --replay    # 与 reproduce.sh 对应：最近一次三端原始回放
./examples/tb/12/verify.sh --strict   # 禁用模糊比较；时间不同也会报差异
./examples/tb/1/verify.sh > check.json
```

也可以指定运行器打印的结果目录。例如在同一个 shell 里，设置 `record` 为
`examples/terminal_bench/<题名>/.work/` 下的实际目录，再运行：

```bash
./examples/tb/4/verify.sh --record "$record"
```

`--record` 接受 `run-*`、`sync-*`、`solution-*`、整个 `batch-*` 或其中一个
`<trial>` 子目录。整批逐条验证，不跨轨迹、轮次或模式拼接数据。默认按
`summary.json` 修改时间选择与 `test.sh` 相同模式的最新三端尝试，不回退到旧成功记录。
单端运行可用于调试，但不能替代三端验证。

输出是 JSON 数组，每条轨迹一个对象。`checks` 将 Linux FW 和 RNGK **分别与 Docker**
比较。`exact` 为原始一致，`equivalent` 为归一化后一致，`different` 表示差异，
`unverified` 表示缺少可用证据。`errors` 给出后端和失败项，`warnings` 提醒检查
末帧报错、未确认输入等。退出码：

| 退出码 | 含义 |
|---|---|
| `0` | 本次检验项一致，不代表解题正确 |
| `1` | 结果不同、执行失败、文件缺失、校验失败或证据不足 |
| `2` | 参数错误、记录不存在或没有完整三端记录 |

**区分 `consistent` 和 `official`**：三端可能输出相同的错误。`official: passed`
只在记录中有三端官方验收证据时出现（#1 评分、独立解法的本地官方用例）。
`not evaluated` 表示未评分，`not confirmed` 表示未确认通过。验证器不在宿主重新运行验收代码。

### 语义比较规则

每题的 `verify.sh` 链接到同一个 [verify.py](verify.py)，以本题 `task.json` 指定的
输出路径和模式选择规则，不使用字符串相似度阈值。

| 检查项 | 忽略的差异 | 保留的差异 |
|---|---|---|
| 回放终端 | ANSI 颜色、行尾空格、`ls -l` 时间与 `.`/`..` 目录行、带级别的日志时间前缀、标明的耗时、Python 对象地址 | 末帧的答案、普通日期、文件大小、错误信息；逐调用 ID、类型、返回状态和仅发送标记 |
| 独立解法终端 | 构建进度、临时路径和 pytest 耗时 | pytest 会话、用例名和状态、测试后的输出、构建错误诊断；严格模式对比整个日志 |
| JSON、TOML、XML | 对象键顺序、XML 属性顺序、排版 | 数值、数组和子节点顺序；重复 JSON 键报错 |
| CSV | 引号和换行形式；#12 边表的行序 | 普通行序、列序、边方向；#12 要求 10,000 行、数值有限且 Y 全为零 |
| 日历与文本 | ICS 生成时间 `DTSTAMP`、`CREATED`、`LAST-MODIFIED`；文本 CRLF 和 UTF-8 BOM | 会议起止时间、日志统计日期、代码缩进、Python 语法和正文 |
| 二进制及未知格式 | 无 | 完整字节 |

检查器先核对保留文件的 SHA-256，再解析内容；三个后端都缺文件不算一致。
超过 1 MiB 而仅保留摘要的产物会标为 `unverified`。终端比较使用 `replay.json`
的**最后一帧**和全部调用的状态，不要求异步中间画面帧帧相同。没有 Shell 状态时
不推断命令已执行。原始报告仍使用原始哈希，不会被模糊检验改写。

排查时先看 `summary.json` 的 `outputs`、`runs[].copy_errors` 与 `exit`，再看对应
后端的 `artifact-N`（按 `outputs` 从 0 编号）、`replay.json` 或 `run.log`。
例如 #7 原始回放三端即使取得相同文件，也会因第 50 行 Python 语法错误被拒绝；
#23 允许日历生成时间不同，但会议开始时间变化会被报告。

## 单独记录一次复测

```bash
TB_ROUND=tb-v1 ./examples/tb/5/test.sh
./examples/tb/5/verify.sh
python3 -B examples/terminal_bench/status.py --round tb-v1 --update
```

各组使用同一 `TB_ROUND` 和二进制。`--watch` 可替代 `--update` 持续刷新（需
`watchfiles`）。仅刷新报告的 `tb-round` 区块；保留各题各模式最后一次三端尝试，
不以旧结果填补空白。新一轮请更换标签。复测记录不参与默认轮的累计计时。

## 本地题面与轨迹

每题的 `trajectories/` 随仓库保存。现有 42 题各 5 条；#13 仅有 1 条独立探针。
#26 仅保留题号及历史结果入口，不提供加密 WAL 恢复轨迹；`prepare` 会明确显示跳过。
无需下载轨迹或验收脚本。镜像拉取和构建依赖仍可能需要网络。

- `task.md`：默认输入的题面。
- `manifest.json`：按回放顺序列出每条轨迹的原始摘要、快照摘要及调用数。
- `<trial>/replay.json`：回放快照，保留全部工具调用、等待时间、轮次和同步边界。
  已将终端观察替换为相同类型的提示符，不包含完整终端输出或模型分析。
- `verifier.py.txt`：已接入的[上游验收文件](https://github.com/harbor-framework/terminal-bench-2/tree/69671fbaac6d67a7ef0dfec016cc38a64ef7a77c)，仅在容器中作为 `test_outputs.py` 使用。

轨迹来自 [Terminus-2 固定版本](https://huggingface.co/datasets/harborframework/terminal-bench-2-leaderboard/tree/572b2614be2c0cb2527e14f5b1e4026f1072e6c1/submissions/terminal-bench/2.0/terminus-2__AfterQuery-GPT-OSS-20B/new-s30-k5-dragon)
（Apache-2.0）。`snapshot.py` 仅用于维护：从本地 `<trial>/trajectory.json`、
原题目录的 `test_outputs.py` 重新生成快照，校验源文件摘要、调用和同步边界。
原始文件不入库。日常使用只需校验随附快照，缺失或摘要不符会报错，不联网修复：

```bash
for script in examples/tb/[0-9]*/reproduce.sh; do "$script" prepare --all-trajectories || break; done
```

默认只回放 `task.json` 中的 `trial`，其余按 `cohort.txt` 顺序排列。全部模式复用
一次构建，每条轨迹在新容器中执行，结果分存于原题 `.work/batch-*/<trial>/summary.json`，
不会覆盖单轨迹报告。`--all-trajectories` 不与同步对照、独立解法组合。
校验摘要只能确认来源，运行前仍需审阅每条轨迹。

新增题目后运行 `python3 examples/tb/index.py` 补齐编号入口。用
`python3 examples/tb/index.py --check` 检查映射和脚本，无需启动容器。

离线回归测试（临时目录与桩执行器，不启动容器或下载）：

```bash
python3 -B examples/tb/test_entry.py
python3 -B examples/tb/test_verify.py
python3 -B examples/terminal_bench/test_run.py
```
