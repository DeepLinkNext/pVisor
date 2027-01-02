# Agent 轨迹回放样本

这 14 题来自 2026-12-26 的兼容性复测：AgentBRANE SWE-bench Lite 原生轨迹、
SWE-rebench leaderboard，以及 NVIDIA Open-SWE-Traces。目标是让 Docker 和
pVisor Linux FW 重放同一组已规范化的工具调用，对照逐步退出码和最终
`git diff --binary HEAD --`，不是估计模型通过率。

本集合独立运行，不加入 `mise run examples`。RNGK 未纳入这轮样本。

## 按题号复验

在仓库根目录执行。准备和验收只需要 Python 3.10+。两端执行使用 Linux x86-64、
Docker、可访问的 `/dev/kvm` 和包含 Linux FW 的 pVisor。默认使用
`target/debug/pvisor`，可通过 `PVISOR_BIN` 指定编译好的二进制。

```bash
./examples/agent-replay/tasks/1/test.sh prepare  # 离线校验输入
mise run build
./examples/agent-replay/tasks/1/test.sh          # Docker → Linux FW，随后验收
./examples/agent-replay/tasks/1/verify.sh        # 只读最近一次两端尝试
python3 -B examples/agent-replay/status.py       # 查看 14 题的状态
python3 -B examples/agent-replay/extract.py      # 从原轨迹重建计划并核对
python3 -B -m unittest discover -s examples/agent-replay -v
```

`test.sh docker`、`test.sh linux-fw` 只跑一端，不计入两端结果。
`verify.sh --record <目录>` 可指定 `test.sh` 打印的 `tasks/<题号>/.work/all-*`。
不拼接不同轮次，不用旧成功覆盖新失败。`verify.sh --strict` 还要求每一步的合并输出
逐字节一致；时间、临时路径和文件元数据等也会触发差异。

每题的 `task.json` 固定 Docker Hub 的 Linux/amd64 manifest 摘要、本地
`replay.json` 和原始轨迹 `source.json` / `source.jsonl` 的 SHA-256。镜像是采集时
解析的版本，不能证明与最初录制时相同。两种运行时分别按同一摘要使用镜像，首次拉取
需要联网和较大磁盘空间，镜像缓存会保留。**运行前审阅轨迹**，只在隔离的测试机器上
运行；不要在宿主执行轨迹命令。运行时每端使用新容器、2 CPU、4 GiB 内存、
`--network none`，只读挂载本题输入和执行脚本，不提供宿主凭据、工作树或 Docker socket。
可用内存低于 6 GiB 时会等待，避免并行占满机器。

每个调用在解析后的工作目录启动新的 `bash -lc`。若镜像提供 conda，会先激活
`testbed`。单步限时 90 秒。计划中的工作目录若不存在，会回退到镜像内实际仓库路径，
并把命令和编辑路径中的原前缀改写到该目录。Java 镜像没有 `python3` 时，编辑步骤改用
Perl。`summary.json` 保存镜像、输入、运行器摘要和各端耗时、退出码；各端 `.log` 的
`STEP:` 行保存调用 ID、退出码、耗时、合并输出摘要及前 2 KiB。日志可能含不可信内容。
总耗时包含容器启动和可能的拉取时间，不能当作纯执行性能。

默认通过要求两端完整退出、调用 ID 顺序完整、逐步退出码相同，且
`git diff --binary HEAD --` 成功、输出摘要两端一致。后者不覆盖未跟踪文件。
报告中的 `first_exit_difference`、`first_output_difference` 从 1 开始，最后一步为
额外的 Git 检查。返回码 0 表示一致（单端时仅表示执行完整），1 表示失败或差异，
2 表示参数错误或没有记录。**一致不等于解题成功**，未运行官方评分。

## 样本来源

| 题号 | 集合 | 轨迹 |
|---|---|---|
| 1–3 | AgentBRANE SWE-bench Lite | Claude Code、Codex exec JSONL、Pi |
| 4–9 | SWE-rebench leaderboard | Claude Code、Codex、swelike，以及 Go / Java / Python 多语言题 |
| 10–14 | NVIDIA Open-SWE-Traces | Claude Code、OpenCode、OpenHands、SWE-agent、mini-SWE-agent |

原始轨迹保存在各题目录。`extract.py` 按采集时的规则把它们规范化为
`replay.json`：Bash / 编辑 / 写入进入回放，读文件等无补丁工具记为 `skip`。
Codex 的 `file_change` 没有补丁文本，同样记为 `skip`。Go / Java 多语言镜像在采集时
使用实际可拉取的 `:v0.3.0` 摘要；`replay.json` 仍保留规范化脚本写出的镜像名。

2026-12-26 的复测中，14 题最终 Git 差异两端一致；第 9 题 `nanobot-4048` 第 26 步
Docker 在 90 秒内结束，pVisor Linux FW 超时退出 124。其余输出差异主要来自测试耗时、
目录元数据、`--network none` 下的 DNS 报错文本和对象地址。这些记录说明当时的对照结果，
复测以当前 `verify.sh` 为准。
