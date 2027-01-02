---
description: 在 Linux 或 Apple Silicon macOS 上安装 pVisor CLI，检查镜像容器所需的虚拟化支持。
---

# 安装指南

首次安装，建议先[用稳定版 CLI 运行 Alpine](container-quickstart.md)。
如果要更换安装方式、检查宿主环境或切换构建，请按下方步骤操作。
发布包支持 Linux x86_64 和 Apple Silicon macOS。

Windows x86_64 可从源码构建实验性的 WHP 容器 CLI。固件与宿主机前置条件见 [Windows profile](../reference/platforms.md#windows-startup)。

<a id="1"></a>

## 1. 安装 CLI {#install-cli}

以下方式**任选一种**。无论选择哪种方式，安装后的命令都叫 `pvisor`。

| 需要什么 | 选择哪种方式 |
| --- | --- |
| 不依赖 Python 的稳定版 CLI | [Shell 安装脚本](#shell-installer)或 [Homebrew / 原生归档](#native-downloads) |
| 在独立 Python 环境里安装 | [虚拟环境中的 pip](#pip-install) |
| 使用发行版缺少的功能 | [Nightly 或源码构建](#nightly-source)，然后[核对所需选项](#verify-installation) |

### 用 pip 安装 {#pip-install}

`pvisor-sandbox` 安装的是发行版 CLI，不会构建本地源码。先检查 Python 版本：

```bash
python3 --version
```

应为 3.10 或更新版本。创建专用虚拟环境并安装：

```bash
python3 -m venv ~/.venvs/pvisor &&
source ~/.venvs/pvisor/bin/activate &&
python -m pip install pvisor-sandbox
```

`command -v pvisor` 应指向 `$HOME/.venvs/pvisor/bin/pvisor`。
新开终端后，用 `source ~/.venvs/pvisor/bin/activate` 重新激活环境。
若 `venv` 不可用，先安装操作系统提供的 Python venv 支持。

<a id="2"></a>

## 2. 准备平台环境 {#prepare-environment}

只需完成所选任务对应的一节。运行容器的示例不需要 Host 文件暂存。

### 容器命令：VM 支持 {#docker-prerequisites}

运行下方的 VM 预检前，先[安装 CLI](#install-cli)。Linux x86_64 上检查架构与当前账号的 KVM 权限：

```bash
uname -m
test -r /dev/kvm && test -w /dev/kvm && echo 'KVM accessible'
```

应输出 `x86_64` 和 `KVM accessible`。设备缺失或无权限时，请管理员配置虚拟化和账号权限；在虚拟化服务器内还需开放嵌套虚拟化。Linux 的 VMM 限制也可能受 namespace 策略影响，启动权限错误见 [VM 指南](../guides/executors/vm.md)。

Apple Silicon macOS 上，`uname -m` 应输出 `arm64`，使用带 Hypervisor entitlement 的发布包；源码构建需按 [VM 平台说明](../guides/executors/vm.md)签名。VM 工作区直接使用 virtio-fs。

**发行版：** 直接测试安装好的 CLI。首次拉取需要访问 Docker Hub，并留出镜像缓存空间。应看到客户机输出 `hello`。

```bash
pvisor run --rm --network none alpine:3.20 echo hello
```

**当前源码版：** [构建 CLI](#nightly-source) 后，可在下载镜像前运行 `pvisor doctor --check-vm`。预检只创建空 VM 并检查能否找到固件。再运行上面的 Alpine 命令验证客户机启动。

若 `/dev/kvm` 只读或访问被拒绝，在出错的终端检查 `id` 和 `ls -l /dev/kvm`。
即使宿主账号有权限，沙箱也可能禁止写设备或创建 VM。请管理员检查设备和沙箱策略。
若报 `unsafe owner executable ancestor`，请核对 CLI 路径和沙箱 UID 映射，不要放宽系统目录权限。

### Agent 任务：Host 文件暂存 {#local-prerequisites}

Host 暂存仅支持 Linux。先[检查 CLI](#verify-installation)，再用交互式终端进行[离线暂存演示](first-run.md#before-you-start)。

#### Linux x86_64 {#linux-setup}

检查架构、FUSE 设备和挂载工具：

```bash
uname -m
test -r /dev/fuse && test -w /dev/fuse && echo 'FUSE accessible'
command -v fusermount3 || command -v fusermount
```

应输出 `x86_64`、`FUSE accessible` 和工具路径。Debian/Ubuntu 上缺少工具时，可安装 `fuse3`；其他发行版使用对应软件包。设备缺失或无访问权限时，由管理员配置 FUSE；在容器或受管服务器中还需允许设备访问与挂载。

再检查 user namespace 的基本可用性：

```bash
unshare --user --map-root-user true
```

成功时没有输出，退出码为 0。若出现 `Operation not permitted`、`setgroups` 或 `uid_map` 错误，请管理员检查 user namespace 与 AppArmor 策略。此探测不能替代 pVisor 的实际启动检查；细节见 [Host 执行器](../guides/executors/host.md)。

#### Apple Silicon macOS {#macos-setup}

请用 [VM 工作区](first-run.md#macos-stage)暂存改动。macOS 不支持 Host 暂存，无需安装文件系统扩展。普通宿主任务默认直接写入工作区，删掉 `--safe` 不是等价替代。

??? note "可选：Linux VM 工具执行环境"

    <a id="4-vm-oci"></a>

    ### 执行基础设施 {#vm-and-oci}

    [VM 工具教程](infrastructure.md)在 Linux x86_64 节点上运行。除 CLI、Python、Git 和 Bash 外，确认当前账号可访问 KVM：

    ```bash
    test -r /dev/kvm && test -w /dev/kvm && echo 'KVM accessible'
    ```

    应输出 `KVM accessible`。没有输出时，请管理员检查设备与账号权限；虚拟化服务器还需提供嵌套虚拟化。该示例也需要 user namespace 权限，不能仅凭 KVM 检查通过就认定环境可用。

    首次准备任务镜像需要访问 Docker Hub，并有足够磁盘空间缓存镜像。镜像内已含 Python、测试工具和项目代码，不继承 Host 虚拟环境，无需 Docker Daemon。离线 rootfs 准备见 [VM 指南](../guides/executors/vm.md#rootfs)。

    这组检查对应 Linux VM 教程；其他平台的 VM 支持与前置条件见 [VM 执行器](../guides/executors/vm.md)。

## 3. 检查安装 {#verify-installation}

稳定版能输出 `hello`，就说明 VM 已启动。稳定版 `0.4.0` 支持 Linux `:stage` 挂载和 `review --diff`，
但没有 `doctor`、`review --files`、`drop -i` 和 `run --workspace-stage`。要走完暂存演练，需要更新的构建。
使用当前源码版时，在同一终端运行 `pvisor doctor`，只看与你的任务对应的一行。

| 想做的事 | 下一步 |
| --- | --- |
| 运行镜像 | 看 VM 和固件结果。空 VM 创建成功后，按提示运行 Alpine，看到 `hello` 才确认客户机能启动。 |
| 在 Apple Silicon Mac 上审查改动 | 看到 `hello` 后进入 [VM 工作区示例](first-run.md#macos-stage)。无需 Linux Host 检查或 FUSE。 |
| 在 Linux 容器里审查改动 | 客户机能启动后，按 [暂存挂载示例](first-run.md#docker-stage) 使用 `:stage`，省略 `--rm`。 |
| 暂存本机工具的写入 | 仅 Linux。看到 `Host checks passed` 后再[试跑本机脚本](first-run.md#agent-style)，无需 VM 固件。 |

使用源码版教程前，请先检查构建和选项。

```bash
command -v pvisor
pvisor --version
pvisor run --help
pvisor review --help
pvisor apply --help
pvisor drop --help
pvisor rm --help
```

先核对 CLI 路径。按上面的 pip 命令安装后，路径应为 `$HOME/.venvs/pvisor/bin/pvisor`。
若指向其他 CLI，请重新激活虚拟环境，或将目标 `bin` 目录放到 `PATH` 最前面再检查。
发行版和开发版可能显示相同的版本号。

交互审查需要 `review --diff`、`review --files`、`apply --interactive --path` 和 `drop --interactive`。Mac 示例还要有 `run --workspace-stage`。Linux 镜像示例需要 `-v HOST:GUEST:stage`。只有本机工具示例需要 `run @host`。

[分步审批](first-run.md#automation)还需要 `apply --reviewed`、`apply --approved` 和 `drop --reviewed`。CI 指南使用 `apply --require-changes`。一步清理前台任务需要 `rm --interactive`。

所有安装渠道（包括 Nightly）都要检查。若有所需选项缺失，
请[构建包含该选项的版本](#nightly-source)并重新检查，或改用镜像示例。
不要用 `pvisor -- COMMAND` 替代：旧构建可能直接写入宿主，新构建可能启动 VM。

| 遇到的问题 | 处理方法 |
| --- | --- |
| 找不到 `pvisor` | 重新激活虚拟环境；原生包用户将包内 `bin` 加入 `PATH`。 |
| pip 报 Python 环境受系统管理 | 使用上方虚拟环境安装。 |
| 没有匹配当前平台的安装包 | 核对 Python 版本与系统架构；见[平台矩阵](../reference/platforms.md)。 |
| 镜像已下载，但 VM 启动失败 | 在运行命令的终端检查 [KVM 或 Hypervisor.framework](#docker-prerequisites)。 |
| Linux `@host` 任务启动失败 | 检查 [FUSE 和用户命名空间](#local-prerequisites)。在 macOS 上改用 [VM 工作区](first-run.md#macos-stage)。 |

## 4. 完成首次任务 {#next-steps}

- 已准备 Host 暂存：[离线审查两个候选文件，只保留一个](first-run.md#agent-style)。
- 已准备 VM：[运行并清理容器](first-run.md#docker-style)。
- 从 Python 调用 VM：[执行一次工具调用并收集结果](infrastructure.md)。

<a id="other-installation-methods"></a>

## 其他安装与维护方式 {#installation-options}

### 升级与卸载 {#upgrade-and-uninstall}

**升级**时，先激活安装 pVisor 的 Python 环境，再运行：

```bash
python -m pip install --upgrade pvisor-sandbox
```

用 `pvisor --version` 核对升级结果。如果要**卸载**，先用 `python -m pip show pvisor-sandbox` 核对安装位置，再运行：

```bash
python -m pip uninstall pvisor-sandbox
```

卸载不会清理任务状态与用户缓存。

### 用 `sh` 安装 {#shell-installer}

在 Linux x86_64 或 Apple Silicon macOS 上，准备 `sh`、`curl`、`tar` 和
`sha256sum` 或 `shasum`，并准备 `flock` 或 Perl 供安装时加锁。以下命令会执行项目仓库里的安装脚本。脚本从
GitHub Releases 下载所选渠道的原生包，校验 SHA-256 后安装，不需要
Python、Cargo 或 `sudo`。如需先审阅脚本，可以去掉管道，下载后再执行。

安装最新稳定版：

```sh
curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install.sh | sh
```

看到 `Installed pVisor` 后，在当前终端使用稳定版：

```sh
export PATH="$HOME/.local/share/pvisor/cli/current/bin:$PATH"
command -v pvisor
pvisor --version
```

路径应以 `cli/current/bin/pvisor` 结尾。如果需要 `main` 的 **Nightly** 构建，改用以下安装命令：

```sh
curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install.sh | sh -s -- --nightly
```

检查 Nightly 版本，无需切换当前 CLI：

```sh
"$HOME/.local/share/pvisor/cli-nightly/current/bin/pvisor" --version
```

Nightly 版本号包含 `+g<run-number>.<commit>` 构建后缀。要在当前终端切换到 Nightly，
把上方 `export` 命令里的 `cli/current/bin` 改成 `cli-nightly/current/bin`。
脚本不改 shell 启动文件，也不启动服务。

重新运行对应渠道的命令即可升级。给 `sh -s --` 传入 `--version 0.4.0`
可固定或回退稳定版，Nightly 始终使用滚动发布。脚本会一起切换 CLI 与配套工具，
并保留已安装过的版本。用 `--install-dir /absolute/path` 可指定其他私有安装目录。
卸载时只移除该渠道的安装目录和对应的 `PATH` 配置，保留任务状态与用户缓存。

<a id="homebrew"></a>

### Homebrew 与原生下载包 {#native-downloads}

从[项目 Homebrew tap](https://github.com/DeepLink-org/Formula) 安装：

```bash
brew tap DeepLink-org/formula https://github.com/DeepLink-org/Formula.git &&
brew install DeepLink-org/formula/pvisor
```

tap 仓库名为 `Formula`，而不是 `homebrew-formula`，因此添加时需要指定完整 URL。tap 只包含软件包元数据，二进制从 GitHub Releases 下载。升级时运行 `brew update` 和 `brew upgrade DeepLink-org/formula/pvisor`。

不使用 Python 安装时，可从 [GitHub Releases](https://github.com/DeepLinkNext/pVisor/releases) 下载对应平台的原生归档及 `SHA256SUMS`。用 `sha256sum`（Linux）或 `shasum -a 256`（macOS）计算归档摘要，与 `SHA256SUMS` 中对应条目核对。匹配后解压，将 `bin` 加入 `PATH`，并保持其中的文件在一起；升级时替换完整目录。

Homebrew tap 的发布条件与配置见[发布指南](../community/releasing.md#one-time-setup)。

启动任务要求可执行文件及其祖先目录属于当前用户或 root，且其他用户不能写入；
root 拥有、带 sticky bit 的目录（如 `/tmp`）除外。Homebrew 的 Cellar 可能带有
组写权限。如果启动报 `unsafe owner executable ancestor`，先检查错误中指明的目录。
对于当前用户独占、Cellar 允许组写入的 Homebrew 安装，可先去掉组和其他用户的写权限：

```bash
chmod go-w "$(brew --cellar)"
brew test DeepLink-org/formula/pvisor
```

此命令只修改 Cellar 目录本身的权限，不递归修改已安装的软件包。
需要保留组写权限的共享 Homebrew 安装，应改用 wheel 或原生归档，安装到自己拥有的受保护目录。

<a id="3"></a>

<a id="3-nightly"></a>

### Nightly 与源码构建 {#nightly-source}

原生 Nightly 请用[上方的 Shell 安装脚本](#shell-installer)。
如需安装 nightly wheel，则在已激活的 Python 环境中运行：

```bash
curl -fsSL https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install-wheel-nightly.sh | bash
```

脚本用同一次发布的 `SHA256SUMS` 校验下载的 wheel，通过后才将本地文件交给 pip 安装。
校验失败时脚本会停止，不会修改 Python 环境。

暂存演示请使用具备所需选项的源码版本。按[开发环境说明](../community/development.md)
准备工具链。使用默认构建目录时，在仓库根目录执行：

```bash
mise run build &&
export PATH="$PWD/target/debug:$PATH" &&
command -v pvisor
```

构建成功后，输出路径应以 `target/debug/pvisor` 结尾。在同一个终端重新[检查 CLI 能力](#verify-installation)，
然后再进入新的演示项目目录。

### 单节点 Daemon {#daemon}

发布包包含 `pvisor daemon`。需要通过 OpenSandbox／E2B SDK 接入时，按 [Daemon 指南](../guides/daemon/index.md)准备 Linux/KVM 节点与委派的 cgroup v2，并确认所用 API 的支持范围。两个快速开始示例使用 CLI，无需启动 Daemon。
