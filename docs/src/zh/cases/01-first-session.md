<span id="1-session"></span>

# 1. 运行原生任务

先用熟悉的 shell 命令理解任务。普通 host 运行直接写入当前工作区，网络默认 ambient；想审查后再接受改动，请继续第二章。每条场景独立执行，不依赖上一条生成的任务。

### S-USE-001：最小运行与直接写入

要让可信脚本直接写入工作区，在 `host.toml` 中设置 `run.executor = "host"`，使用 `pvisor run --config host.toml -- COMMAND`。无目标简写 `pvisor -- COMMAND` 使用默认断网的 VM，写入会暂存。

**语义**：命令在当前工作区写入 hello.txt，任务成功完成且没有 staged changeset。

**违反示例**：命令成功但文件写到别处，或出现隐式 stage。

运行与断言：[Scrut S-USE-001](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-USE-001.md)。

<span id="s-use-002-session"></span>

### S-USE-002：查看失败的任务

脚本报错时，先查任务的退出码，不把文件存在当成成功。

**语义**：子命令退出 7，CLI 保留该退出码，记录为 failed。

**违反示例**：退出码被吞掉或 failed 被记录为 completed。

运行与断言：[Scrut S-USE-002](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-USE-002.md)。

### S-USE-003：给长任务设置期限

无人值守任务使用 `--timeout`，避免脚本无限等待。

**语义**：休眠任务被期限中止，Run Bundle 报告 deadline_exceeded。

**违反示例**：任务睡到结束或被记成普通成功。

运行与断言：[Scrut S-USE-003](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-USE-003.md)。

### S-USE-004：把固定参数放进配置

任务稳定后，用显式 `--config` 保存命令和名称；本次 CLI 参数仍可覆盖它。

**语义**：从 TOML 启动的命令被本次 CLI 命令替换，名称被覆盖，捕获输出为 override。

**违反示例**：偷偷读取隐式配置或忽略 CLI 覆盖。

运行与断言：[Scrut S-USE-004](https://github.com/DeepLinkNext/pVisor/blob/main/tests/spec/session/S-USE-004.md)。

[返回学习路线](index.md) · [2. 先审查，再接受文件改动](02-review-and-decide.md)
