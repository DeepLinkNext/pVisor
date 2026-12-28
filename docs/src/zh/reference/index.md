# 命令与场景参考

用 `pvisor run IMAGE` 启动 VM 隔离的容器。根据任务需要保留的内容选择命令：

| 目标 | 命令与规则 |
| --- | --- |
| 执行一次性任务 | [`run --rm`、镜像与网络选项](cli.md#container-commands) |
| 复用运行中的 VM | [`run -d`、`exec`、`logs`、`stop`、`rm`](../start/first-run.md#docker-exec) |
| 查找已停止的容器 | [`ps -a`、名称和 ID](sessions.md) |
| 按需获取镜像内容 | [`image pull --from` 和 Image Pack 来源](shared-image-cache.md#publish-a-local-image) |
| 选择写回项目的改动 | [Linux `:stage` 挂载](cli.md#container-staged-binds)、[`review`、`apply` 和 `drop`](../guides/review-apply.md) |

## 从运行到接受文件

Linux 上的本机工具可用 `@host` 暂存写入，**不启动 VM**。在新目录里逐条执行以下命令，写回前先核对文件和目标。

```bash
pvisor run --name report-demo --network none @host sh -c 'printf proposal > report.txt'
pvisor review report-demo --diff
pvisor inspect --files report-demo -- cat report.txt
pvisor apply report-demo --path report.txt
pvisor rm report-demo
```

在[支持宿主暂存的 Linux](cli.md#run-host-process) 空目录中，容器退出后 `report.txt` 只在暂存区里。`inspect --files` 读的是暂存副本，只有 `apply` 会写回文件。分别检查容器和 `apply` 的[退出码](exit-codes.md)：即使命令成功，写回也可能遇到冲突。不想接收的剩余改动用 `drop` 丢弃，再 `rm`。

## 读取记录与使用协议

`status --json` 提供状态概况；`status --review --json` 提供完整 Run Bundle。自动化先识别格式版本和必需字段，再检查执行状态、实际控制与净文件改动；缺失观察不能当成零或通过。字段与查询分别见 [Run Bundle](run-bundle.md)和[机器可读输出](json-output.md)。

共享镜像缓存的 handle、认证和失败行为遵循[缓存协议](shared-image-cache.md)，与任务的暂存和 apply 生命周期分开。完整机器状态的保存与恢复还需要对应能力；workspace checkpoint 只保存文件提案，不继续旧进程内存，使用前按 [CLI 的 execution checkpoint 契约](cli.md#full-vm-execution-checkpoints)检查支持条件。

## 核对可执行行为

[场景附录](cases.md)保留语义声明与违反示例，并链接 `tests/spec/<feature>/` 中唯一的 Scrut 检查源码。仓库入口 `mise run cases` 执行对应检查。检查成功不等于人工批准，不能因 PASS 改写人工审核账本。

## 场景检查准备

场景附录和 VM 检查共用外部产品 fixture；每条检查使用独立 CASE_ROOT、WS 和显式 SUBJECT_BIN。准备与断言仍需人工审核，摘要审核策略尚待维护者决定。

准备与断言源码：[fixtures/doc.bash](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/fixtures/doc.bash)。
