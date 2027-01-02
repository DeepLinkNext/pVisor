# Agent 轨迹：按题号测试

目录名是题号，不补零。每题的 `task.json`、`replay.json`、原始轨迹和 `.work/`
结果都在同一目录。`test.sh` 运行测试，`verify.sh` **只读取结果，不执行被测代码**。

## 先跑一题，再验证

从仓库根目录执行。运行容器需要 Linux x86-64、可用的 `/dev/kvm`、Docker、
Bash、GNU `timeout`、Python 3.10+。如只验证已有结果，无需编译、联网或启动 Docker。

```bash
mise run build
./examples/agent-replay/tasks/1/test.sh
./examples/agent-replay/tasks/1/verify.sh
```

默认使用 `target/debug/pvisor`，可用 `PVISOR_BIN` 指定二进制。两端入口依次启动
Docker 和 Linux FW。

## 每题一种模式

```bash
./examples/agent-replay/tasks/1/test.sh prepare  # 只校验本题本地输入
./examples/agent-replay/tasks/1/test.sh          # 两端运行
./examples/agent-replay/tasks/1/test.sh docker   # 单端调试，不计入两端报告
```

- `test.sh [all|docker|linux-fw|prepare]` 选择一种模式。
- 每次运行打印结果目录。查看其中的 `summary.json` 和各端 `.log`。
- 不要在宿主直接执行 `replay.json` 或原始轨迹中的命令。

## 题号

| 题号 | ID | 集合 | 动作数 |
|---|---|---|---|
| 1 | `brane-claude-sympy-20590` | AgentBRANE | 5 |
| 2 | `brane-codex-sympy-15345` | AgentBRANE | 4 |
| 3 | `brane-pi-django-11815` | AgentBRANE | 3 |
| 4 | `rebench-claude-qwenpaw-3278` | SWE-rebench | 11 |
| 5 | `rebench-codex-anyio-1134` | SWE-rebench | 15 |
| 6 | `rebench-swelike-vera-662` | SWE-rebench | 20 |
| 7 | `rebench-go-gentle-ai-595` | SWE-rebench | 21 |
| 8 | `rebench-java-arcadedb-4281` | SWE-rebench | 15 |
| 9 | `rebench-python-nanobot-4048` | SWE-rebench | 27 |
| 10 | `openswe-claude-h5netcdf-218` | Open-SWE-Traces | 15 |
| 11 | `openswe-opencode-odxtools-50` | Open-SWE-Traces | 15 |
| 12 | `openswe-openhands-tappy-69` | Open-SWE-Traces | 14 |
| 13 | `openswe-sweagent-pyjwt-875` | Open-SWE-Traces | 19 |
| 14 | `openswe-miniswe-pyjwt-552` | Open-SWE-Traces | 15 |
