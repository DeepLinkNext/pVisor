# Terminal-Bench：按题号测试

目录名是[报告](../terminal-bench-single.md)中的题号，不补零。每题的 `task.json`、
`trajectories/`、镜像配置和 `.work/` 结果都在同一目录。
`test.sh` 运行测试，`verify.sh` **只读取结果，不执行被测代码**。

## 先跑一题，再验证

从仓库根目录执行。运行容器需要 Linux x86-64、可用的 `/dev/kvm`、Docker、
`skopeo`、Bash、GNU `timeout`、Python 3.11+ 和至少 12 GiB 可用空间。
如只验证已有结果，无需编译、联网或启动 Docker。

```bash
mise run build
./examples/terminal_bench/tasks/12/test.sh
./examples/terminal_bench/tasks/12/verify.sh
```

默认使用 `target/debug/pvisor`，可用 `PVISOR_BIN` 指定二进制。三端入口只构建一次
镜像，依次启动 Docker、Linux FW、RNGK。#12 回放学习贝叶斯网络、干预并采样的操作。
`verify.sh` 比较三端的边表、样本、终端和调用记录，不判断解题正确性。

## 每题一种模式

```bash
./examples/terminal_bench/tasks/7/test.sh prepare  # 只校验本题全部本地轨迹
./examples/terminal_bench/tasks/7/test.sh          # 三端运行
./examples/terminal_bench/tasks/7/test.sh rngk     # 单端调试，不计入三端报告
```

- `test.sh [all|docker|linux-fw|rngk|prepare]` 回放默认轨迹，不再按 `solution.sh`
  分流。#13 只做静态页面探针，不计为原题成绩。
  #10、#26、#75 仅允许 `prepare`。底层回放工具见[执行器说明](../README.md)。
- 每次运行打印结果目录。查看其中的 `summary.json` 和各端 `run.log`。
  `run.sh --trial <完整轨迹 ID>` 回放指定轨迹，`run.sh --all-trajectories` 执行整批。
  轨迹仅在禁网容器中执行，不在宿主直接运行。

## 离线验证与排查

```bash
./examples/terminal_bench/tasks/7/verify.sh             # 最近一次三端尝试
./examples/terminal_bench/tasks/12/verify.sh --strict   # 禁用模糊比较；时间不同也会报差异
./examples/terminal_bench/tasks/1/verify.sh > check.json
```

也可以指定运行器打印的结果目录。例如在同一个 shell 里，设置 `record` 为
`examples/terminal_bench/tasks/<题号>/.work/` 下的实际目录，再运行：

```bash
./examples/terminal_bench/tasks/4/verify.sh --record "$record"
```

`--record` 接受 `run-*`、`sync-*`、历史 `solution-*`、整个 `batch-*` 或其中一个
`<trial>` 子目录。整批逐条验证，不跨轨迹、轮次或模式拼接数据。独立解法和额外的
A/B 同步记录必须显式指定 `--record`，默认仅从单轨迹回放中按
`summary.json` 修改时间选择最新三端尝试，不回退到旧成功记录。设置 `TB_ROUND`
后只选该轮，与报告一致；未设置时在所有轮次中选择。
单端运行可用于调试，但不能替代三端验证。

输出是 JSON 数组，每条轨迹一个对象。`checks` 将 Linux FW 和 RNGK **分别与 Docker**
比较。`exact` 为原始一致，`equivalent` 为归一化后一致，`different` 表示差异，
`unverified` 表示缺少可用证据。`errors` 给出后端和失败项，`warnings` 提醒检查
末帧报错、未确认输入等。还会检查各帧中单独成行的崩溃、Python 语法和编译器诊断，记录首次出现的调用。
末尾仅有命令回显、无 Shell 提示符或退出状态会提示完成未确认。中途错误可能已恢复，因此只告警，
不把带续行提示符的回显当作崩溃证据。终端文本不等于进程信号记录。退出码：

| 退出码 | 含义 |
|---|---|
| `0` | 本次检验项一致，不代表解题正确 |
| `1` | 结果不同、执行失败、文件缺失、校验失败或证据不足 |
| `2` | 参数错误、记录不存在或没有完整三端记录 |

`vs_docker` 分别汇总两端与 Docker 的差异：有明确差异时标记 `different`，否则证据
不足为 `unverified`，可比项目均通过时为 `exact` 或 `equivalent`。`consistent` 是
整体对照结论，不代表解题正确。回放不读取参考答案，不运行评分器。#5 不再计算
参考行匹配数，空数组仍报错。

`./tasks/5/run.sh` 使用本地修订的 `Z334hMe`：第 40 次调用从 `trunc.db` 的叶页
恢复数据，而不是直接写 `[]`，第 42 次调用读取实际行数。调用顺序和等待不变。
`--all-trajectories` 也包含此修订版。`manifest.json` 的 `original_snapshot_sha256`
标识修订前的快照；对比历史记录时按快照摘要区分，不把修订版计入原始轨迹成绩。

### 语义比较规则

每题的 `verify.sh` 链接到同一个 [verify.py](verify.py)，以本题 `task.json` 指定的
输出路径和模式选择规则，不使用字符串相似度阈值。

| 检查项 | 忽略的差异 | 保留的差异 |
|---|---|---|
| 回放终端 | ANSI 颜色、行尾空格、`ls -l` 时间与 `.`/`..` 目录行、带级别的日志时间前缀、标明的耗时、Python 对象地址 | 末帧的答案、普通日期、文件大小、错误信息；逐调用 ID、类型、返回状态和仅发送标记 |
| 历史独立解法终端 | 构建进度、临时路径和 pytest 耗时 | pytest 会话、用例名和状态、测试后的输出、构建错误诊断；严格模式对比整个日志 |
| JSON、TOML、XML | 对象键顺序、XML 属性顺序、排版 | 数值、数组和子节点顺序；重复 JSON 键报错 |
| CSV | 引号和换行形式；#12 边表的行序 | 普通行序、列序、边方向；#12 要求 10,000 行、数值有限且 Y 全为零；#67 无表头估计值分别为 1、1、3、3 个有限数 |
| 日历与文本 | ICS 生成时间 `DTSTAMP`、`CREATED`、`LAST-MODIFIED`；文本 CRLF 和 UTF-8 BOM | 会议起止时间、日志统计日期、代码缩进、Python 语法和正文 |
| 二进制及未知格式 | 无 | 完整字节 |

`unittest` 标准摘要只忽略分隔线与 `OK` / `FAILED` 之间的运行秒数，保留用例数与结果。
检查器先核对保留文件的 SHA-256，再解析内容；三个后端都缺文件不算一致。
超过 `artifact_limit_mib`（默认 1 MiB，#52 为 64 MiB，#60 为 32 MiB，#72 为 16 MiB）而仅保留摘要的产物会标为 `unverified`。终端比较使用 `replay.json`
的**最后一帧**和全部调用的状态，不要求异步中间画面帧帧相同。没有 Shell 状态时
不推断命令已执行。原始报告仍使用原始哈希，不会被模糊检验改写。

排查时先看 `summary.json` 的 `outputs`、`runs[].copy_errors` 与 `exit`，再看对应
后端的 `artifact-N`（按 `outputs` 从 0 编号）、`replay.json` 或 `run.log`。
镜像准备失败时，在本轮根目录查看 `stages.json` 和 `pull.log`、`build.log`、`load.log`。
每个已返回的阶段记录耗时、退出码和时限。拉取和构建各默认上限 900 秒，#66 拉取为
1,800 秒，#60 大镜像拉取为 3,600 秒、构建含 OCI 导出为 2,400 秒。
单条 Dockerfile `RUN` 上限仍为 600 秒；镜像准备不计入后端耗时。#16 的训练日志在语义比较时忽略迭代速率、计时和整行
`Waiting for data` 预取等待提示，保留步数、损失、准确率和错误。严格比较仍核对原始字节。
例如 #7 修订前的默认轨迹三端即使取得相同文件，也会因第 50 行 Python 语法错误被拒绝；
#23 允许日历生成时间不同，但会议开始时间变化会被报告。

## 单独记录一次复测

```bash
export TB_ROUND=tb-v1
./examples/terminal_bench/tasks/5/test.sh
./examples/terminal_bench/tasks/5/verify.sh
python3 -B examples/terminal_bench/status.py --round "$TB_ROUND" --update
```

各组使用同一 `TB_ROUND` 和二进制。`--watch` 可替代 `--update` 持续刷新（需
`watchfiles`）。每题选一种模式，三端使用相同输入。报告的 `tb-round` 区块按题号统计；
每题只列 `summary.json` 最近更新的一次三端尝试，即使失败或未完成也不回退。
历史记录仍可用 `--record` 核查。新一轮请更换标签。复测记录不参与默认轮的累计计时。

## 本地题面与轨迹

常规题目的 `trajectories/` 各有 5 条轨迹，#13 仅有 1 条独立探针。
#26 只保留题号，不提供轨迹，`prepare` 会明确显示跳过。
无需下载轨迹或验收脚本。镜像拉取和构建依赖仍可能需要网络。

- `task.md`：默认输入的题面。
- `manifest.json`：按回放顺序列出每条轨迹的原始摘要、快照摘要及调用数。
- `<trial>/replay.json`：回放快照，保留全部工具调用、等待时间、轮次和同步边界。
  已将终端观察替换为相同类型的提示符，不包含完整终端输出或模型分析。
- `verifier.py.txt`：历史独立解法记录用的[上游文件](https://github.com/harbor-framework/terminal-bench-2/tree/69671fbaac6d67a7ef0dfec016cc38a64ef7a77c)，不参与回放。
- `task.json` 的 `shared_inputs` 按文件名和 SHA-256 声明回放所需的只读输入，
  例如 [#7 的编译脚本](7/trajectories/build-pyknotid.sh)。修订版快照的原摘要见 `original_snapshot_sha256`。

轨迹来自 [Terminus-2 固定版本](https://huggingface.co/datasets/harborframework/terminal-bench-2-leaderboard/tree/572b2614be2c0cb2527e14f5b1e4026f1072e6c1/submissions/terminal-bench/2.0/terminus-2__AfterQuery-GPT-OSS-20B/new-s30-k5-dragon)
（Apache-2.0）。`snapshot.py` 仅用于维护：从本地 `<trial>/trajectory.json`
重新生成原始快照，校验源文件摘要、调用和同步边界。重新生成会覆盖本地修订。
原始文件不入库。日常使用只需校验随附快照，缺失或摘要不符会报错，不联网修复：

```bash
for script in examples/terminal_bench/tasks/[0-9]*/test.sh; do "$script" prepare || exit 1; done
```

默认轨迹取自 `task.json` 中的 `trial`。
#54 默认使用 `e9WpQpF`，避开会终止 Python 回放器的 `DcSVG3z`；#55 使用
`b4QvefW`，它在本地写入 `main.rs` 并尝试两种编译器，不依赖在线搜索。
校验摘要只能确认来源，运行前仍需审阅每条轨迹。

新增 `tasks/<题号>/task.json` 后运行 `python3 examples/terminal_bench/tasks/index.py` 补齐脚本入口。用
`python3 examples/terminal_bench/tasks/index.py --check` 检查题号和脚本，无需启动容器。

离线回归测试（临时目录与桩执行器，不启动容器或下载）：

```bash
python3 -B examples/terminal_bench/tasks/test_entry.py
python3 -B examples/terminal_bench/tasks/test_verify.py
python3 -B examples/terminal_bench/test_run.py
```
