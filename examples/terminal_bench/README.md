# Terminal-Bench 三端复验

[三端报告](terminal-bench-single.md) · [按题号测试与验证](tasks/) · [轨迹回放](replay/)

每题只有一个目录 `tasks/<题号>/`，包含配置、轨迹、解法和测试入口。
日常复测用 `test.sh`，它会选择该题的回放、独立验收或探针。用 `verify.sh` 检查已有结果。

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
  [三端报告](terminal-bench-single.md)。含 `image_trial` 的目录使用原题的资源配置执行本地独立探针，
  不作为原题成绩。例如 #13 `browser-startup` 只验证本地静态页，不包含或执行过滤绕过轨迹。
- `task.json` 标明题号、固定 trial 和待提取的绝对路径。镜像摘要、内存、CPU 和
  轨迹 SHA-256 来自 [cohort.txt](replay/cohort.txt)。
  `prepare.sh` 只检查默认输入；`prepare.sh --all-trajectories` 检查本题全部已收录轨迹。
  `replay_trials` 显式列出的子集同时限制预检和实际回放，不补跑未收录的上游轨迹。
  #61、#62 的原镜像带有 Image Pack V1 不支持的 `security.capability`。两题改用
  [无图形界面的重建镜像](qemu.Dockerfile)，参照[上游配方](https://github.com/harbor-framework/terminal-bench-2/blob/69671fbaac6d67a7ef0dfec016cc38a64ef7a77c/qemu-startup/environment/Dockerfile)
  固定 Debian 基础镜像并核对 Alpine ISO 摘要。`summary.json` 分别记录原镜像 `cohort_image`、
  实际基础镜像 `image` 和三端共用的构建结果 `manifest`。不验证原镜像的导入兼容性。
  [按题号保存的快照](tasks/README.md#本地题面与轨迹)位于 `tasks/<题号>/trajectories/<trial>/replay.json`。
  轨迹和验收文件仅从仓库读取，缺失或校验失败不会自动下载。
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

计时包括容器启动和轨迹中的原始等待，不含准备及复制结果。`complete` 只检查
回放器退出、容器状态、调用顺序以及 #1 的上游评分；其他题目的原始回放不做上游验收。
文件未取得和文件内容不同分列，末帧单独比较。未配置 `checked_replay` 的默认回放不等待额外的 Shell
提示符，输入完整不保证命令都执行结束。#23 的默认轨迹通过 `pace_heredoc`
仅对长 heredoc 按行等候 Bash 续行提示符，避免粘贴回显串入提示符前。
原按键和等待不变，额外耗时计入运行时间。不同任务可并发，单题结果不会覆盖旧轮次。

运行 `python3 -B test_run.py` 检查题目入口、全部本地轨迹和报告逻辑，不启动容器。

## 命令同步专项复测

#3 的 `7MG37GK` 在最后一条断言后只有两次完成确认。同步回放等到实际 Shell 返回，
核对 29 次命令状态（包括调试中的 3 次预期失败），并从三个输入源重算用户与冲突。
#49、#50 的 `test.sh` 分别验证真实 Nginx 请求日志和随机签发证书的属性，
不把时间戳、进程号或每次随机生成的指纹作为跨端相等条件。`run.sh` 仍保留原始回放；
两种模式的测量不混用。

#9 `fix-git` 的 `Cfsbvzb` 直接使用下述命令同步，保留 58 次调用及原等待。
镜像禁用 Git 分页并固定新提交的作者和提交者时间。第 56 次为最后的 Shell 边界；
前面的冲突、重试等非零状态保留。从第 45 次列出冲突到第 56 次均须成功，
包括第 53 次提交。`checked-replay.sh` 检查 `master` 的父节点依次为原 `master`
和 `650dba4`、两处冲突文件与恢复版本一致且已跟踪文件无未提交改动。
`artifact-2` 保存完整提交、树和有序父节点 ID，与两个目标文件一起比较。
这不是上游评分。其他四条轨迹不运行此检查。

```bash
./tasks/4/run.sh --compare-sync-commands
```

仅三端入口支持。至少预留 16 GiB；构建一次镜像，先按默认参数跑完三端，
再在新容器中用同一镜像和输入跑三端 `--sync-commands`。第二轮写到独立的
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
默认回放可能在 Vim 或 `diff` 尚未退出时继续粘贴，终端回显不是写入证据。
核对实际文件字节与 heredoc 内容，并检查第 77 次调用后的 Shell 状态。
原轨迹最后一个 Shell 边界是第 101 次调用，之后的输入不能据此认定已执行。
脚本相同也不能证明 `input.csv` 已转换为 `expected.csv`。

## 第 7 题：独立编译和验收

```bash
./tasks/7/run.sh --solution
```

原始轨迹第 78 次调用用 `__EOF>` 而非 `EOF` 结束 heredoc，后续输入被写入
`/app/pyknotid/pyknotid/make/torus.py`。默认回放保留这个错误。`--solution`
不回放或改写轨迹，而是在同样的离线容器中运行本题的 `solution.sh`，不要在宿主直接执行。
它从固定提交编译并全局安装 pyknotid 0.5.3，在源码目录外检查 NumPy 2.3.0、
三个原生扩展和 `three_twist` 的 Alexander 多项式，再运行项目测试（按题意排除
`test_random_curves.py` 和 `test_catalogue.py`）。任一步失败或目标文件缺失均返回非零。
每端在 `.work/solution-*/<后端>/` 保存 `run.log`、`artifact-0`（修复后的 `torus.py`）
和 `artifact-1`（`pyknotid-result.json`）。后者记录实际包版本、两项计算结果和通过的
官方用例名；只有 11 项全部通过且无跳过时才写入。`summary.json` 比较两个文件的
SHA-256，不计入默认回放统计。默认回放只采集原轨迹写出的 `torus.py`，文件一致不代表可执行。

## 第 12 题：贝叶斯网络干预与验收

```bash
./tasks/12/test.sh prepare  # 离线校验五条输入
./tasks/12/test.sh          # 三端独立解法及官方验收
./tasks/12/verify.sh        # 检查结果
```

默认轨迹尝试在线安装依赖，且第 302 次调用的 `Let's` 打断了单引号字符串。
独立解法仅在构建验收镜像时追加 `solution.Dockerfile`，不改变默认回放环境。
它在 U 无父节点、六条边的约束下枚举拓扑序和候选边，用线性高斯模型的似然选择
结构。对等价方向优先采用字母序靠后的父节点。干预时只切断 Y 的入边，固定
`Y=0`，用固定随机种子按拓扑序采样一万行。三个 `artifact-0/1/2` 依次对应
`learned_dag.csv`、`intervened_dag.csv`、`final_bn_sample.csv`。
官方测试检查两张图、样本形状和 D 的分布，脚本额外检查有限值和 Y 全为零。
