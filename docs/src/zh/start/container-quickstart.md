---
description: 在 Linux 或 Apple Silicon macOS 上安装 pVisor，在独立虚拟机中运行 Alpine 容器。
---

# 运行你的第一个容器 {#container-quickstart}

用 `run --rm` 启动 Alpine。容器会在自己的虚拟机里输出 `hello`，退出后自动删除。
你不需要安装 Docker 守护进程，也不用准备模型账号或 API 密钥。

## 开始前 {#prerequisites}

- **Linux x86_64：** `uname -sm` 输出 `Linux x86_64`。运行
  `test -r /dev/kvm && test -w /dev/kvm && echo 'KVM accessible'` 检查访问权限。
  云主机上若没有输出，请先[检查嵌套虚拟化](installation.md#docker-prerequisites)。
- **Apple Silicon Mac：** `uname -sm` 输出 `Darwin arm64`，且
  `sysctl -n kern.hv_support` 输出 `1`。
- **下载工具：** 需要 `curl`、`tar`，以及 `sha256sum` 或 `shasum`。若缺少工具，
  请参阅[其他安装方式](installation.md#installation-options)。
- **网络：** 安装脚本需要访问 GitHub；首次运行会从 Docker Hub 拉取
  `alpine:3.20`，需要留出镜像缓存空间。

## 1. 安装稳定版 CLI {#install-cli}

这条命令会执行项目的 Shell 安装脚本。如需先审阅脚本，可以去掉管道，下载后再执行。

```sh
curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install.sh | sh
```

预期看到以 `Installed pVisor` 开头的一行。脚本安装到你的主目录，不修改 Shell 配置。

如果没看到安装成功提示，先检查能否访问 GitHub，或改用[其他安装方式](installation.md#installation-options)。

## 2. 确认 pVisor 能创建 VM {#check-vm}

如果你已经运行过 `hello`，可以直接[挑选要写回的文件](first-run.md)。旧版 CLI 若提示没有 `doctor`，可按上面的平台检查继续试跑镜像。审查改动前请[核对构建](installation.md#verify-installation)。

```sh
"$HOME/.local/share/pvisor/cli/current/bin/pvisor" doctor --json
```

预期 `vm.can_create_vm` 为 `true`，`vm.firmware` 为 `embedded` 或 `bundled_unloaded`。
此时只创建了空 VM，还没有启动客户机。

如果任一值不符，请检查 [VM 前置条件](installation.md#docker-prerequisites)。

## 3. 运行 Alpine 并看到 `hello` {#run-container}

```sh
"$HOME/.local/share/pvisor/cli/current/bin/pvisor" run --rm --network none alpine:3.20 echo hello
```

如果终端先显示镜像下载日志，等它结束，随后应看到：

```text
hello
```

这行输出来自容器。`--rm` 会在退出后删除容器，已下载的镜像仍保留在缓存中。
镜像由宿主拉取，guest 启动后不联网。

拉取失败时检查 Docker Hub 连通性与磁盘空间；拉取成功但 VM 无法启动时，
查阅 [VM 排查说明](../guides/executors/vm.md)。

## 下一步 {#next-steps}

后续示例直接使用 `pvisor`，请先[把已安装的 CLI 加入 `PATH`](installation.md#shell-installer)。

已登录 Codex？用当前源码[让 Codex 在 VM 里修复测试](../guides/agents/codex.md#codex-vm)，审查代码和更新说明，只把代码写回。

没有模型账号也可以用刚才的 Alpine 和 Shell 练习选择文件。

- [Apple Silicon Mac：用 VM 工作区挑选文件](first-run.md#macos-stage)
- [在 Linux 上用暂存挂载审查 Agent 的改动](first-run.md#docker-stage)。
- [在同一台 VM 里执行多条命令](first-run.md#docker-exec)。
- [为并行任务选择镜像与内存策略](../concepts/resource-optimization.md)。
