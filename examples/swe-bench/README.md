# SWE-bench Verified 三端验证集 v1

[固定清单](cohort.csv) 选取 50 个不同任务，覆盖 12 个仓库、10 个模型。
目标是让 Docker、Linux FW 和 RNGK 重放同一组命令，定位首次执行差异，而非估计模型通过率。
前 6 行覆盖全部长度与解题结果组合，可先做小规模复验。

## 按题号复验

在仓库根目录执行。准备和验收只需要 Python 3.10+。三端执行使用 Linux x86-64、
Docker、可访问的 `/dev/kvm` 和包含 Linux FW、RNGK 的 pVisor。默认使用
`target/debug/pvisor`，可通过 `PVISOR_BIN` 指定编译好的二进制。

```bash
./examples/swe-bench/tasks/1/test.sh prepare  # 离线校验输入
mise run build
./examples/swe-bench/tasks/1/test.sh          # Docker → Linux FW → RNGK，随后验收
./examples/swe-bench/tasks/1/verify.sh        # 只读最近一次三端尝试
python3 -B examples/swe-bench/status.py       # 查看 50 题的状态
```

`test.sh docker`、`test.sh linux-fw`、`test.sh rngk` 只跑一端，不计入三端结果。
`verify.sh --record <目录>` 可指定 `test.sh` 打印的 `tasks/<题号>/.work/all-*`。
不拼接不同轮次，不用旧成功覆盖新失败。`verify.sh --strict` 还要求每一步的合并输出
逐字节一致；时间、临时路径和文件元数据等也会触发差异。

每题的 `task.json` 固定 Docker Hub 的 Linux/amd64 manifest 摘要和本地
`replay.json` 的 SHA-256。镜像是采集清单时解析的版本，不能证明与最初录制时相同。
两种运行时分别按同一摘要使用镜像，首次拉取需要联网和较大磁盘空间，镜像缓存会保留。
**运行前审阅轨迹**，只在隔离的测试机器上运行；不要在宿主执行轨迹命令。
运行时每端使用新容器、2 CPU、4 GiB 内存、`--network none`，
只读挂载本题输入和执行脚本，不提供宿主凭据、工作树或 Docker socket。

每个调用从 `/testbed` 启动新的 `bash -c`，共享题内文件系统，单步限时 60 秒。
同轮多调用按记录顺序串行执行。`summary.json` 保存镜像、输入、运行器摘要和各端耗时、
退出码；各端 `.log` 的 `SWE:` 行保存调用 ID、退出码、耗时、合并输出摘要及前 2 KiB。
日志可能含不可信内容。总耗时包含容器启动和可能的拉取时间，不能当作纯执行性能。

默认通过要求三端完整退出、调用 ID 顺序完整、逐步退出码相同、末次提交和
`git diff --binary HEAD --` 都成功且各自输出摘要三端一致。后者不覆盖未跟踪文件。
报告中的 `first_exit_difference`、`first_output_difference` 从 1 开始，
最后两步为提交和额外的 Git 检查。`docker_vs_history` 只提示历史返回码差异。
返回码 0 表示一致（单端时仅表示执行完整），1 表示失败或差异，2 表示参数错误或没有记录。
**一致不等于解题成功**，未运行官方评分。

## 第 1 题目录回归

先用 `docker pull` 和 `pvisor image pull` 拉取 `tasks/1/task.json` 的 `image`，
再运行 `python3 -B examples/swe-bench/check_directory.py`。这项独立检查使用缓存的
Flask 镜像，不执行 Agent 轨迹、不写三端报告。它检查 `getdents64` 在只读镜像目录、
新建空目录和多页可写目录中的点项、inode、续读和回绕，并校验 4 KiB 分配模型下的
`st_blocks`。可传 `docker`、`linux-fw` 或 `rngk` 单独排查。其他块分配策略的
Docker 存储驱动可能报告不同数值。

## 重建采样清单

在仓库根目录使用 Git 和 Python 3.10+。数据来自
[第三方 mini-SWE-agent 轨迹汇总](https://huggingface.co/datasets/tarsur385/swebench-verified-trajectories/tree/773748a7c1222e8a642a7059821498e14293562a)，
不是 SWE-bench 官方发布的模型评分。首次下载需要网络，已有本地数据仓库时可跳过克隆。

```bash
cd examples/swe-bench
git clone https://huggingface.co/datasets/tarsur385/swebench-verified-trajectories .work/source
git -C .work/source checkout --detach 773748a7c1222e8a642a7059821498e14293562a
python3 cohort.py .work/source
cmp cohort.csv .work/verified/cohort.csv
python3 -B -m unittest discover -v
```

脚本按固定 Git 树逐文件核对 blob，保留入选原件的 SHA-256。原件路径为
`swebench_verified_raw/<model>/<instance>/<instance>.traj.json`。
输出在 `.work/verified/`；重建不覆盖入库清单。`cmp` 不一致时不要混用两版输入。

## 分类与采样

- 总计 5,000 条。`excluded.csv` 记录 54 条非 Submitted、91 条非标准末次提交、
  48 条缺返回码和 2 条无效调用。`classified.csv` 记录其余 4,805 条。
- 只匹配 Bash 参数，不从题面、推理文本或终端输出推断行为。`search`、`edit`、`fs`、`index`
  分别提示检索、编辑、文件操作、Git 索引或工作树操作；`tests`、`process`、`database`、`temp`
  提示测试、子进程、数据库、临时路径；`pipe`、`heredoc` 提示 Shell 语法。
  这些是可重叠的文本特征，不证明操作成功或发生了相应系统调用。
  `batch` 表示单轮多调用，`all_zero` / `nonzero` 取自配对的历史返回码。
- 排除疑似下载或安装（`download`）、疑似结构化参数碎片（`fragment`）及不同命令不足半数
  （`loop`）后剩 **597** 条。过滤是为减少离线环境差异，不是安全审查。
- 按有返回码的调用数分短（1–15）、中（16–40）、长（41 及以上），循环取样，
  交替选取源数据 `resolved` 为真和假的轨迹。每题只取一条，先补尚未覆盖且候选稀少的仓库，
  再平衡仓库和模型计数，优先补齐未覆盖和不足三次的标签，最后按 SHA-256 排序打破平局。
  三档各 17、17、16 条；解出和未解出各 25 条。这是覆盖导向的集合，不代表原始频率。

## 对照输入

`.work/verified/inputs.jsonl` 每行对应清单一行，题号从 1 开始。
本地 `replay.json` 提取其中的 `environment`、有序 `actions`（原消息下标
`turn`、调用 `id`、`command`、历史 `exit`）和独立的 `submit`。末次提交没有配对返回码，
不补零。共 1,632 次有反馈的调用，160 次非零；非零本身不判失败。

入选记录为 mini-SWE-agent 2.1.0、Docent 扁平工具格式，使用本目录的 `guest.py`，
不修改要求 2.4.6 的 `pvisor-replay` 适配器。原始 `environment.image` 只用于核对来源，
不会用 `:latest` 启动容器。
