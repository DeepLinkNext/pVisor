# pVisor Examples

第一次使用？先[用 OCI 镜像启动独立 VM](../docs/src/zh/start/container-quickstart.md)，再试[在 VM 中执行 Agent 工具](../docs/src/zh/start/infrastructure.md)。以下示例分别验证文件、网络和模型调用行为，不要求先运行完整的 Agent。

每个 `run.sh` 管理自己的 `.work/`、运行产品命令、直接打印生成的文件与报告。
运行后可继续检查 `.work/`。这里不拥有产品实现；pVisor 的行为以文档站和对应 crate 为准。

## pVisor

| 示例 | 指标 |
|---|---|
| [1.1 文件系统隔离](pvisor/01-filesystem-isolation) | lower 值、upper 文件数、Bundle changes |
| [1.2 changeset 管理](pvisor/02-changeset-management) | review/apply/drop 文件数 |
| [1.3 pVisor 网络边界](pvisor/03-network-isolation) | 允许和拒绝指定目标，以及直连与代理访问的区别 |
| [1.4 Gateway 转发与管控 LLM](pvisor/04-gateway-llm-control) | upstream POST、sink requests、无本地对话记录 |

## Run

```bash
mise run examples
```

这些入口统一增量编译并使用 release targets，之后复用 Cargo 缓存。需要
macOS/Linux、Cargo、Python 3、`jq`、`awk`、`curl` 和常见 POSIX 工具；
Host 暂存示例仅支持 Linux，需要 FUSE3。

## Links

- [Reproducible examples](../docs/src/zh/community/examples.md)
- [pVisor get started](../docs/src/en/start/first-run.md)

## 工具执行接入示例

[System Bench](system-bench/) 在同一个 Ubuntu 工具链镜像中独立构建和测试 C、C++、Go、Rust、Java、Node.js 项目，也可在同一实例中连续执行。

[SWE-bench Verified 三端复验](swe-bench/) 按题号回放 50 条真实 Bash 轨迹，对照逐步退出码和最终补丁。

[Agent 轨迹回放样本](agent-replay/) 按题号回放 14 条 AgentBRANE、SWE-rebench 和
Open-SWE-Traces 轨迹，对照 Docker 与 Linux FW 的逐步退出码和最终补丁。独立运行，
不加入 `mise run examples`。

[Terminal-Bench 三端复验](terminal_bench/) 在 Docker、Linux FW 和 RNGK 上运行同一输入。
可[按题号测试](terminal_bench/tasks/)、[回放轨迹](terminal_bench/replay/)或查看
[三端报告](terminal_bench/terminal-bench-single.md)。独立运行，不加入 `mise run examples`。

[07-vm-task](pvisor/07-vm-task) 以调用脚本和 CLI 适配函数执行 `qutebrowser-667` SWE 工具片段，
自动准备任务镜像、应用候选补丁，并收集两次原始工具调用的反馈与执行记录。需要安装 pVisor、Linux/KVM 及节点权限；
真实框架集成待补充。不需要源码编译。独立运行，不加入 `mise run examples` 场景集合。
