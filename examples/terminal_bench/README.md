# Terminal-Bench 三端复验

[单轨迹报告](terminal-bench-single.md) · [多轨迹报告](terminal-bench-multi.md) · [按题号测试与验证](tasks/) · [轨迹回放](replay/)

每题只有一个目录 `tasks/<题号>/`，包含配置、轨迹和测试入口。
日常复测用 `test.sh` 回放默认轨迹，#13 仅运行本地探针。`verify.sh` 分别对比 Linux FW、RNGK
与 Docker 的产物、末帧和调用状态。编号题不运行独立解法或官方评分，不向容器提供参考答案。
历史报告保留原统计口径。`replay/` 上游语料 nightly 同样不评分，保留冒烟轨迹的完成确认和输出检查。

在 Linux x86-64/KVM 上使用 Python 3.11+、Bash、GNU `timeout`、Docker
和 `skopeo`。从仓库根目录开始：

```bash
mise run build
cd examples/terminal_bench
./tasks/1/test.sh prepare
./tasks/1/test.sh
./tasks/1/verify.sh
python3 -B status.py
```

执行器默认使用本次构建的 `target/debug/pvisor`，可用 `PVISOR_BIN` 指定其他
可执行文件。每题单独构建一次 OCI 镜像，导入 Docker，核对层、工作目录、用户和
环境变量，然后按 Docker → Linux FW → RNGK 顺序运行。没有全局强制 WAL、提示符同步、
缩短等待或性能调优。单独运行 `./tasks/1/docker.sh`、`./tasks/1/linux-fw.sh`、
`./tasks/1/rngk.sh` 时各自准备镜像，不应把不同构建当作同一轮。

## 输入和隔离

- 目录名与 `task.json` 的 `number` 一致，报告中的题名取自 `trial`。收录轨迹不代表已完成测试，实测情况见
  [三端报告](terminal-bench-single.md)。#13 `browser-startup` 只执行自编的本地静态页验证，
  使用原镜像，不包含或执行过滤绕过轨迹，也不作为原题成绩。
- `task.json` 标明题号、固定 trial 和待提取的绝对路径。镜像摘要、内存、CPU 和
  轨迹 SHA-256 来自 [cohort.txt](replay/cohort.txt)。
  `prepare.sh` 只准备并检查默认输入；`prepare.sh --all-trajectories` 准备本题全部轨迹。
  [按题号保存的快照](tasks/README.md#本地题面与轨迹)位于 `tasks/<题号>/trajectories/<trial>/replay.json`。
  轨迹及辅助输入仅从仓库读取，缺失或校验失败不会自动下载。
  `summary.json` 的 `source_sha256` 是原始记录摘要，`sha256` 是本地回放快照摘要。
- 运行前审阅输入。准备阶段需要网络；`tools.Dockerfile` 补齐回放工具，部分题目
  还会执行本题的 `prepare.Dockerfile`。不在镜像构建上下文中放入轨迹。
  运行阶段只挂载本轮输入副本（只读），使用 `--network none`。不要给容器
  额外权限、宿主凭据或 Docker socket。每题至少需要 12 GiB 剩余磁盘，大镜像
  如 #60 需要更多；并发时需另外预留其他运行的空间。

## 结果

每次运行独立保存在 `tasks/<题号>/.work/` 下。`summary.json` 记录构建、输入摘要、
实测秒数、调用数、退出码、目标文件摘要和复制错误。后端目录保留运行日志、
容器状态、`replay.json` 和未超过 `artifact_limit_mib` 的产物（默认 1 MiB，
#52 为渲染结果保留 64 MiB，#60 为模型保留 32 MiB，#72 为带覆盖率的可执行文件保留 16 MiB）。`status.py` 只展示每题最近
一次三端尝试，`unfinished` 可能是运行中或被中断，不能视为通过。

测试前设置 `export TB_ROUND=tb-v1`，用 `python3 -B status.py --round tb-v1 --update`
刷新本目录的 `terminal-bench-single.md`。仅统计指定轮次每题最近一次三端尝试，
不使用未标记或其他轮次的记录。`--watch` 可替代 `--update` 持续监听（需 `watchfiles`）。
两者均要求指定 `--round` 或设置 `TB_ROUND`，并拒绝混合不同的 pVisor 二进制摘要。
独立解法、批量回放与 A/B 实验的额外同步记录不参与单轨迹汇总。批次用 `verify.sh --record` 核对。

`python3 -B status.py --multi --round tb-multi-256adde0 --update` 从每题最新的三端
`batch-*` 和 #13 的 `run-*` 更新 `terminal-bench-multi.md`。`--watch` 持续刷新。
不从旧批次补齐缺失轨迹；单独执行某条轨迹不会覆盖整批结果。
`multi-retests.json` 按轮次和批次保存人工核对的复测结论；仅更新逐题状态和对应轨迹的对照文字，不改原始指标。

计时包括容器启动和轨迹中的原始等待，不含准备及复制结果。`complete` 只检查
回放器退出、容器状态、调用顺序；带额外检查的回放还要求检查通过并取得指定产物。
文件未取得和文件内容不同分列，末帧单独比较。仅 `sync_trials` 指定的轨迹、
`checked_replay` 和探针默认启用命令同步。输入完整不保证命令都执行结束。#23 的默认轨迹通过 `pace_heredoc`
仅对长 heredoc 按行等候 Bash 续行提示符，避免粘贴回显串入提示符前。
`final_shell_trials` 仅在末批 Bash 输入后等待可验证的新提示符（最多 10 秒），
不在中间的交互程序中等待 Shell；按「尾同步」单独计时。#25 `EeNF35C` 中途 GDB
需要后续输入，不能逐条等待。#76 `ArgctRV` 的最终状态对应 `cat`，不代表被查看的评估脚本成功。
原按键和等待不变，额外耗时计入运行时间。不同任务可并发，单题结果不会覆盖旧轮次。

运行 `python3 -B test_run.py` 检查题目入口、全部本地轨迹和报告逻辑，不启动容器。

## 命令同步专项复测

#9 `fix-git` 的 `Cfsbvzb` 直接使用下述命令同步，保留 58 次调用及原等待。
镜像禁用 Git 分页并固定新提交的作者和提交者时间。第 56 次为最后的 Shell 边界；
前面的冲突、重试等非零状态保留。从第 45 次列出冲突到第 56 次均须成功，
包括第 53 次提交。`checked-replay.sh` 检查 `master` 的父节点依次为原 `master`
和 `650dba4`、两处冲突文件与恢复版本一致且已跟踪文件无未提交改动。
`artifact-2` 保存完整提交、树和有序父节点 ID，与两个目标文件一起比较。
这不是上游评分。其他四条轨迹不运行此检查。

```bash
./tasks/4/run.sh --compare-sync-commands
./tasks/3/run.sh --trial multi-source-data-merger__WF9KSVw
```

仅三端入口支持。至少预留 16 GiB；构建一次镜像，先按默认参数跑完三端，
再在新容器中用同一镜像和输入跑三端 `--sync-commands`。A/B 对照第一轮不使用 `sync_trials`。
第二轮写到独立的
`.work/sync-*/summary.json`，`baseline` 指向第一轮 `run-*`，`selection=sync-commands`
不参与 `status.py` 默认计时。比较每轮自己的 `artifact-*`、`state.json` 和
`replay.json`，不要把两轮的耗时相加。

此模式保留按键和原始等待，在[记录的最后一个 Shell 边界](replay/README.md#prompt-checks-and-offline-tools)
之前及该边界处，额外检查 Bash 是否已处理提交的行。`command_sync_through` 是
记录的边界，`last_shell_call` 是最后实际取得退出状态的调用序号（从 1 起），
`shell_checkpoints` 包括非零状态，`shell_nonzero` 单列其中返回非零的检查点数
（例如 `diff` 发现差异）。续行提示符和任务完成确认不算 Shell 检查点。
`dispatch_only` 统计仅确认发送的非空按键批次。默认回放不采集这些状态，缺失不代表零。
需要给前台程序继续输入的交互轨迹不适合这种模式。

#4 中第 8 和 77 次调用的 heredoc 分别写入 182 B 和 195 B 的 `apply_macros.vim`。
固定等待回放可能在 Vim 或 `diff` 尚未退出时继续粘贴，终端回显不是写入证据。
核对实际文件字节与 heredoc 内容，并检查第 77 次调用后的 Shell 状态。
原轨迹最后一个 Shell 边界是第 101 次调用，之后的输入不能据此认定已执行。
脚本相同也不能证明 `input.csv` 已转换为 `expected.csv`。

## 回放修订

修订按键时保留调用 ID、顺序和等待，`manifest.json` 中 `original_snapshot_sha256`
标识修订前快照。变更轨迹、镜像准备或同步方式后请使用新轮次，不与旧数据合并。

- #3 `WF9KSVw` 使用十六进制预览 Parquet，并明确结束第 41 次 Python 输入。
- #4 `5Zcr5GZ` 修正第 38 次输入的引号，避免把后续命令当成多行字符串。
- #6 `xdGdW5W` 在第 11、14、15 次多行 `python -c` 的闭引号后补换行，
  避免与下一段 Python 或 heredoc 拼接；不固定随机初值，也不修改原计算和断言。
- #7 回放由轨迹调用只读 `build-pyknotid.sh`，修正 `math.gcd`、NumPy 旧别名和
  Planarity 接口，编译并检查三个原生扩展。`3pJT6Uf` 不再用占位实现覆盖 `torus.py`。
- #11、#12、#17 分别在镜像准备阶段预装 R、Python 科学计算包、chess 和无界面 OpenCV。
  #12 `VidtAsZ` 还修正第 302、304、312 次输入的引号、Python 语法和命令边界。
- #19 `EKj8wrJ` 在第 107 次调用的 heredoc 结束符后补换行，避免拼接下一条 `chmod`。
- #55 `jEEKPvr` 第 42 次用十六进制预览 `main_cpp` 的前 64 字节，避免 ELF 控制字节干扰终端；
  `fSyavwK` 第 21 次在最后的 `echo` 后补换行，保留原有未完成解题的说明。
- #68 `RgSkj2T`、`Fhdup8t`、`Pn43XLb` 在离线环境中进入 `/app/MobileSAM` 失败后仍停在
  `/app`。把后续 `grep -R ... ..` 限定为 `grep -r ... /app`，保留预期搜索根且不跟随子目录符号链接，
  避免意外递归到 `/` 和设备文件。按修订快照单独复测。
