---
description: 在 Linux 或 Apple Silicon macOS 上安装 pVisor，在独立虚拟机中运行 Alpine 容器。
---

# 运行你的第一个容器 {#container-quickstart}

在独立虚拟机里运行 Alpine，让它在终端输出 `hello`。
无需 Docker 守护进程、模型账号或 API 密钥。

## 开始前 {#prerequisites}

- **Linux x86_64：** `uname -sm` 输出 `Linux x86_64`。运行
  `test -r /dev/kvm && test -w /dev/kvm && echo 'KVM accessible'` 检查访问权限。
  如果没有输出，请先[检查 KVM 权限](installation.md#docker-prerequisites)。在虚拟机内运行还需要开启嵌套虚拟化。
- **Apple Silicon Mac：** `uname -sm` 输出 `Darwin arm64`，且
  `sysctl -n kern.hv_support` 输出 `1`。
- **工具：** 准备 `sh`、`curl`、`tar` 和 `sha256sum` 或 `shasum`，安装时用 `flock` 或 Perl 加锁。
  其他方式见[安装指南](installation.md#install-cli)。
- **网络：** 安装脚本需要访问 GitHub；首次运行会从 Docker Hub 拉取
  `alpine:3.20`，需要留出镜像缓存空间。

## 1. 安装稳定版 CLI {#install-cli}

在普通用户终端执行以下命令。它会运行项目的 [Shell 安装脚本](https://github.com/DeepLinkNext/pVisor/blob/main/scripts/install.sh)。
如果想先查看脚本内容，去掉末尾的 `| sh`。

```sh
curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install.sh | sh
```

等到终端显示 `Installed pVisor`、版本号和安装目录。如果没看到这行提示，先停下来检查能否访问 GitHub。

## 2. 检查已安装的 CLI {#check-vm}

在当前终端选用刚安装的稳定版。安装脚本不修改 Shell 启动文件，新开终端后请重复这一步。

```sh
export PATH="$HOME/.local/share/pvisor/cli/current/bin:$PATH"
command -v pvisor
pvisor --version
```

第一行路径应以 `cli/current/bin/pvisor` 结尾，第二行显示刚安装的版本。
如果不符，请先[核对安装路径](installation.md#shell-installer)。这个示例无需 `doctor` 命令。

## 3. 运行 Alpine 并看到 `hello` {#run-container}

```sh
pvisor run --rm --network none alpine:3.20 echo hello
```

如果终端先显示镜像下载日志，等它结束，随后应看到：

```text
hello
```

这行输出来自容器。`--rm` 会在退出后删除容器，已下载的镜像仍保留在缓存中。
镜像由宿主拉取，客户机启动后不联网。

拉取失败时检查 Docker Hub 连通性与磁盘空间。如果 `Pull complete` 之后出现 `VM failed to start`，
请在当前终端[检查虚拟化权限](installation.md#docker-prerequisites)，再查阅 [VM 排查说明](../guides/executors/vm.md)。

## 下一步 {#next-steps}

看到 `hello` 说明客户机已启动，还没有验证应用的挂载、网络或性能。

- **继续用稳定版：** [在同一台 VM 里执行两条命令](first-run.md#docker-exec)。
- **换成自己的镜像：** 核对[支持的参数](../reference/cli.md#container-commands)和[客户机能访问的资源](../security/executor-boundaries.md)。
- **审阅改动：** 先看<a href="../#staged-task-demo">浏览器模拟</a>。要在本机走完审阅流程，请先[核对 CLI 选项](installation.md#verify-installation)。稳定版 `0.4.0` 缺少 `review --files` 和 `drop -i`。
