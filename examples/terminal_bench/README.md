# Terminal-Bench 三端复验

在 Linux x86-64/KVM 上使用 Python 3.11+、Bash、GNU `timeout`、`curl`、Docker
和 `skopeo`。从仓库根目录开始：

```bash
mise run build
cd examples/terminal_bench
./regex-log/prepare.sh
./regex-log/run.sh
python3 -B status.py
```

`run.sh` 默认使用本次构建的 `target/debug/pvisor`，可用 `PVISOR_BIN` 指定其他
可执行文件。每题单独构建一次 OCI 镜像，导入 Docker，核对层、工作目录、用户和
环境变量，然后按 Docker → Linux FW → RNGK 顺序运行。没有强制 WAL、提示符同步、
缩短等待或性能调优。单独运行 `./regex-log/docker.sh`、`./regex-log/linux-fw.sh`、
`./regex-log/rngk.sh` 时各自准备镜像，不应把不同构建当作同一轮。

## 输入和隔离

- 目录对应[历史报告](../../terminal-bench-single.md)中 43 个有实测记录的题号及
  #60（当时仅尝试准备）。#13 `browser-startup` 只执行自编的本地静态页验证，
  使用原镜像，不包含或执行过滤绕过轨迹，也不作为原题成绩。
- `task.json` 标明题号、固定 trial 和待提取的绝对路径。镜像摘要、内存、CPU 和
  轨迹 SHA-256 来自 [cohort.txt](../pvisor/09-trajectory-replay/cohort.txt)。
  `prepare.sh` 只准备并检查输入。首次缺少 `trajectory.json` 时从固定的公开
  [Terminus-2 提交](https://huggingface.co/datasets/harborframework/terminal-bench-2-leaderboard/tree/572b2614be2c0cb2527e14f5b1e4026f1072e6c1)
  下载到本题目录，之后复用。原始记录含完整终端内容，只在本地存储，不随 Git
  发布。已存在但校验失败的文件不会被覆盖。#1 同时校验上游 `test_outputs.py`。
- 运行前审阅输入。准备阶段需要网络；`tools.Dockerfile` 补齐回放工具，部分题目
  还会执行本题的 `prepare.Dockerfile`。不在镜像构建上下文中放入轨迹。
  运行阶段只挂载本轮输入副本（只读），使用 `--network none`。不要给容器
  额外权限、宿主凭据或 Docker socket。每题至少需要 12 GiB 剩余磁盘，大镜像
  如 #60 需要更多；并发时需另外预留其他运行的空间。

## 结果

每次运行独立保存在 `<题目>/.work/run-*/`。`summary.json` 记录构建、输入摘要、
实测秒数、调用数、退出码、目标文件摘要和复制错误。后端目录保留运行日志、
容器状态、`replay.json` 和不超过 1 MiB 的产物。`status.py` 只展示每题最近
一次三端尝试，`unfinished` 可能是运行中或被中断，不能视为通过。

计时包括容器启动和轨迹中的原始等待，不含准备及复制结果。`complete` 只检查
回放器退出、容器状态、调用顺序以及 #1 的上游评分；其他题目不做上游验收。
文件未取得和文件内容不同分列，末帧单独比较。默认模式不等待额外的 Shell
提示符，输入完整不保证命令都执行结束。不同任务可并发，单题结果不会覆盖旧轮次。

运行 `python3 -B test_run.py` 检查题目入口、已缓存的轨迹和报告逻辑，不启动容器。
