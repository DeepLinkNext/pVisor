# `pvisor` 命令参考

用 `pvisor run IMAGE` 在独立 VM 中运行 OCI 镜像。通过 `exec` 在该容器里继续执行命令，退出后用 `ps -a` 查找它。参见 [Docker 风格的命令子集](#container-commands)或[原生任务输入](#run-task)。

| 你想做什么 | 启动方式 | 文件改动写到哪里 |
| --- | --- | --- |
| 在独立 Linux VM 中运行镜像 | `pvisor run IMAGE [COMMAND]` | 默认不挂载项目。Linux 上要审查挂载目录的改动，请用 [`:stage`](#container-staged-binds)；`:rw` 直接写入宿主目录。 |
| 用宿主内核运行 Linux 本机工具，先审查再写回 | [`pvisor run @host COMMAND`](#run-host-process) | 工作区改动自动暂存。无法启用必要控制时拒绝启动。 |
| 在 VM 中使用宿主工具（Linux x86_64/KVM） | [`pvisor run @root COMMAND`](#run-host-tools) | 暂存改动，默认只写回项目范围。VM 可以读取宿主上可读的文件，包括凭据。 |
| 自定义任务 | `pvisor run --config FILE`（Unix） | 默认在 Host 上直接写入工作区。Linux Host 可用 [`--safe` 或 `--stage PATH`](#暂存与存储) 启用暂存。 |

### 在 Unix 上选择原生任务 {#run-task}

`run` 统一解析一组选项。镜像、`@host`、`@root`、TOML 文件和预制 JSON 规格只选一种。
文件参数可以放在其他选项之后。例如 `run --stage ../draft --config host.toml`
和 `run --config host.toml --stage ../draft` 效果相同。

| 入口 | 输入 |
| --- | --- |
| `pvisor run --config FILE` | TOML [任务配置](config.md)。在 `--` 后指定命令会替换配置中的命令。 |
| `pvisor run --spec FILE --result-file OUTPUT` | 为 Host 执行准备的 JSON `SessionSpec`，跳过配置合并。 |

也支持 `--config=FILE` 和 `--spec=FILE`。这些参数出现在镜像名、`@host` 或 `@root` 后时，会原样传给工作负载。例如，`pvisor run alpine:3.20 echo --config=demo.toml` 会输出 `--config=demo.toml`。`container run` 只接受目标。

下文原生任务示例使用可信的配置文件：
`host.toml` 在 `[run]` 中设置 `executor = "host"`，`vm.toml` 设置 `executor = "vm"`。
显式文件替代个人 Agent 文件。`--config` 拒绝容器专用选项，覆盖命令前必须写 `--`。
`--spec` 只接受 `--result-file` 和可选的 `--stage`。

在 Unix 上，单独运行 `pvisor --capabilities` 即可查询 CLI 支持的功能，不会启动任务。先确认 JSON 中的 `schema_version: 1` 和 `operation: "capabilities"`。`run` 汇总各输入模式的参数，`run_config_only` 标出其中仅限 `--config` 的参数。任务终端需检查 `exec_stage_path` 及 `exec` 的交互和 TTY 参数。宿主环境另用 `pvisor doctor` 检查。

### 命令简写与帮助 {#bare-commands}

在 Linux x86_64/KVM 上，**`pvisor -- COMMAND` 等价于 [`pvisor run @root COMMAND`](#run-host-tools)**。VM 默认断网，暂存写入，可以读取宿主上可读的文件，包括凭据。缺少 VM 支持时直接报错，不回退到宿主执行。其他平台请使用 `run IMAGE`。

`--` 后的内容原样传给工作负载。要联网、分配终端或指定容器名，请使用完整写法，例如 `pvisor run -it --name dev @root /bin/sh`。`pvisor --name dev -- COMMAND` 等根命令任务参数会被拒绝，不会切换到宿主。给配置任务加标签可用 `pvisor run --config host.toml --name dev -- COMMAND`。

用 `pvisor ps -a` [查找已退出的容器](sessions.md)。原生任务还可以用暂存目录定位。执行环境的限制见[执行指南](../guides/executors/index.md)，Windows 见[平台支持](platforms.md)。

在 Unix 上，`pvisor --help` 按 Docker 风格先列出 **Common Commands**、
**Management Commands** 和 **Commands**。**Infrastructure** 列出
[`doctor`](#doctor)，**Core changes** 列出 `review`、`apply` 和 `drop`。

用 `pvisor -v` 或 `pvisor --version` 查看简短版本号。`pvisor version` 显示本地客户端版本和平台。
`pvisor info` 与 `pvisor system info` 按状态统计容器，并按镜像 ID 统计本地镜像数量。
`info` 不会初始化尚不存在的存储目录，也不依赖 Docker daemon。
要检查宿主能否运行工作负载，请使用 `doctor`。

```bash
pvisor version --format '{{.Client.Version}}'
pvisor info -f '{{.ContainersRunning}}'
pvisor system info --format json
```

用 `--store DIR` 查找任务。`export -o PATH` 指定导出目的地。

用 `pvisor container --help` 查看容器子命令和别名。单独运行 `pvisor container` 等管理命令组时，
帮助写入标准错误并成功退出。
用 `pvisor help container run`、`pvisor --help container run` 或 `pvisor container run --help` 查看示例和选项。
每个分区内的选项按长名称的字母顺序排列。多级命令也支持这种查询方式，
例如 `pvisor help image pull`。
未知子命令返回退出码 `2`，不会启动同名的宿主程序。
要显式运行原生任务，请使用 `pvisor run --config FILE`。
未知的 CLI 选项返回[退出码 125](exit-codes.md)。

```bash
pvisor help run
pvisor help review
pvisor help apply
```

帮助、版本和 doctor 查询不输出 startup 日志。执行命令仅在命令解析完成后
打出 `process.entry` 和 `cli.parsed`；这些标记不测量完整的进程入口或参数
解析开销。

## 容器命令 {#container-commands}

`run`、`exec`、`ps`、`start`、`stop`、`restart`、`wait`、`cp`、`rm`、`logs`、
`build`、`pull`、`inspect`、`kill`、`images`、`rmi`、`network`、`volume` 和 `builder`
提供 Docker 风格的选项子集，每个镜像容器使用独立 VM，无需全局 daemon。
用 `pvisor COMMAND --help` 查看支持的参数。`run --help` 将 Docker 风格的选项和
pVisor 扩展分组列出。`--safe`、`--vm` 可覆盖 TOML 任务设置。
`--stage` 需要文件输入；镜像请用 `--workspace-stage`。

`pvisor container export [-o FILE] CONTAINER` 与 `pvisor export [-o FILE] CONTAINER`
导出相同的已停止容器文件系统 tar 包。只有顶层 `export` 接受 `--path` 或 `--all` 来导出暂存的项目成果。

`inspect [--] NAME...` 只查询容器和镜像元数据。`--` 表示选项结束，不会启动命令。
`inspect` 的 `--checkpoint` 必须配合 `--files`。

`exec` 和 `kill` 默认使用容器名和 ID。`edit` 这样的普通名称不会选中同名目录或任务标签。
操作原生任务时请用 `./edit` 等显式路径、`last` 或完整的 `run-UUID`。ID 有歧义时命令会拒绝执行。
已注册的容器 ID 保留容器行为；要请求协作式取消，请使用暂存路径（仅支持 KILL 或 TERM）。
`container exec` 和 `container kill` 只查找容器。

```bash
pvisor pull alpine:3.20
pvisor run --rm alpine:3.20 echo hello
pvisor run -d --name redis redis:7
pvisor exec redis redis-cli ping
pvisor stop redis
pvisor rm redis
```

在 Linux 和 Apple Silicon macOS 上，`pvisor start -a CONTAINER` 启动一个已停止的容器，
转发信号并实时显示本次运行的 stdout 和 stderr。命令返回本次运行的退出码，不接入 stdin。
`ps` 和 `images` 默认在终端对齐显示，`ps` 还显示创建至今和持续运行的时长。重定向输出时保留
原有的制表符分隔列；脚本可用 `--format` 或 `-q` 明确选择输出。

`container exists NAME` 和 `image exists REF` 只查本地记录，不启动容器也不拉取镜像。
存在返回 0，不存在返回 1，查询出错返回 125。`ps --noheading` 隐藏表头。
用 `ps --format '{{.Label "role"}}'` 读取标签，用
`inspect --format '{{len .Args}} {{join .Args " "}}' NAME` 查看参数个数和内容。

对于镜像容器，`stop -t N`（也可用 `--timeout` 或 `--time`）先通知主进程。
`rm -f` 立即强制终止，`rm -f -t N` 则先等待 0–86400 秒，超时后再强制终止。
两者都不能绕过审查。停机期间 `inspect` 显示 `stopping`。手动发送 TERM、KILL
或配置的停止信号会抑制自动重启，并为本次执行设置 `State.StoppedByUser`。
`run --memory=0 IMAGE` 选择默认 VM 内存大小，不代表内存无限制。
`run --timeout` 可为 `@host`、`@root`、`--workspace-stage` 或 `--config` 任务设置执行时限，
不适用于普通镜像容器。`--stop-timeout` 只设置停止时的宽限期。

**在无特权 Linux 上保存检查点。** 普通绑定挂载保留宿主文件属主。若服务进程无法切换到客户机账号，
该账号可能可以覆盖已有的可写文件，却无法创建原子替换所需的临时文件。
请在标准错误或 `pvisor logs NAME` 中查找 `PVFS_UNMAPPED_OWNER`。修改目录权限不能映射 UID 或 GID。

如果镜像允许任意数字身份，可在当前 Unix CLI 的 `run`、`exec` 或 `compose exec` 中显式指定
`--user @host`。它在 **VM 内**使用调用者的有效 UID:GID，不会切换到 `run @host` 执行器。
它会替换镜像用户，不导入附加组，也不授予额外写权限。重启容器时仍使用创建时的数字身份。
请使用新输出目录：

```bash
mkdir checkpoints && pvisor run --rm --network none --user @host \
  -v "$PWD/checkpoints:/out:rw" alpine:3.20 \
  sh -ec 'umask 077; echo epoch=5 > /out/state.tmp; mv /out/state.tmp /out/state'
cat checkpoints/state
```

应输出 `epoch=5`。若镜像要求固定 UID，请改用托管卷，并在卷内准备属于该客户机账号的子目录。
`@host` 仅用于 CLI 参数，不要填入 Dockerfile 或 Compose 的 `user:` 字段。

`tag IMAGE NAME...` 增加本地名称。新增的短名称使用 `localhost/` 前缀。
`untag IMAGE [NAME...]` 移除指定名称，省略名称时移除全部名称，仍可通过 ID 使用镜像。
`images --sort repository` 先按仓库名，再按标签排序。

`pull --platform linux/amd64` 或 `linux/arm64` 选择镜像架构，`linux/arm64/v8` 是别名。
省略时使用原生架构。可以下载异构镜像，但尚未实现 CPU 模拟，`run` 和 `start` 只能运行原生镜像。
私有 registry 返回 Bearer challenge 时，可用 `--username` 搭配
`--password-stdin` 向 token 端点认证。为避免密码出现在进程参数中，CLI 拒绝 `--password`。
未给出 `--username` 时，会使用 `$DOCKER_CONFIG/config.json` 或
`~/.docker/config.json` 中的静态 `auths` 条目。当前不支持 Docker credential
helper 或 Docker Engine API。

`run IMAGE`、`run @host` 和 `run @root` 共用 `ps`、`inspect` 和 `wait`。
可用名称、容器 ID 或唯一的 ID 前缀选择容器。退出后用 `ps -a` 查看。
请保持 `PVISOR_RUN_HOME` 和 `PVISOR_DOCKER_HOME` 设置不变：名称在选定的两个存储中必须唯一。
新的前台目标默认使用 ID 作为名称。通过 `run --config` 启动的安全暂存 Host
任务也按 ID 注册；它们的 `--name` 仍是可重复的 Agent 标签。普通宿主直写任务和历史
任务不会自动注册。

`status`、`inspect --files`、`review`、`apply`、`drop` 和项目结果导出共用暂存区选择规则。
对 `@host` 和 `@root`，可用容器名或 ID。不加 `--mount` 时，`last` 仍按工作区查找。
如果 `edit` 同时匹配本地路径和容器，命令会报错。用 `./edit` 指定本地路径，或用完整容器 ID 指定容器。
在 `review`、`apply` 和 `drop` 中，`--mount` 跳过本地路径和任务查找，按容器内的完整路径
选择镜像容器的暂存绑定挂载。有多个暂存绑定挂载时，必须指定 `--mount`。

* `kill -s SIGNAL` 在 `@host` 上向主进程发信号，在 `@root` 上向 Guest 主进程组发信号。
  `stop` 默认发送 TERM，十秒后仍未结束则发送 KILL（`-t -1` 禁用升级）。
  用 `pvisor inspect --format '{{.Pvisor.SignalSupported}}' NAME` 查看当前信号通道是否可用。
  没有通道时，两个命令都不会退回到取消操作。显式请求协作式取消请用 `kill ./stage`。
* `@root` 保留交互式标准输入和原有快照条件。信号通道不会开启 `exec` 或 Guest 网络。
  如果无法确认信号是否已送达，pVisor 不会重试，并禁用本次执行的后续信号和执行快照，防止恢复时重放。
  `@host` 有运行中的 Linux PID 命名空间代理时支持 `exec`。
* 非交互 `run @host COMMAND` 和 `run @root COMMAND` 转发标准输出和错误流，默认每路最多保留
  1 MiB，供 `logs` 和 `logs -f` 读取。日志可能含有秘密。交互式终端流不录制。
* `rm` 释放已停止的前台容器名称，保留暂存目录、检查点和执行证据，仍可用完整 ID 访问。
  请先处理待审查改动。`rm -f` 可以停止工作负载，但不能绕过审查。`drop` 只放弃改动，
  不删除容器。前台目标不支持 `start` 和 `restart`。

若容器删除报告清理未完成，使用错误消息中的完整 ID 执行 `pvisor rm --retired FULL_ID`。
此命令拒绝仍有活动记录的容器。完整 ID 已不存在时返回成功，可重复执行。

### 用 `@host` 暂存宿主进程的改动 {#run-host-process}

```bash
pvisor run --name edit-demo --network none @host sh -c 'echo hello > hello.txt'
pvisor review edit-demo --diff
pvisor apply edit-demo --path hello.txt
pvisor rm edit-demo
```

`pvisor run [OPTIONS] @host COMMAND [ARG...]` 及 `pvisor container run`
复用 Linux 的安全 Host 预设，不创建 VM。必须提供命令，目标之后的参数全部交给工作负载。
它是前台容器。需要 Linux FUSE、user namespace 和必需的沙箱控制；
启动失败不会改用宿主直写重试。

`--name` 设置容器名称。没有 `-i` 或 `-t` 时，`@host` 不读取终端输入，但保留管道和文件重定向。
需要终端输入时用 `-i`；`-t` 要求已有终端。
`@host` 现在默认且仅支持 `--network none`，通过私有网络命名空间阻止外部 IP 连接。
程序名不再授予网络权限。Gateway 路由关闭；已配置 Gateway 路由或分层网络策略时拒绝启动。
依赖 Agent 预设的实验可用 `pvisor run --config host.toml --safe -- COMMAND` 并设置 `run.executor = "host"`，其选择性代理不能阻止直接建立 socket。
不支持 guest 资源、挂载、环境覆盖、`-d` 和 `--rm`。`run --config FILE` 的普通 Host 任务仍默认直写。

### 用 `@root` 运行宿主已安装的工具 {#run-host-tools}

在支持 KVM 的 Linux x86_64 上，把 `@root` 放在镜像名的位置。它不是 OCI 镜像，不会被拉取
或出现在镜像列表中。VM 以实时宿主 `/` 为只读底层，写入留待审查，即使命令非零退出也会保留。
请从你可能要写回文件的项目目录启动：

```bash
pvisor run --name experiment @root /bin/sh -c 'echo changed > example.txt'
pvisor review experiment --diff
pvisor apply experiment --path example.txt --dry-run --diff
pvisor apply experiment --path example.txt
pvisor rm experiment
```

如果还有其他改动，请先审查，再用 `pvisor drop -i experiment` 丢弃不需要的文件，最后执行 `rm`。

对于 `@root`，`-v PATH:/:stage` 指定一个尚未使用的宿主目录来保存改动，不是绑定挂载源。
省略时使用默认任务存储，退出后打印路径。对于普通镜像，[`-v HOST:GUEST:stage`](#container-staged-binds)
仍暂存对已有绑定挂载源的改动。普通 `apply` 只写回 `@root` 启动时记录的项目范围。

Guest 默认断网，显式传 `--network bridge` 才开启网络。宿主上可读的文件（包括凭据）仍然可见。
`@root` 在前台运行，不接受 `-d`、`--rm`、端口转发或额外挂载。
macOS 和 Windows 不支持。

### Compose 项目（实验性） {#compose}

在 Linux x86_64 或 Apple Silicon macOS 上，用 `pvisor compose` 从单个 Compose
文件启动服务，无需 Docker daemon。完成 [VM 准备](../start/installation.md#docker-prerequisites)后，在空的演示目录中将以下内容保存为 `compose.yaml`。若容器存储中已有 `pvisor-demo` 项目，请改用未占用的名称。

```yaml
name: pvisor-demo
services:
  web:
    image: python:3.12-alpine
    command: ["python", "-m", "http.server", "8000"]
    depends_on: [cache]
  cache:
    image: redis:7
```

验证文件、等待启动、查看两个服务，再删除演示容器：

```bash
pvisor compose config -q
pvisor compose up -d --wait
pvisor compose ps
pvisor compose down
```

执行 `up --wait` 后，`web` 和 `cache` 都应处于运行状态。首次运行需要访问镜像仓库。
每个服务运行在独立 VM 中，可通过名称在项目默认网络内互访。启动时可等待声明的
依赖条件，包括健康检查和成功退出。把 `-f FILE` 和 `-p PROJECT` 放在子命令前。
`down` 默认保留镜像与托管卷。迁移现有 Compose 项目前请核对支持的参数和示例。
[Compose 命令范围](https://github.com/DeepLinkNext/pVisor/blob/main/apps/cli/README.md#compose-command-profile-experimental)

没有健康检查时，`up --wait` 只确认服务正在运行。此时服务器可能还没开始监听端口，
第一个 HTTP 请求仍可能失败。要等到 HTTP 接口可用，请在 `healthcheck.test`
中从服务内部请求该接口。如果另一个服务启动时就需要该接口，把这项依赖的
`condition` 设为 `service_healthy`。

在终端里，`pvisor compose up` 会跟随本次启动的服务输出。Ctrl+C 停止挂接的服务，
保留容器。重定向输出时，请显式选择 `--foreground`、`-d` 或 `--wait`。
在演示服务运行期间，可以执行：

```bash
pvisor compose logs --tail 20 --timestamps web
pvisor compose run --rm web python --version
pvisor compose restart web
```

`logs --tail N` 合并计算每个容器两个输出流的最后 N 行。加 `-f` 持续跟随，
`--tail 0 -f` 只显示新输出。时间戳是宿主观察到输出的 UTC 时间，
并非 Guest 事件时间。没有时间记录的历史日志显示 `[unknown]`。
`--tail all` 选择全部历史日志。`logs` 和前台 `up` 都支持 `--no-log-prefix`
和 `--timestamps`。
`run --rm` 启动非交互临时容器，沿用服务入口、环境和挂载，不发布服务端口，
退出时删除临时容器并返回命令退出码。依赖服务会保留，用 `--no-deps` 可跳过依赖。
`restart` 复用原容器和已记录的配置。要应用新镜像或配置，请用 `up`。

先使用 `-f FILE`，其次是 `COMPOSE_FILE`，都未设置时才自动查找。
指定的文件无效、指定多个路径或自动发现 override 文件时，会在操作项目前报错。
用 `-f` 明确选择一个文件；同一目录下的不同环境请用 `-p` 区分项目名。
未传 `-f` 时，调用目录的 `.env` 可以设置 `COMPOSE_FILE`，且优先于所选项目的 `.env`。
`COMPOSE_DISABLE_ENV_FILE=1` 禁止自动读取 `.env`。
`COMPOSE_ENV_FILES=base.env,dev.env` 可替换自动加载的文件，显式 `--env-file` 优先。

`pvisor compose --env-file dev.env config` 使用调用目录下的 `dev.env`，
替代项目可选的 `.env`。可以重复传入 `--env-file`，后面的文件覆盖前面的文件，
Shell 变量优先级最高。服务级 `env_file` 路径仍相对于 Compose 文件所在目录。
服务的 `env_file` 列表中，`{path: local.env, required: false}` 允许文件缺失，
`{path: literal.env, format: raw}` 保留引号和美元符号。服务中的
`${COMPOSE_PROJECT_NAME}` 使用实际项目名，包括 `-p` 指定的名称。

部署前用 `pvisor compose config -q --check-runtime` 检查运行时能力。
普通 `config` 和 `build --check` 检查输入，不保证能执行。运行时检查会拒绝
宿主网络和 WasmEdge 等替代运行时。
它不拉取镜像、不启动服务，也不检查服务是否就绪。

在当前源码版中，以下两类服务声明需要调用方显式允许。选项放在 **Compose 子命令前**，
并在 `config --check-runtime`、`pull`、`build`、`up` 和 `run` 时保持一致。

- `--publish-udp` 允许发布声明过的 IPv4 UDP 端口（`/udp` 或 `protocol: udp`）。
  仅供本机访问时绑定 `127.0.0.1`。发布端口不会开放通用 UDP 出站访问。
- `--allow-guest-cap NAME` 允许服务在 `cap_add` 中请求的 Linux 客户机能力。
  按需重复指定 `NET_ADMIN`、`SYS_NICE` 或 `SYS_TIME`。允许 `NET_ADMIN` 后，
  `sysctls` 仍只支持 `net.ipv4.conf.all.src_valid_mark`，取值为 `0` 或 `1`。

`config --networks` 列出逻辑网络。单个命名网桥可指定私有 IPv4 `/24` 子网和
服务静态地址。使用多网络时，每台 VM 共用一块网卡和一个 IP。只有至少共享一个
逻辑网段的成员才能互相解析名称和收发数据包；此模式不支持逐网络指定 IPAM。
用 `pvisor compose port web 8080` 查看 TCP 映射，用 `pvisor compose port web 5000/udp` 查看 UDP 映射。
`hostname` 设置 Guest 主机名；`deploy.resources.limits.memory` 设置 Guest 内存，
支持 `1.5G` 等小数写法。

`networks: [default]` 使用项目网络。`expose` 声明内部 TCP 端口，不发布到宿主。
服务的 `secrets: [key]` 将顶层 `secrets: {key: {file: ./input}}` 中的普通文件
只读挂载到 `/run/secrets/key`。请把文件放在构建上下文之外。文件绑定要求
与容器存储在同一文件系统，且有创建硬链接的权限。不支持自定义目标、属主或权限。

`pvisor compose config --format json web` 导出解析后的服务、依赖及其使用的命名卷。
用 `config --volumes` 列出声明的卷键名。
导出结果采用 pVisor 可重新加载的配置格式。TCP 端口支持数字和长格式映射，
例如 `{target: 8000, published: 8080, host_ip: 127.0.0.1}`。
长格式挂载要求指定 `type: bind` 或 `type: volume` 和 `target`，可选 `read_only`。
只写 `/data` 或使用不带 `source` 的可写卷会申请匿名卷，重建时按目标路径复用。
例如同时挂载 `./frontend:/project` 和 `/project/node_modules` 时，pVisor 会先从
镜像的 `/project/node_modules` 初始化空卷，再挂载宿主源码。已有数据的卷保留原内容。
绑定源必须已存在；`~/` 指调用者的主目录。不支持自动创建宿主路径。

如果服务声明了 `build: ./web`，路径相对于 Compose 文件所在目录。
未指定 `build.dockerfile` 时，pVisor 先在构建上下文中查找 `Dockerfile`，
再查找 `Containerfile`。发布前可以先查看镜像名并检查构建输入：

```bash
pvisor compose config --images
pvisor compose build --check --with-dependencies web
pvisor compose build --build-arg VERSION=1 web
```

`config --images` 按 `config --services` 的顺序为每个服务输出一个镜像引用，
未设置 `image` 的服务使用 `<project>-<service>:latest`。此命令不读取 Dockerfile。
`compose build` 跳过只有镜像、没有构建配置的服务。指定服务名时默认只构建这些服务；
加上 `--with-dependencies` 会按 `depends_on` 递归纳入依赖服务。
`--check` 使用相同的服务选择规则，检查范围与[单独构建镜像](#image-builds)一致。
可重复传入 `--build-arg NAME[=VALUE]`，覆盖所有选中构建的 `build.args`，同名取最后一个值。
`NAME=` 设置空值；`NAME` 仅在宿主变量存在时转发。覆盖只对本次构建生效，
不改变 Compose 插值。用 `compose up -d --no-build` 启动已构建的镜像。

如果下载依赖的步骤超过默认的 300 秒，可以运行 `pvisor compose build --timeout 900 web`。
超时值是每条 `RUN` 的正整数秒数，包含 VM 启动时间。此选项不能与 `--check` 同用，
也不改变后续 `compose up --build` 的默认值。

在 `build.args`、`environment` 和 `labels` 映射中，`PORT: 8000` 和
`DEBUG: false` 会转换为字符串 `8000` 和 `false`。版本号如 `"2.00"` 请加引号，
以保留末尾的零。

### 容器绑定挂载暂存（仅 Linux） {#container-staged-binds}

使用 pVisor 扩展 `-v HOST:GUEST:stage`，先审查绑定挂载的改动，再写回已有宿主目录。
Guest 看到写时复制视图；apply 前宿主源目录保持不变。必须使用 `./project` 或绝对目录路径
等显式 bind 源，以及绝对 guest 目标。已有 `:ro`/`:rw` bind 和命名、匿名 volume 行为不变。
`stage` 不适用于托管 volume，不能与 `ro`/`rw` 组合，也不表示完整 Docker 兼容。

对于已有的 `./project`，下列前台命令退出后再审查。先只读预览，再仅应用 `src`，
最后丢弃剩余候选改动：

```bash
pvisor run --name edit -v ./project:/workspace:stage alpine:3.20 \
  sh -c 'mkdir -p /workspace/src; echo kept > /workspace/src/staged.txt; echo discarded > /workspace/scratch.txt'
pvisor review edit --diff
pvisor apply edit --path src --dry-run --diff
pvisor apply edit --path src
pvisor drop -i edit
pvisor rm edit
```

`review`、`apply`、`drop` 接受当前容器存储中的实例名称或 ID（用 `PVISOR_DOCKER_HOME`
选择存储）。`--mount GUEST` 必须精确匹配某个暂存 bind 的绝对 guest 目标，不能使用前缀或
宿主路径。恰好一个暂存 bind 时可省略；多个时必须指定，即使只有一个仍有改动。
普通 bind 和 volume 不能被选为这些操作的对象。

对于已有、互不重叠的 `./project` 与 `./notes` 目录，显式选择各挂载：

```bash
pvisor run --name edits \
  -v ./project:/workspace:stage -v ./notes:/notes:stage alpine:3.20 \
  sh -c 'echo kept > /workspace/result.txt; echo discarded > /notes/result.txt'
pvisor review edits --mount /workspace --diff
pvisor apply edits --mount /workspace --all --dry-run --diff
pvisor apply edits --mount /workspace --all
pvisor review edits --mount /notes --diff
pvisor drop -i edits --mount /notes
pvisor rm edits
```

路径与 glob 均相对于所选宿主源目录：`--path src` 选择 `HOST/src`，不是 guest 的
`/workspace/src`。Apply 使用记录的源目录 scope 和目录身份，并检查 preimage 冲突，
不能改向其他目标。镜像 rootfs 独立，绝不写回宿主 `/`；暂存 bind 的 apply 拒绝
`--rootfs`。[Apply 选项](#apply-options)同样约束预览、显式选择和部分写回。

以下配置在启动前被拒绝：

- 暂存 bind 与 `--rm` 组合；应在审查后显式删除实例。
- 任一暂存 bind 与直接可写挂载混用，包括路径看似互不重叠的可写 bind 或 volume。
  允许互不重叠的只读挂载。
- 涉及暂存 bind 的 guest 目标或规范化宿主源路径重叠，包括相同路径和祖先/后代关系。
- 将宿主 `/` 用作暂存源，包括文件系统身份与其相同的别名。

Review/apply/drop 要求实例已停止且完成证据已确认；运行中的实例拒绝三种操作，
包括预览。`stop` 保留 stage，不应用也不丢弃。部分 apply 将未选改动继续暂存；
drop 丢弃剩余候选，但不撤销已应用的宿主文件。`start` 重启前，每个暂存 bind 的改动
都须通过 apply/drop 解决（或本来就没有改动）。重启创建新 generation 和新的 bind stage；
旧 stage 不能授权新 generation 的操作。

未处理的暂存改动、pending apply ledger 或未知的完成/recovery 状态会阻塞清理，包括 `rm -f`；
强制删除不能绕过恢复要求。保留 stage、ledger 和完成证据以便显式协调处理。
证据缺失不等于未发生改动。Apply 不自动运行测试，也不提供原子多文件写回；
接受的改动须单独验证。远程 API 调用及其他外部副作用不在 apply/drop 范围内。

### 同机容器网络 {#container-networks}

`run --network`（别名 `--net`）选择 pVisor 自己的网络，不依赖 Docker daemon。

| 目标 | 默认网络 | 其他选择 |
| --- | --- | --- |
| 镜像 | `bridge`：按 IP 互通，通过 OverlayNet 出站 | `none` 不创建网卡；自定义网络另提供容器名 DNS |
| `@root` | `none`：无 guest 网卡 | `bridge` 通过 OverlayNet 开启 IPv4 TCP/DNS 出站，不加入镜像容器网桥 |
| `@host` | `none`：私有网络命名空间 | 无 |

`network create/ls/inspect/rm` 管理当前 `PVISOR_DOCKER_HOME` 中的镜像容器网络。`--ip` 仅用于自定义网络。

```bash
pvisor network create --subnet 172.20.0.0/24 dev
pvisor run -d --name web --network dev python:3.12-alpine python -m http.server 8000
pvisor run --rm --network dev alpine:3.20 wget -qO- http://web:8000/
pvisor network inspect dev
pvisor stop web
pvisor rm web
pvisor network rm dev
```

同网络成员支持 IPv4 TCP、UDP、ICMP 和定向 ARP；外部出口仍受 TCP/DNS profile 限制。成员互访无需 `-p`，宿主访问才需端口发布。当前只支持允许范围内的 IPv4 /24，每个容器一个网络；IPv6、host 网络和 connect/disconnect 不支持。停止的容器仍保留地址与网络关联，需先删除容器再删除网络。

### 镜像构建 {#image-builds}

```bash
pvisor build --check .
pvisor build -t app:local --network=none .
pvisor run --rm app:local
pvisor build -f Dockerfile --build-arg VERSION=1 \
  --output type=oci,dest=app.oci.tar -t app:local .
```

`build` 支持本地上下文、`-f`、可重复的 `-t`/`--build-arg`、`--target`、
`--platform`（仅原生架构）、`--pull`、`--no-cache`、`-q`、`--iidfile`、
`-o type=oci,dest=PATH`、`--network default/none`、`--cpus`、`-m/--memory`、
`--timeout`（每条 RUN 的秒数，默认 600）和 `--progress auto/plain`。
未指定 `-f` 时，`build` 先查找 `Dockerfile`，再查找 `Containerfile`。
`--check` 检查上下文目录、Dockerfile 语法、原生平台、目标阶段和忽略规则，
不打开镜像存储、不拉取镜像、不启动 VM。`--target` 接受阶段名或从 0 开始的序号。
`--check -q` 成功时不输出。预检在应用忽略规则后，用目录项匹配本地 COPY
路径和通配符，不读取文件内容，也不跟随符号链接。含变量的路径、前序阶段的文件、
存储边界和 RUN 结果需要实际构建才能验证。预检时不要传 `--pull`、`--no-cache`、
`--iidfile` 或 `--output`。

标准错误流中的进度显示阶段名和步骤序号。只执行目标阶段（默认最后一个阶段）及其
`FROM`、`COPY --from` 依赖。无关阶段不会拉镜像或运行命令。
如果 `COPY --from` 中含有变量，就保留所有前序阶段。跳过阶段不会改变数字引用的编号。
跳过的阶段可包含有结束标记的简单 heredoc，构建器只识别其边界，不执行内容。
选中的阶段支持在 Guest 内执行 `RUN <<END sh` 和 `RUN <<END bash`。
`COPY --link` 只接受一个源和不存在的新目标，不穿过符号链接，镜像仍为扁平层。
`--check` 可检查不含 RUN 的 `wasi/wasm` scratch 输出阶段，不代表能发布或运行 WASI 镜像。
`RUN --mount=type=cache,target=/path` 在一次构建的多个步骤间共享私有目录，
其中的数据不写入镜像或检查点。不要假设缓存中已有数据。

`--format docker` 将清单和描述符的媒体类型从默认的 OCI 改为 Docker schema 2。
`--output type=oci` 仍导出镜像布局，不是 Docker archive。

每条 RUN 使用新 VM，可写入私有 rootfs overlay 和本次构建的缓存目录。上下文先捕获为私有副本，
仅由 COPY 复制，RUN 不挂载上下文。超时或失败会回收 VMM；前端死亡会关闭
生命周期管道并终止 VMM。后台进程不能跨 RUN 存活。默认网络沿用公开 IPv4
TCP/DNS 策略；`none` 不创建网卡。CPU/内存参数设置整个 VM 的资源。

支持的 Dockerfile 指令包括 FROM/AS、RUN、本地 COPY、已完成阶段的 COPY --from、
ARG、ENV、WORKDIR、USER、CMD、ENTRYPOINT、SHELL、LABEL、EXPOSE、VOLUME 元数据和
STOPSIGNAL。COPY 支持 JSON/glob、数字或名称形式的 `--chown` 和八进制 `--chmod`。
实际构建时从目标镜像的 `/etc/passwd` 和 `/etc/group` 解析名称，预检只校验语法。
`--ignorefile PATH` 替换默认忽略规则。未指定时优先读取 `<定义文件>.dockerignore`。
`Containerfile` 优先读取 `.containerignore`，其次是 `.dockerignore`；其他定义文件顺序相反。
变量支持简单 `$NAME`/`${NAME}` 展开。
`--build-arg NAME` 仅转发指定变量，构建参数不用于存放秘密。
产物是单个扁平 OCI layer，保留合并后的删除、guest 属主/权限、符号链接和硬链接。
成功后登记本地标签，可直接 run；普通失败清理私有暂存并保留旧标签。
前端突然死亡可能留下未发布的暂存目录。OCI 导出必须使用新文件。
成功的 RUN 会发布本地文件系统和配置检查点。命中缓存时跳过该 RUN 的 VM 启动。
`--no-cache` 跳过缓存读取，并刷新成功的检查点。使用 `pvisor builder prune` 清理可删除的检查点。

这是 Docker build 子集：拒绝远程/stdin 上下文、ADD、ONBUILD、隐式解释器 heredoc、
非缓存类型的 RUN 挂载、外部镜像 COPY、扩展变量替换、
异构执行、设备节点和文件 capabilities。COPY 源路径不能穿过符号链接。
尚不支持推送到 OCI registry、Docker archive 导出或多平台构建。Apple Silicon/HVF 有原生验收覆盖，
Linux/KVM 需要单独进行运行时验收。

### 发布懒加载镜像 {#image-publication}

用 `pvisor image publish IMAGE --to URI` 发布本地镜像。不支持 OCI Registry 推送，
不会从缓存配置推断目的地。支持的发布地址为
绝对路径的 `file:///` 目录、S3 或 GCS。用 `pvisor pull IMAGE --from SOURCE`
或 `pvisor image pull` 导入。导入还支持 HTTP(S)。下面用 `jq` 从发布回执中读取固定版本的源地址。

```bash
pvisor image pull alpine:3.20
SOURCE=$(pvisor image publish alpine:3.20 --to file:///tmp/pv | jq -r .source)
pvisor image pull alpine:lazy --from "$SOURCE"
pvisor image inspect --format '{{.Pvisor.Source}}' alpine:lazy
```

导入时只获取元数据，文件内容按需读取，因此需要保留发布目录或让远程源保持可用。
替换已有本地名称时需要指定 `--refresh`，刷新失败会保留原来的绑定。
未指定 `--from` 时，pull 使用 OCI；`--refresh` 必须与显式来源一起使用。
详见[共享镜像缓存指南](shared-image-cache.md)。

### 维护本地镜像池 {#image-maintenance}

`pvisor image df --json` 报告池格式、revision、对象、字节和可写投影占用。
`pvisor image prune` 回收未引用 revision、内容对象、废弃导入和过期投影，同时保护
catalog 标签和容器固定 revision；默认宽限 24 小时，`--all`、`--until`、
`--keep-storage` 和 `--dry-run` 显式控制范围。`pvisor image verify` 读取并校验所有
可达对象，损坏时失败。`pvisor image stats --endpoint tcp://127.0.0.1:PORT` 读取
进程内缓存服务计数；不带 `--endpoint` 时报告本地存储占用。

## 任务管理进程与持久操作 {#session-control}

`pvisor run --config FILE` 启动前端和私有任务管理进程。活 status、kill、VM 控制与执行捕获
连接任务记录中的 owner；普通命令不需要 socket 参数。已停止任务的 status、
review、apply、drop 和 inspect 在调用方持有 `session.lock` 时直接执行。
有效 owner 仍持有 stage 时，apply/drop 拒绝执行。交互执行沿用原终端，允许
Ctrl-C 到达工作负载，并在退出后恢复前台进程组。

实例协议为 `pvisor-instance-control-4`。同 UID 私有 socket 使用有界换行 JSON，不接收终端描述符。响应丢失、超时和取消后，副作用仍可能已经发生，命令不自动重试。

新启动、已启用文件系统隔离的 Linux 宿主任务可用
`pvisor exec -it SELECTOR /bin/sh` 连接 shell。shell 继承现有沙箱，
主任务退出时随之结束。暂停的任务和仅启用 Landlock 的 Host 路径拒绝连接。
用 `pvisor status SELECTOR --lifecycle --json` 轻量轮询生命周期。
`writeback_checked: false` 表示 `completed` 仅指执行结束。用完整 status 或
`review --history --json` 检查未完成写回。

控制协议所有权见 [Session 控制](../design/architecture.md#session-control)，
持久状态见[记录矩阵](../design/records-and-versions.md)。

## Daemon 与缓存命令 {#service}

`run` 和 `spawn` 无需沙箱守护进程。直接调用 `pvisor daemon` 运行部分 OpenSandbox/E2B profile，或单独启用缓存/池组件。

```bash
pvisor pull --help
pvisor daemon start --help
pvisor daemon start --cache-server --memory-pool
pvisor daemon status
pvisor daemon stop
```

`start` 在后台启动。可在启动时组合 `--cache-server`、`--memory-pool`、`--sandbox-server --cgroup-root DIR` 和 `--pressure-server --pressure-config FILE`。不带服务参数时只启用控制端点。重复执行 `start` 会复用配置兼容的实例；更改服务组合需要先停止再启动。

自定义实例时，三个命令都使用同一绝对路径 `--state DIR`。`status` 显示启用的端点。执行 `stop` 前先释放压力调度预留；独立内存池与运行中的沙箱 VM 会保留。部署前提见 [daemon 指南](../guides/daemon/index.md)。本地镜像使用 `--sandbox-image agent:v1` 或 `--sandbox-image agent=team/agent:v1` 授权。

## 按任务查找命令

- **运行 Codex：** `pvisor agent codex` 从 VM 直接写入可信项目。需要暂存改动时，用 `pvisor agent delegate codex "修复测试"` 委托宿主 Codex。两者都需要 [Agent 伴随程序](../guides/agents/codex.md)。
- **审查暂存改动：** 用 `review` 查看差异，用 `apply` 接受选中的改动，或用 `drop` 丢弃剩余改动。
- **理解执行边界：** 使用 `status` 和 `inspect --files`，然后阅读[执行指南](../guides/executors/index.md)。
- **继续轨迹：** 只有在已有受支持轨迹时才使用 `replay`，先阅读[回放指南](../guides/replay.md)。

例如，在已安装 Codex 且支持 `--safe` 的 Linux Host 上：

```bash
pvisor run --config host.toml --safe -- codex
pvisor review --details last
pvisor apply last --path src
```

`last` 随当前目录和新启动的任务而变化。要固定同一项工作，请使用[完整任务 ID 或暂存目录](sessions.md#selectors)。

### 暂存与存储 {#暂存与存储}

下表描述默认 CLI 行为。显式配置的提交方式、可写共享和应用兼容策略可能改变写入去向。

| 运行方式或目录 | 写入去向 | 退出后的处理 |
| --- | --- | --- |
| 普通 host，未启用暂存 | 原工作区 | 已写入宿主；不能用 `drop` 撤销 |
| `--safe` 的工作区 | 任务存储中的写时复制 stage | 默认保留，供 `review --details`、`apply`、`drop` 使用 |
| 显式 `--stage PATH` 的工作区 | 指定 stage | 默认保留；该选项也启用暂存 |
| VM 工作区 | 指定 stage 或默认任务存储 | 默认保留 |
| VM 根目录的其他写入 | 私有临时 upper | VM 退出后丢弃 |
| Linux Host `--safe` 的 HOME / XDG 状态 | 独立私有 stage | 退出后丢弃，不进入工作区 Run Bundle |
| 显式 `--mount SOURCE:write` | 宿主 SOURCE | 直接持久写入，不经工作区 apply/drop |

任务记录和 Run Bundle 保存在运行存储中。`--stage PATH` 选择位置，
不是 `--safe` 保留工作区改动的前提。文件审查不覆盖已经发生的远程副作用。

### 文件系统参数 {#文件系统参数}

Host 暂存、挂载式检查和 Host 惰性镜像挂载需要 Linux FUSE。
macOS 拒绝 Host 的 `--safe` 和 `--stage` 请求。Seatbelt 只限制访问，不暂存写入。
请改用 [VM 暂存](../guides/executors/vm.md)。

普通 host 任务默认将工作区写入直接透传到 lower。`--safe` 默认将工作区
改动保留在任务存储中，退出后用 `review --details`、`apply` 或 `drop` 手动处理。
`--stage PATH` 仅用于指定存储位置，不是保留改动的前提。

```bash
pvisor run --config host.toml --stage ../run-stage -- codex
pvisor run --config host.toml --safe --mount /opt/zcode:read --mount /var/lib/zcode:write -- zcode
pvisor run --config host.toml --access '**/.ssh:deny' -- zcode
pvisor run --config host.toml --access '.env:deny' -- codex
```

`--mount SOURCE:read` 向 host executor 授予原绝对路径的只读访问，要求 `--safe`；
`SOURCE:write` 直接修改宿主机。两者不支持改写 TARGET，不能与工作区、任务存储或可写运行时路径重叠；
Linux 的私有 `/tmp` 内不能使用只读共享。不要共享含秘密的目录。
`--mount SOURCE[:TARGET]:stage` 则把 SOURCE 加入工作区写时复制视图的底层，并非独立目录挂载。
`--access PATH-GLOB:deny|warn` 默认累加配置、预设和 CLI 规则：deny 拒绝、warn 放行并警告。
清空配置与默认文件保护必须显式使用 `--clear-access`；之后再加入 CLI 规则。deny > warn。
访问规则不接受 `:read` 动作；警告使用 `:warn`，只读挂载使用 `--mount PATH:read`。

启动前配置静态文件与网络边界。
执行后用 `review` 审查暂存文件，用 `apply` 接受选定路径，再用 `drop` 丢弃剩余改动。
代理网络属于协作式边界：直接连接可能绕过代理。

## 安全的第一次运行 {#安全的第一次运行}

```bash
pvisor run --config host.toml --safe -- codex
pvisor review --details last
```

默认 host 执行保留宿主机文件系统视图；`--filesystem sandbox` 才启用 pVisor 的 synthetic-root/Landlock 或 Seatbelt 文件系统访问策略。`--safe` 默认暂存工作区，并给 HOME（包括在 shell 内启动的 Codex）提供独立的写时复制视图。没有 `--stage` 时，changeset 和 Run Bundle 默认保留在任务存储中，退出后可 review/apply/drop。显式 `--stage <PATH>` 会保留任务和可写 stage，改动可供人工审查，并以 `0600` 写入 `run-bundle.json`。

`--strict` 要求每个被请求的能力维度都有不可绕过的强制证据，否则在 Agent 启动前失败关闭。当前 Host 和 VM 都会请求 Network 与 Subprocess，且均不声称完全强制 Subprocess，因此 `--strict` 在这些路径上会以 `UnsupportedPolicy` 退出。此参数用于验证失败关闭，不表示「更强沙箱已就绪」。

在 Linux 上，`--filesystem sandbox` 会使用 pVisor 的 rootless launcher，启用 User/mount/PID namespace、最小 bind-projected root、`chroot` 和按内核协商的 Landlock 策略。`--overlaynet-deny-all` 独立增加私有 network namespace；public/allowlist 代理模式仍是协作式。在 macOS 上，host executor 只在请求文件系统 sandbox 或网络隔离时安装生成的 Seatbelt 策略；文件系统策略与网络策略相互独立。对 deny-all Run，它拦截 IP 和 ambient host Unix socket，同时保留 Session 本地 IPC。读取和选择性网络策略仍是 ambient/协作式，并在 Bundle 中单独标注。VM 执行器也报告 Session 和 OverlayFS 状态。

完成后：

```bash
pvisor review --details last
pvisor fork last -- codex
pvisor apply last --all # or: pvisor drop -i last
```

`fork` 会先为已停止任务的暂存文件系统创建快照，再启动子任务。
传入 `--checkpoint ID` 可复用已有逻辑检查点。检查点保留暂存文件和冲突基线，不保存进程内存。

要结束正在运行的任务，使用 `pvisor kill ./stage`。它向任务的监督进程请求正常
终止；用 `pvisor status SESSION_ID` 查看最终状态。已停止的任务仍可审查并选择应用或丢弃。

## 审查待处理的改动 {#review}

`pvisor review edit` 分别统计项目、环境和未分类改动，提示所有范围内的删除、类型变更和
不透明目录。默认最多显示八条项目路径，优先列出这些风险。路径有省略时，先用
`pvisor review edit --files` 按范围查看全部路径，不显示文件内容、执行日志或操作建议。
需要执行证据和带校验的操作命令时用 `--details`。
`--details --diff` 同时显示项目差异。
脚本用 `review edit --json`。`--json` 和 `--history` 不与 `--details` 混用。

工作负载停止后运行 `pvisor review edit --diff`。执行结果描述原始任务，
当前暂存区显示仍待处理的改动。任务失败也可能留下有用但不完整的结果。
仅凭检查点或历史记录不能授权写回。

有大小限制的 diff 只展示项目路径。使用 `@root` 时，即使项目 diff 为空，
也要用 `pvisor review edit --json` 检查环境改动。`handoff.counts` 分别统计项目、
环境和未分类条目，未知不代表零。完整清单见 `filesystem.changes`。
若完成状态为 `UNKNOWN`，按提示运行 status 命令核对已有回执；证据缺失时保留暂存区。

## 应用暂存的项目改动 {#apply}

```bash
pvisor apply SOURCE [OPTIONS]
pvisor review edit --details --diff
pvisor apply edit --reviewed "$REVIEW_ID" --path src --dry-run --diff
pvisor apply edit --approved "${APPROVAL_ID:?}" --path src
pvisor review edit --diff
```

将已批准预览中的 Selection ID 赋给 `APPROVAL_ID`，不要用 `REVIEW_ID` 替代。
文本预览成功时，核对选区和差异后可复制建议的 `pvisor apply ... --approved ...` 命令，
它会保留原路径和筛选条件。仅去掉 `--dry-run` 不会绑定本次预览。
差异有跳过或截断时，请另行核对文件后再决定。
将本次审查输出的 `apply` 建议命令中的标识赋给 `REVIEW_ID`。自动化程序应从已审查的
同一份 `review --json` 结果中读取 `review_context.review_id`；若该字段缺失，应停止，
不要去掉校验后重试。标识覆盖来源、写回范围和**全部暂存改动**，包括二进制文件、
未选路径和因 diff 限制而省略的内容。不匹配时拒绝操作（退出码 3）。部分接受后需要
重新审查。标识不会跨命令锁定暂存区，请勿让外部进程同时写入暂存区。

`SOURCE` 必填，接受任务 ID、stage 目录、`last` 等工作区选择器，或
[暂存 bind 的实例名称/ID](#container-staged-binds)（需要时指定 `--mount`）。
Upper 目录及 stage 内部路径（包括 upper 内的路径）不能作为 apply 来源。
共享的 status/inspect upper 选择器保持不变。
Apply 要求任务已停止、完成证据有效，且 stage 支持 apply。默认范围是记录中的项目；
路径和 glob 均相对于该范围。项目外的改动继续保留在 stage 中。

不能把写回目标改为任意目录。`apply` 拒绝 `--target`、`-o` 和 `--output-dir`。
用 `--store` 指定查找任务的存储位置。
`SessionService::apply_command` 接受 `ApplyCommandRequest`，返回 schema-1 结果。

### 选择与输出 {#apply-options}

| 参数 | 契约 |
| --- | --- |
| `--path RELATIVE_PATH` | 相对项目根目录（`--rootfs` 时为 `/`），不相对当前目录。包括后代；可重复。 |
| `--reviewed ID` | 预览或执行时要求与已审查计划一致。省略时，命令独立解析当前来源。 |
| `--approved ID` | 使用预览的 `approval_id` 和相同显式选择，包括各重复选项列表的顺序。与清单 ID 不同，它还绑定选中路径和必要依赖。与 `--reviewed`、`--interactive` 互斥。 |
| `--include GLOB` | 使用 git 风格 glob 选择路径；可重复。用引号防止 shell 展开。 |
| `--exclude GLOB` | 排除匹配路径；可重复。排除优先；单独使用时必须加 `--interactive`。 |
| `--all` | 选择当前范围内的全部改动。允许配合 `--exclude`；与 `--path`、`--include` 冲突。 |
| `-i`、`--interactive` | 打开终端选择器；已有显式正向选择会预选匹配路径。与 `--dry-run`、`--json` 冲突。 |
| `--dry-run` | 只读预检：展示所选改动、必要依赖、阻塞原因和剩余数量；不消费暂存改动。 |
| `--diff` | 要求 `--dry-run`。预览持锁期间收集所选文件的限长文本差异。加 `--json` 返回 `diff` 和 `diff_summary`（`complete`、`skipped_files`、`truncated`）。另行核对 `required`。 |
| `--json` | stdout 只输出一个 schema 版本 1 的结果对象；要求 `--path`、`--include` 或 `--all`，绝不打开选择器。诊断写入 stderr。 |
| `--store DIR` | 按任务 ID 查找时额外查询的目录。默认任务目录为 `PVISOR_RUN_HOME` 或 `~/.pvisor/runs`。 |
| `--mount GUEST` | 使用容器名称/ID 时，选择精确的暂存 bind guest 目标；一个暂存 bind 时可省略，多个时必填。 |
| `--rootfs` | 高级操作：以特权写回记录中的 `/` 目标；容器暂存 bind 拒绝此选项。 |

未指定选择时，仅当 **stdin 和 stdout 都是终端** 才自动打开选择器，初始没有勾选项。
非交互调用必须提供正向选择（`--path`、`--include` 或 `--all`）；只给排除条件会被拒绝，
即使在终端中也必须显式加 `--interactive`。正向选择默认直接执行，不再提示，
除非加上 `--interactive` 或选择 `--dry-run`。空路径、绝对路径和包含 `..` 的选择路径均被拒绝。

在选择器中，对目录按空格会切换其可选子树。`[~]` 表示部分选中；取消子项后，父目录不会再把它重新选入。
确认前请核对最终预览中的必要依赖。脚本中的 `--path` 仍按递归路径选择。

规划结果分别展示显式选择的 `selected` 和必要依赖 `required`，例如新父目录或硬链接同组路径。
依赖不能静默越过项目边界或覆盖排除条件；这类选择会被阻塞。
应用前应停止编辑器及其他目标写入者：preimage 检查不能提供跨文件事务。

### 终端审查与只读预览 {#apply-preview}

选择器中，↑/↓ 移动，空格切换勾选，`a` 全选可选路径，`n` 清空，`d` 查看 diff，
Enter 进入预览，`q` 取消。被排除的路径不能勾选。预览中，只有 `y` 会写回，`b` 返回选择器，
`d` 查看 diff，`q` 退出。执行会固定来源，并校验预览的 expected-plan token；
计划发生变化时会展示新预览，必须再次确认。

`--dry-run` 不写目标、journal、apply ledger 或 recovery 状态，不隐式恢复，
也不创建目标目录或缺失的锁文件。预览使用严格只读的观察锁和 lease；
已有 `session.lock` 或必需 lease 文件缺失时直接拒绝，不补建。
`run @root` 在启动时预建这些锁，使首次预览可直接使用。


### 项目授权与记录目标 {#apply-scope}

新的 Linux rootfs stage 在启动时记录 `ProjectApplyScope` version 1：
非 `/` 的规范项目 `root` 及其 `device`、`inode` 身份。
ExecutionRecord 与 Run Bundle 携带该 scope，并由完成 receipt 绑定。
Apply 重新校验绑定和目录身份；项目目录被替换、契约改变或绑定缺失都会阻塞写回。
当前目录不能补授缺失的权限。
项目 apply 要求存在已记录的 scope。
普通工作区 stage 只使用其所属 overlay 记录的目标。
该目标与 rootstage 绑定的项目根目录均不可覆盖；apply 不猜测替代范围。

这条受限的 rootstage 项目路径支持普通文件新增、修改、删除，以及必要的新目录。
不支持符号链接、特殊文件、opaque 改动、目录删除或替换、已有目录元数据修改和项目根目录改动。
非 root apply 还会拒绝没有 owner-read 权限的逻辑文件模式，包括只写的 `0200`，
因为恢复必须能在不先修改目标权限的前提下重新读取 postimage。
新目录必须属于调用者，且 owner 可读、可搜索。
私有 backing 的物理权限不能绕过逻辑元数据校验。这些限制不重新定义普通工作区 apply。

高级 `--rootfs` 保持 effective UID 0、同 UID 任务锁和存储要求：stage 必须由 root 创建，
位于规范的 root 所有目录，所有祖先目录也必须归 root 且不可被 group/world 写入。
它不提权或导入普通用户 stage；`/tmp` 存储不符合要求。此时路径相对于 `/`。
新契约 rootstage 的非 root 项目 apply 不授权 rootfs apply。
系统写回不提供原子 OS 升级或回滚；软件包一致性、服务和启动行为须另行验证。

### 结果与失败处理 {#apply-results}

JSON 结果包含 `schema_version: 1`、`operation: "apply"`、`mode`
（`preview` 或 `execute`）、`status`、`source`、`scope`、`selected`、`required`、
`blockers`、`remaining`、`execution`、`candidates` 和 `plan`。
Source 标识固定的任务、stage、Execution 和 generation；scope 标识项目或 rootfs 及目标。
`plan` 是不透明的确认 token，不是 CLI 选项。
`remaining.in_scope`、`remaining.outside_scope` 在预览就绪时表示写回所选路径和
必需路径后预计剩余的改动数，执行成功后表示实际剩余的改动数。两者均为零才表示
暂存区已空；null 表示未知。
执行证据包含 `apply_id`、`applied`、`ledger_confirmed`、`recovery_required` 和 `error`；
只有确认 intent 已提交后才报告 `applied` 数量。来源解析前的错误可将
`source`、`scope`、`execution` 置为 null。参数解析器报错使用 CLI 诊断。

| 退出码 | 含义 |
| --- | --- |
| `0` | 预览就绪、应用成功或没有匹配改动。 |
| `2` | 缺少参数、参数值无效，或不满足选择、终端要求。 |
| `125` | 未知选项。 |
| `3` | 预检阻塞，包括冲突、缺少授权或锁、不支持的改动、pending apply。 |
| `1` | 执行或服务错误。 |
| `130` | 交互取消。 |

CI 可用 `--require-changes`：预览或执行时空选集返回 `blocked`（退出 3），不写回也不签发批准 ID。
配合 `--path`、`--include` 或 `--all` 使用，不用于交互选择器。它只要求整个选集至少有一项改动，
不保证每个路径都匹配，也不校验产物内容。

默认执行时没有匹配改动会打印 `No matching staged changes` 并成功退出，不扩大选择。
`--path` 预览未匹配时返回 `no_changes`（退出 0），其他空预览仍返回 `ready`。两者都不签发批准 ID。
文本差异被跳过或截断时 `diff_summary.complete` 为 false，即使计划可以批准也要另行审查。
若 `review_context.file_view` 为 `target_unavailable`，表示无法验证原比较目录，不提供当前文件清单和审查 ID；
保留暂存区并用 `review --history` 查询历史。预检阻塞不写目标。

若相对项目根和当前目录两种解释均匹配暂存路径，直接写回项目会被阻止。用 `--interactive`，
或先预览相对项目根的选择，再用 `--approved` 确认同一选择。仅传 `--reviewed` 不确认选择。
Pending apply 只会阻塞，不隐式恢复：保留 stage、已有 `apply-ledger.json` 和 recovery 证据，
供检视和显式协调处理。当前没有新的 recovery CLI，也不承诺重试会自动修复。
执行错误可能已写入部分目标。若 `recovery_required` 为 true，即使账本确认了批次也应停止操作。
将目标文件与批次记录逐一核对，处理完不一致后再重试或丢弃。
Apply 成功不会自动运行测试，项目结果须单独验证。

## 导出项目文件或 rootfs 归档 {#export}

| 命令 | 结果 |
| --- | --- |
| `pvisor export edit --path src --output ../edit-files` | 在 Linux 上复制暂存的项目结果。可重复指定 `--path`，或改用 `--all` 导出所有项目改动。 |
| `pvisor export box -o box.tar` | 将已停止的镜像容器的合并 rootfs 打包，排除挂载卷的内容。省略 `-o` 时将 tar 写到标准输出。运行中或带暂存挂载的容器不能导出 rootfs。 |

导出项目时，在项目和暂存区之外选择一个新目录，父目录必须已存在。
在 `files/` 中检查普通文件，在 `manifest.json` 中核对逻辑权限、目录和删除记录。
删除记录仅供参考。空选择、符号链接、特殊文件、类型替换和 opaque 依赖会被拒绝。
两种导出都不会接受文件或消耗待处理的改动。导出结果可能缺少依赖，写回前请重新审查。

## 丢弃剩余改动 {#drop}

部分接受后，重新执行 `pvisor review edit --diff`。丢弃会影响暂存区内**所有**剩余改动，
包括项目外的环境改动。

- **终端**：`pvisor drop -i edit` 列出当前全部路径，不展示内容差异。只有输入 `y` 再回车才确认，
  直接回车取消（退出 130）。校验绑定本次提示对应的清单和内容，不是更早的审查；
  等待确认时若有变化，拒绝丢弃。要求输入、输出均为终端，不能与 `--reviewed` 或 `--json` 并用。
- **脚本**：`pvisor drop edit --reviewed ID` 校验已批准的那次审查清单。从该次审查的 JSON
  读取 `review_context.review_id`。

标准输入为终端时，`drop edit` 默认询问，并要求输出也连接终端。
需要强制交互时保留 `-i`。输入或输出被重定向，或指定 `--json` 时，必须提供 `--reviewed ID`，否则拒绝丢弃。
`--json` 成功时返回 `dropped` 或 `already_dropped`。计划变化时重新审查；若写回未完成，先核对并处理。
参见[分批处置](../guides/review-apply.md)。有多个暂存 bind 时，按[挂载示例](#container-staged-binds)
用 `--mount` 选择其中一个。丢弃不能撤销已接受的主机写入或外部副作用，也不会删除容器。
处理完所有暂存区后，可另行执行 `pvisor rm edit`。

针对单个已停止、仍有待处理改动的 `@host` 或 `@root` 任务，可用 `pvisor rm -i edit`。
核对清单后只需确认一次，即可丢弃所有剩余提案并释放名称。直接回车取消两项操作。
已导出和已写回的文件不受影响。若丢弃成功但名称释放失败，先用 `pvisor ps -a --no-trunc`
核对，再按 ID 重试普通 `rm`。此快捷方式不删除镜像容器。

## 从已保存的工作区恢复文件 {#workspace-versions}

在 Linux x86-64 RNGK 上，暂存 bind 使用容器名，配置文件启动的 VM 使用 stage 路径。
`status` 和 `review` 显示实际记录的存储后端。`history` 列出已确认的 WAL + LSM 版本，
或说明使用 Native 暂存的原因。多个暂存 bind 用 `history NAME --mount /work` 选定挂载。
没有版本目录的旧 stage 无法提供历史版本。

`pvisor doctor --workspace .` 显示文件数量、逻辑大小和最多五个占用较大的顶层路径。
扫描不完整时，统计仅为下限。退出码 1 表示源目录检查失败。使用单个 OCI `:stage`
挂载时，添加 `run --versioned` 可禁止启动工作负载前回退到普通暂存。镜像和 VM 仍须符合条件。

容器运行期间，先等待工具操作完成并暂停其他写入者。独立的 Guest Exec 在报告退出前同步。
长期运行的 Agent 可以在 Guest 内执行 `/dev/pvisor-save tested` 请求 `edit@guest-tested`，
也可以从宿主使用以下命令。`guest-` 前缀保留给 Guest 请求，名称不证明测试通过。
已绑定的名称不能指向其他版本。

```bash
pvisor history pin edit stable
pvisor status edit
pvisor history edit
pvisor review edit@stable --diff
```

`history pin edit stable` 在运行时先发布再固定，停止后选择最近的版本。
`pvisor history pin edit@2 tested` 和 `history pin edit@latest tested` 只固定已有版本，不触发同步。
要保留 Guest 命名的版本，可用 `pvisor history pin edit@guest-tested verified`。
Guest 名称本身是临时的。容器名为 `pin` 或 `unpin` 时请使用完整 ID。
运行中仅显示已确认发布的版本。退出后读取历史需要完成凭据。
Inspect、导出和写回仍然要求来源已停止。

`v1` 是导入时的项目。后续版本代表不同的已保存状态，**并非每次写入都会保存**。
版本号仅在本次执行内有效。先查看列表；如果存在 `v2` 且该版本中有 `app.txt`：

```bash
pvisor history edit
pvisor review edit@2 --diff
pvisor review edit@1..2 --diff
pvisor inspect --files edit@2 -- cat app.txt
pvisor export edit@2 --path app.txt --output ./recovered
```

`edit@2`、`edit@v2` 和 `edit --at v2` 选择同一版本。`@initial` 和 `@latest`
分别选择初始版本和最后保存的版本。任务也可用 `last@2` 或 `./stage@2`。
若同名路径实际存在，请用无歧义的来源和 `--at`。单版本 `review` 默认与原始项目比较，
包括从父任务继承的修改。即使子任务只执行测试，`review retry@1` 也可能显示修改。
要查看子任务自己产生的变化，请用 `review retry@initial..latest`。
显式范围和 `--from`/`--to` 比较指定的两个端点。只读查看需要 Linux FUSE，且整个版本不能包含符号链接
或特殊文件。导出将选中的普通文件复制到 `recovered/files/`，包括未修改的文件，
并在 `manifest.json` 记录版本。`--all` 配合 `--at` 选择整个已保存项目。
选中符号链接或特殊文件时拒绝导出。输出目录必须是项目和 stage 之外的新目录。

这些操作不恢复进程，也不写回项目。查询写回批次用 `history edit --applied` 或 `review edit --history`。
普通 Review 会将此前通过历史版本写回、经核对仍与当前提案一致的路径和待处理修改分开显示。
这不会更改暂存区、重设项目基线或绕过 Apply 冲突检查。`history edit --pinned` 只推荐固定名称对应的命令。
Drop 保留固定版本，并列出删除任务前需要解除的名称。
在接受当前提案之前，可先用 `pvisor apply edit@stable --all --dry-run --diff` 预览历史版本，
再使用输出的审批命令或 `pvisor apply edit@stable --interactive`。历史 Apply 检查原始项目冲突，
保留当前提案，不支持 `--rootfs` 或版本范围。
部分 Apply 不改变已保存的版本。**全部 Apply 和 Drop 清理未固定的版本**，
宿主固定的版本及比较基线仍可按原版本号读取。用 `pvisor history edit --pinned` 查看固定版本，
用 `pvisor history unpin edit@stable` 解除名称绑定。清理后解除最后一个固定名称会释放保留的归档。
重启或删除容器前需先解除全部固定。更新固定版本会复制所选视图和基线，请预留额外磁盘空间。
自动化调用可对同一来源使用 `history --json` 和 `review --at v2 --json`。

### 从已保存的 OCI 工作区继续执行 {#version-exec}

对于正在运行或已停止、仅有一个 WAL `:stage` 挂载的独立镜像容器，在**接受当前提案之前**运行新命令。
例如，假设项目中有 `/work/test.sh`：

```bash
pvisor exec --name retry edit@2 /bin/sh /work/test.sh
pvisor history retry
pvisor review retry --diff
pvisor apply retry --all --dry-run
```

`exec edit` 要求容器正在运行，而 `exec edit@2` 创建新的离线 VM。
省略 `--name` 时自动命名并输出到 stderr。交互式 shell 可用 `-it`。
子任务使用已固定的镜像、用户和工作目录，不恢复进程、根文件系统改动、网络连接或父任务的环境变量覆盖。
暂不支持额外挂载、Compose、配置文件启动的 VM 任务或 exec 参数覆盖。
不要通过 `inspect --files` 执行不可信脚本，它在宿主机上运行命令。

子任务独立保存所选文件状态作为自己的 `v1`。Review 和 Apply 仍将完整提案与原始项目比较，
目标不是导出目录。删除父任务不影响子任务文件。子任务不能原地重启；要继续开发，
请使用 `exec retry@latest` 执行新命令。原项目发生变化时，Apply 可能因冲突而被阻止。

<span id="session"></span>

## 任务检查点管理 {#task-checkpoints}

`spawn` 保持既有选项和默认行为。以下接口已支持停止任务的工作区检查点：

```bash
pvisor checkpoint create ./stage/task --request-id before-refactor --json
pvisor checkpoint list ./stage/task --json
pvisor checkpoint show ./stage/task CHECKPOINT_ID --json
pvisor review ./stage/task --checkpoint CHECKPOINT_ID --diff
pvisor inspect --files ./stage/task --checkpoint CHECKPOINT_ID -- ls
pvisor fork ./stage/task --state workspace --checkpoint CHECKPOINT_ID --stage ./stage/branch -- codex
pvisor checkpoint delete ./stage/task CHECKPOINT_ID --json
pvisor checkpoint gc ./stage/task --json
```

检查点属于指定任务，默认类型为 workspace，保存 staged upper、前像、策略及来源 Execution。
其 lower 仍是外部路径引用；不会因此保存进程内存或保证外部 lower 不变。唯一 ID 前缀可以解析，歧义会报错。
创建请求可用 `--request-id` 重试；已经删除的结果不能通过重用同一 key 再捕获。
分叉保留来源 manifest 的硬链接引用，父子 stage 需要在同一文件系统；引用存在时删除拒绝。
`drop SESSION` 保留任务、检查点和分支引用，`apply/drop` 必须显式指定任务，并要求记录已确认停止。
`review` 的 JSON 区分已记录的执行证据与当前选定的文件视图；成功 apply/drop 后工作区 generation 递增。

已保存的工作区检查点的查看和分叉要求源任务 lease，因此源任务正在运行时会拒绝。

### 完整 VM 执行检查点 {#full-vm-execution-checkpoints}

对于支持原生保存的 VM，以下命令封存 CPU、RAM、设备和文件系统状态：

```bash
pvisor run --config vm.toml --rootfs /path/to/rootfs --overlaynet off --stage ./stage/task -- /bin/agent
pvisor checkpoint create ./stage/task --kind execution --ram-storage compressed --request-id save-1 --json
pvisor suspend ./stage/task --ram-storage raw --request-id pause-1 --timeout 2m --json
pvisor resume ./stage/task --request-id resume-1
pvisor fork ./stage/task --state execution --checkpoint CHECKPOINT_ID --stage ./stage/branch --request-id branch-1
pvisor checkpoint verify ./stage/task CHECKPOINT_ID --json
pvisor checkpoint gc ./stage/task --kind execution --json
```

`create --kind execution` 保存后继续运行。`suspend` 只有在检查点发布且原 VM 确认退出后才成功；超时仅结束等待，不能据此判断 VM 已退出。使用相同 `--request-id` 重试不会重复捕获。`resume` 只恢复当前 suspended head，保留任务 ID、生成新 Execution，并保留旧 Execution 的记录和 Bundle；原 stage 路径继续指向当前 Execution。恢复保持检查点中的 guest 环境，不继承发起恢复的 shell 环境。

execution fork 不接受替换命令。指定历史检查点时可以保持父任务运行；不指定时，对运行中父任务捕获后继续执行，对已暂停父任务使用当前 head。子任务拥有独立 RAM 和文件系统上层。`--ram-storage raw|compressed` 只影响新捕获，默认 compressed。`resume` 和 execution `fork` 支持 `--eager-ram`，在启动前完整读取 RAM。Linux 本地恢复默认按需加载；macOS 本地恢复会先物化 RAM，指定该选项时直接复用这份文件。

当前支持 Linux x86_64 和 macOS ARM64 的原生无网络、私有 RAM profile；宿主根目录 `/`、联网设备、共享内存池、可写 RAM backing 和冷页压缩不在这个恢复合同内。`spawn` 不为保存能力自动关闭网络、DAX 或改变 rootfs；用 `status SESSION --json` 查看能力与拒绝原因。恢复要求相同宿主启动、pVisor binary 和固件。

当 stage 位于工作区内，检查点存储自动放在 guest backing 之外，并记录任务归属。必要时恢复副本也使用独立目录，Execution 记录保留路径供审查和 apply 使用。捕获保存 guest 可见文件，排除 guest 已隐藏的 stage 管理目录；可见文件的内容、元数据及硬链接校验仍然完整。

暂停期间拒绝 `apply/drop` 和工作区捕获；先 `kill ./stage` 可撤销恢复权，保留历史检查点，再处理文件变化。execution 检查点的 `list/show/delete` 与工作区检查点共用入口；删除会检查 suspended head、分支引用及存储租约。分支引用保守保留，尚无任务删除/归档接口来释放它们。GC 回收本任务存储中的未发布事务、删除残留和未引用 RAM 内容，不删除已发布检查点，也不是跨任务的全库清理，不清理 daemon 沙箱状态。

不可变基底管理可通过 `checkpoint import-base SESSION ROOTFS --json`、`checkpoint verify-base SESSION BASE_ID --json` 使用；导入结果给出独立 rootfs 路径，后续 `run --config vm.toml --rootfs PATH` 可以使用该路径。实现与验收见[任务检查点设计](../design/session-checkpoint-cli.md#10-当前实现与验收边界)。

## `--safe` 控制什么 {#safe-参数预设}

`run @host` 请求 `--safe` 预设，并独立选择 `--network none`。单独启用预设不代表断网。`run @root` 默认在断网 VM 中暂存写入，但仍可读取宿主上可读的凭据。镜像容器的 `:stage` 挂载只控制改动写回。

已有 `spawn` 实验可用 `--safe` 或 TOML `[run] profile = "safe"` 请求同一预设。两者都不会选择 VM。已准备好的 JSON `--spec` 不接受 `--safe`。

```bash
pvisor run --config host.toml --safe -- claude
pvisor run --config vm.toml --safe --rootfs image=my-agent-image:latest -- codex
pvisor run --config host.toml --safe --overlaynet-allow inference.example.com:443 -- zcode
```

| 控制项 | 默认行为或强制要求 |
| --- | --- |
| 必需隔离 | 无法安装所需沙箱控制时拒绝启动。与 `--filesystem host`、`--overlaynet off` 不兼容。 |
| 工作区与文件访问 | 请求暂存并应用[文件规则](policy.md#presets)。对 `.env` 等路径发出警告不会阻止读取。 |
| 环境变量 | 清空配置中的 `run.pass_env`，可用 `--pass-env NAME` 显式传入单个变量。 |
| 网络 | 根据程序名设置默认放行目标。`--no-agent-defaults` 取消这些授权，仍保留隔离要求。 |

默认值的优先级是 **显式 CLI > 预设 > 配置文件 > 普通默认值**。覆盖后的配置仍须满足强制隔离要求。`--strict` 另行校验所有请求的能力，包括资源限制。

- macOS host：Seatbelt 安装所请求的文件系统控制，将 socket 限制在指定代理和获准的本地 IPC。
  Agent 使用私有 HOME。核对实际读、写和网络观察，并验证任务需要保护的路径。
  [执行器边界](../security/executor-boundaries.md)
- Linux host：`--safe` 要求 rootless namespace、synthetic root、chroot、Landlock
  和 HOME 写时复制视图。选择性出口和 Gateway
  通过 supervisor loopback proxy cooperative 转发，直接 socket 仍可能绕过；需要不可绕过
  网络边界时使用 VM 或 deny-all。启动器通过私有 stage 投影宿主 HOME；overlay deny 规则
  不会隐藏工作区视图之外原路径上的秘密文件。
- VM：要求现有 `auto` 网络边界；safe 不自动选择 VM。
- container：当前缺少完整强制边界，`--safe` 拒绝启动。

隔离安装失败会停止运行。`--safe` 不能与 `--overlaynet off` 同时使用。

预设仅自动放行下表中的 HTTPS 目标（443 端口），其他目标默认拒绝。

| 命令 | 默认放行目标 |
|---|---|
| `codex`、`bash`、`sh`、`zsh`、`fish` | `api.openai.com`、`chatgpt.com`、`ab.chatgpt.com` |
| `claude` | `api.anthropic.com` |
| `gemini` | `generativelanguage.googleapis.com` |

未知命令默认拒绝出站。通过 `--overlaynet-allow HOST:PORT` 显式设置授权（覆盖预设列表）；
已有拒绝规则和限速继续生效，Gateway 使用显式配置的路由。

Linux Host `--safe` 将工作区改动暂存供审查，退出时丢弃 HOME 和 XDG 私有视图中的状态改动。
`--pass-env CODEX_HOME` 只传入变量，不为它指向的路径额外挂载或创建私有暂存区。
`--mount PATH:write` 授予持久写权限，写入不经过审查。

Linux 沙箱不会自动共享可执行文件同目录下的其他文件。工具依赖投影范围外的库时，
可显式配置只读共享，例如 `--mount /opt/tool/lib:read`。

`--no-agent-defaults` 跳过个人 Agent 配置文件、命令专用网络预设和自动客户端适配。
搭配 `--safe` 时请显式授权或配置 Gateway 路由。

类型化预设在内部清空配置文件中的 `run.pass_env`；
`--clear-pass-env` 也可单独使用，之后的显式 `--pass-env NAME` 仍然生效。
所有命令（包括 Codex）都只接收基础环境和显式投影的变量。
对应的显式 CLI 参数可以重新授予或覆盖。`--safe` 默认暂存工作区；
已有容器挂载和文件系统底层仍保留；项目 base、rootfs、executor 不变。
需要向 Agent 交付凭据时显式使用 `--pass-env`；使用已配置的 Gateway 可由可信侧持有上游 Key。

启动提示描述请求的配置。请在[执行证据](../security/executor-boundaries.md)中核对实际安装的控制，并注意以下限制：

- 不使用 `--safe` 时，host 选择性代理仍可绕过。
- 域名规则无法区分同域名下的推理、遥测与上传 API，也无法阻止内容被夹带在模型请求中。
- 通配符规则覆盖 OverlayFS 视图；Linux 上投影的 HOME 可能仍暴露原路径上的敏感文件，显式授权的额外路径也需单独保护。
  文件名规则不能识别改名副本、源码中的密钥或 Git 历史中的内容，也没有批量读取或 tool-call 关联监控。
- 扩大共享范围或选择 `--rootfs host` 会增加可访问的数据；`--safe` 不能与关闭 OverlayNet 同时使用。

## 文件访问规则

```bash
pvisor run --config host.toml --safe --mount /opt/tool:read --access '**/.ssh:deny' --access '**/.env*:warn' -- my-agent
```

`--mount SOURCE:read|write` 是 host executor 的显式共享，分别授予只读或持久写入权限；
只读共享要求 `--safe`。`--mount SOURCE[:TARGET]:stage` 是工作区视图的底层组合。
`--access PATH-GLOB:deny|warn` 追加文件规则，不会替换默认保护；`--clear-access` 才会显式清空。
`warn` 仅告警，不是只读；文件规则覆盖视图内的检查、读取、修改和删除。

规则相对于挂载根目录匹配：`*` 不跨目录，`**` 可跨目录，匹配目录时覆盖全部后代。
为防止大小写不敏感文件系统上的别名绕过，匹配不区分大小写；绝对路径、空规则及 `.`/`..`
路径分量无效。deny 优先于 warn。命中 deny 的路径在目录枚举中隐藏，访问、创建和修改被拒绝；
warn 放行并在监督进程 stderr 打印路径，不打印文件内容。告警表示文件系统访问尝试（含元数据访问），
不是准确的内容读取计数；内核缓存可能合并访问。

`--safe` 的默认 deny 为任意层级的 `.ssh`、`.gnupg` 目录，以及 `id_rsa`、`id_dsa`、
`id_ecdsa`、`id_ecdsa_sk`、`id_ed25519`、`id_ed25519_sk` 文件。
默认 warn 为 `.env`、`.env.*`、`*.pem`、`*.key`、`*.pub`、`*.p12`、`*.pfx`、
`.aws/credentials`、`.netrc`、`.npmrc`。`.ssh` 内公钥也随目录被隐藏；目录外公钥只告警。
这不保证识别所有私钥；自定义文件名需要增加规则。

TOML 中对应：

```toml
[overlayfs]
stage = "../stage-001"
mount = [{ source = "/opt/tool", access = "stage" }]
access = [
  { path = "**/.ssh", level = "deny" },
  { path = "**/.env", level = "warn" },
]
```

显式 CLI 访问规则追加在配置文件与 safe 预设之后；deny 优先于告警。
规则随 Run 和 overlay 记录保存。

FUSE 与 VM virtio-fs 共用规则检查。开启 deny 时，本版保守拒绝所有多硬链接普通文件和新建硬链接，
避免通过别名读取；普通目录改名/交换/删除会检查受影响子树，含受保护文件时拒绝操作。
符号链接由挂载命名空间解析，文件打开不跟随最终符号链接到后端原始文件。
VM 对根视图也应用规则，并保护工作区原始路径和 overlay 后端目录。
这不替代执行器隔离：host 的环境读取权限、容器额外分享和未经该视图的凭据仍须单独控制。
底层目录应由可信监督进程管理，规则不承诺抵抗宿主其他进程同时改写底层文件的竞态。

## 回放一条 Agent 轨迹 {#replay-an-agent-trajectory}

`pvisor replay` 假定调用方已经正常创建了新 sandbox。它通过 `after_step`
回放完整 tool batch，用新鲜 observation 重建所选 Agent 原生上下文，然后
启动 live Agent：

```bash
pvisor replay \
  --agent claude-code \
  --trajectory /input/session.jsonl \
  --after-step 30 \
  --agent-entrypoint /usr/bin/claude \
  --boundary-user-prompt 'Review the fresh observation before continuing.'
```

OpenHands、mini-swe-agent、Pi agent、OpenCode、Codex 和 SWE-agent 使用环境中已有的模型端点
和凭据。Pi 要求精确的 `0.83.0` runtime，并接受包含核心 `read`、`bash`、
`edit` 和 `write` 工具的原生 RPC event JSONL。Claude Code 使用
SandboxReplay 拥有的临时 bridge，因为它的原生 resume 传输会插入 wake-up
消息。该 bridge 在转发模型请求前校验并去掉那份精确的 Resume Transport
envelope。它不启用 pVisor Gateway、不捕获模型流量、也不持久化 bridge
审计。续跑要求 Claude Code `2.1.119`、`2.1.154` 或更新的 `2.1.x`；更旧的构建、
其他版本线，或者不发送预期 resume nonce envelope 的构建，会在第一次上游请求前
fail-closed。仓库测试覆盖 legacy attachment 集合（无 names 的 skill_listing、
字符串和对象形式的 todo/task reminder），以及带 continue event 和不带
continue event 的两种 native resume envelope；版本门禁覆盖 2.1.119、2.1.154、
2.1.201、2.1.220 和 2.1.299。
另外用真实二进制抽查了 2.1.170、2.1.190、2.1.198、2.1.210 和 2.1.267。其他 2.1.x 构建会被接受，但如果
引入未知 envelope 事件或 attachment，仍可能在 prefix 工具已经执行后的
continuation-session 清理阶段 fail-closed。Claude 在 bridge 看到请求之前会把
已接受的 native attachment 转成 `<system-reminder>` 文本；pVisor 在 native
cleanup 阶段移除结构化 attachment 事件。nonce 消息中除 nonce 外只允许
`<system-reminder>` 文本；如果某个构建把 attachment 合并成裸文本或非 text
块，会在第一次上游请求前 fail-closed。

OpenCode 要求精确的 `1.17.7` runtime，轨迹格式为
`opencode run --format=json` 的事件 JSONL；Codex 要求精确的 `0.149.0` runtime，
轨迹格式为 Codex rollout `response_item` JSONL。两者均在新沙箱中重建原生前缀，
并调用各自的原生 resume 命令续跑。
Codex 的 native session ID 从轨迹 `session_meta` 提取；`session_id` 只作为模型
路由/Run 标识，不能覆盖该 native session。缺少 native session 时会 fail-closed。

等价的严格 replay TOML 是：

```toml
[replay]
agent = "claude-code"
trajectory = "/input/session.jsonl"
after_step = 30
agent_entrypoint = "/usr/bin/claude"
max_steps = 200
session_id = "task-291-execution-1"
replay_only = false
disable_thinking = true
boundary_user_prompt = "Review the fresh observation before continuing."
```

Pi 使用同一套 CLI/TOML 面。runtime 安装在 `/opt/pi-agent` 时，例如：

```bash
pvisor replay --agent pi-agent \
  --trajectory /input/pi-agent.events.jsonl \
  --after-step 30 \
  --agent-entrypoint /opt/pi-agent/bin/pi
```

Replay 有三种模式。默认回放前缀并继续；`--replay-only` 执行前缀并在模型
请求前停止；`--prepare-only` 构造前缀，不执行工具、也不要求 runtime。
`--max-steps` 是包含已回放动作的总动作预算：`--after-step 30 --max-steps 50`
最多留下 20 个续跑动作；replay-only 的预算必须覆盖前缀，续跑模式还必须
至少留下一个实时动作。
`--allow-stale-observations` 是显式的仅 Claude 逃生口。记录的前缀可以包含
`Agent`、`TaskCreate`、`TaskGet`、`TaskList`、`TaskOutput`、`TaskStop`、
`TaskUpdate`、`TodoWrite`、`WebFetch` 和 `WebSearch`。这些调用不执行，直接复用
原始 observation；每条复用的 observation 在 `observation-comparison.json` 和
`replay-events.jsonl` 中记录为 `stale`，v3 结果变为 `degraded`。只读或不产生
副作用的操作用 `stale_source_observation`；任务/todo 状态修改
（`TaskCreate`、`TaskStop`、`TaskUpdate`、`TodoWrite`）用 `stale_task_state`；
非 Explore 的 `Agent` 用 `stale_agent_side_effects`，表示子 Agent 的副作用
没有被重放。fresh 工具
（`Bash`、`Edit`、`Glob`、`Grep`、`MultiEdit`、`Read`、`Write`）会重新执行。
其他工具名和带 `run_in_background` 的 `Bash` 仍在执行前被拒绝。`prepare_only`
接受 stale 集合但不执行任何工具。

`--boundary-user-prompt TEXT` 在 boundary observation 之后、live 模型推理之前
追加一条用户消息。TOML 写法是 `replay.boundary_user_prompt`。pVisor 会把提示
作为 boundary user event 写入供 Claude resume 使用的 native session；bridge 在
每次模型请求中重新把它插到 boundary observation 之后，使续跑保持连续的模型历史。
结构化结果仍只记录一次逻辑注入；`native/reconstructed-prefix.jsonl` 保持
boundary-only，而 `native/continued-session.jsonl` 会包含这条 prompt event。
replay prefix（active chain）中出现 boundary prompt marker 时，任何模式（包括
prepare-only 和 replay-only）都不能再次把它作为新的 source prefix 使用；请使用
原始轨迹，或选择 marker 之前的 boundary。省略该选项则保持未修改的 replay
边界。结构化结果和 replay journal 只存储注入状态、长度和 digest；Agent 原生的
prepared 或 continued 轨迹可以包含这条用户消息。配置提示词后
`next-action-comparison.json` 的输入条件为 `boundary_user_prompt_appended`，
此时文本相似度与工具一致性仅供观察，不能解释为相同输入下的回放一致性。

结果 schema 是 `sandbox-playback.result/v3`：`phase` 为 `prepared`、
`replayed` 或 `continued`；`quality` 为 `verified` 或 `degraded`；
`agent_status` 区分 `not_started`、`completed`、`max_steps` 与 `failed`，
另带 state/output 位置、artifacts 和可选结构化失败。Claude 解析出 runtime 时，
`agent.version` 报告实际检测到的可执行版本；prepare-only 记录 profile 版本。
native format 为 `claude-code/native-jsonl-2.1.220`，profile 标识为
`claude-code/2.1.220/native-resume-v1`。失败结果保留已经生成的
日志和原生轨迹；即使 OpenHands 进程返回 0，只要控制器报告 fatal 状态，
结果仍为失败。
非 Claude 调用方使用 `prepare_only = true` 构造前缀，不执行 replay。

`disable_thinking` 属于 `[replay]`，也暴露为 `--disable-thinking`。Claude Code
由协议 bridge 将其应用到上游请求；OpenCode 设置后会省略 `--thinking`。该选项
不会打开 Gateway 路由。可选的 `[run]`、`[overlayfs]` 和 `[overlaynet]` 段会
创建外层受管 `pvisor run --config FILE`；它们不改变内部 replay 模型路径。replay 的文件系统
参数以 `pvisor replay --help` 为准，不能照搬 `spawn` 的 `--stage/--mount` 写法。

默认情况下，replay 的内部状态、WAL、manifest、新鲜 observation 比较和原生
工作文件留在 `/tmp/pvisor-sandbox-replay`，并随 sandbox 消失。Replay 不启用
pVisor Gateway、模型流量 capture store 或 Claude Resume Transport 审计。显式选择 `--state-dir` 或 `--output-dir` 的调用方拥有这些
文件。用 `--replay-only` 执行前缀并在 live 推理前停止，或用 `--prepare-only`
在不执行的情况下构造它。

## 一套配置模型

`pvisor run --config FILE` 只有一份规范 `SessionConfig`。CLI 新启动统一将 `run.inherit_env` 设为 false，
不受程序名或 TOML 配置值影响。额外变量请用 `--pass-env NAME` 逐项指定。
`--config` 读取显式声明的 TOML `SessionConfig`。pVisor 不会自动发现隐藏的项目配置文件。

`--spec` 在宿主机上执行已准备好的 JSON `SessionSpec`，必须指定 `--result-file`，
另可指定 `--stage`。与 `run --config FILE` 一样，结果文件必须使用任务存储目录之外的新路径。
输出 JSON 的 `result` 字段包含 `ExecutionResult`。超时、资源限制和策略请写入 JSON。
其他选项和替换命令会在执行前被拒绝。

结构化网络规则、模型路由和 VM 调优请写入 TOML。
下面的配置需要启用 Gateway 的构建，保存为 `run.toml`。
由宿主提供 `OPENAI_API_KEY`，不要把密钥值写入文件。

```toml
filesystem = "sandbox"

[run]
agent = "my-agent"
executor = "host"
command = ["my-agent"]

[overlayfs]
stage = "../stage-001"
mount = [{ source = "/opt/tool", access = "stage" }]
access = [{ path = "**/.ssh", level = "deny" }]

[overlaynet]
mode = "proxy"
policy = "allowlist"

[[overlaynet.rules]]
host = "api.openai.com"
ports = [443]

[[overlaynet.deny]]
host = "169.254.0.0/16"

[[overlaynet.limits]]
bytes_per_second = 1250000

[gateway]
mode = "route"

[[gateway.routes]]
name = "openai"
provider = "openai"
upstream = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"

```

用 `pvisor run --config run.toml` 运行。Gateway 转发已授权的模型请求，不保存对话。
执行结果见 Run Bundle。显式 CLI 标量替换 TOML 标量。
`--overlaynet-allow` 替换配置中的授权列表，`--mount` 替换挂载列表，`--access` 追加规则。
`[overlayfs]` 的序列化字段 `stage`、`mount`、`access`、`max_size`
分别对应 `--stage`、`--mount`、`--access`、
`--overlayfs-max-size`。`--` 之后的命令替换 `run.command`。
运行时在发布成功结果之前，按路径累加最终变更清单中普通文件的逻辑大小。
不计任务日志和元数据，也不限制运行期间的磁盘峰值。超限时任务失败，
CLI 返回非零状态，保留暂存改动和子进程原始退出码。带此限制的暂存区不支持工作区 fork。

用 `--vm` 选择 VM，或在 TOML 中将 `run.executor` 设为
`host` 或 `vm`。未指定 `--vm` 时由所选配置
决定执行器，默认是 `host`。若要跳过个人文件和预设并在宿主运行，可用
`run --config host.toml --no-agent-defaults`。此入口可能直接写入宿主，不等价于 `run @host`。
`--rootfs`、`--cpu` 和 `vm.image_store` 要求 VM。
任务代理和 Gateway 管理地址默认均为 `127.0.0.1:0`，端口 `0` 由操作系统分配；
指定固定端口时原样绑定，绑定失败则报错。

[原生 OCI 执行器已退役](../guides/executors/container.md)。
使用 `pvisor run IMAGE` 在 VM 中运行镜像。VM 任务可用 `--rootfs PATH` 或
`--rootfs image=IMAGE` 替换配置中的来源，清除另一种来源。

`--vm` 使用静态链接的 `pvisor-vm` 及其嵌入 init 启动最小 Linux guest。
`vm.ram_backing` 指定尚不存在的私有 RAM
backing 文件。普通文件 backing 模式省略时，在用户缓存下创建并在正常退出时
删除临时文件；下方冷 pager 则使用匿名 RAM，没有 live backing 文件。
在 `[vm]` 下设置 `ram_compression = true` 启用 PVZRAM v2 manifest
与不可变 Zstd Seekable base/delta sidecar 文件，
需要 Linux FUSE；压缩在启动时选择。macOS 本地 VM 快照恢复会先校验 RAM，
将其完整写入私有临时文件后再映射，需要预留完整逻辑大小的磁盘空间；不支持外部 FUSE pager。
使用下方 live VM 选项，或在 Rust 中对 `ExecutionHandle::execution()` 返回的
`Execution` 调用 `pause`、`resume` 或 `offload`。
offload 的新目标路径限于当前 backing 的同一文件系统。
回收结果是驻留页采样，不保证 RAM 全部消失。文件不是完整 VM 快照。
已有[存储/控制测试与压缩产物](../design/offload/index.md#experiments)
提供有限的实现证据，不证明 guest 端到端正确性或生产内存节约。
压缩模式退出时仍不提交新 generation：最后一次 resume 后的写入可能丢弃，
只留下最近一次 committed head。

### VM 内存与控制选项 {#vm-memory-options}

选择 `run.executor = "vm"`，高级选项放在 `[vm]` 下。
用 `pvisor run --config vm.toml --cpu 2 --memory 1GiB` 覆盖资源设置。
`-M` 自动选择内存池。参见[配置示例](config.md#vm-control-memory)。

| `[vm]` 下的 TOML 字段 | 默认值 / 用途 |
| --- | --- |
| `control_socket` | 自动创建私有端点，仅调试时覆盖 |
| `ram_backing` | 普通文件 backing 模式使用执行本地文件；只允许新文件 |
| `ram_compression` | `false`；Linux FUSE Seekable backing |
| `cold_ram_compression` | `false`；Linux x86_64 本地 live 冷 pager |
| `ram_dedup` | `false`；尽力而为的宿主去重建议 |
| `memory_pool` | 未设置；可设为 `auto` 或外部池 socket |
| `node_socket` | 未设置；同宿主资源服务，提供不可变镜像或恢复 RAM |
| `snapshot_filesystem_pool` | 未设置；Linux x86_64 无网络原生检查点使用的不可变 lower 池 |

本地冷 pager 用一个选项同时启用回收与实例本地压缩；没有分离的冷回收和
本地压缩开关。它与 backing/FUSE 压缩、去重、外部池、快照捕获/恢复、
快照文件系统池及整 VM offload 互斥。去重与任一种压缩模式及外部池互斥。
冲突在合并配置和 CLI 后检查。请在 TOML 中关闭冲突的设置。
文件系统池必须由宿主管理，处于 VM 可写根及快照 store 之外，并与任务
位于同一卷；设置 node socket 不代表服务故障后可透明恢复。

### Live VM Execution 控制 {#vm-instance-control}

普通控制直接从任务记录读取规范的私有 owner 地址：

```bash
pvisor status last --json
pvisor suspend last --vm-pause
pvisor resume last
pvisor suspend last --vm-offload --vm-ram-file /private/vm-ram/offloaded.ram
pvisor resume last --vm-load
```

`status` 显示任务状态。`suspend --vm-pause` 暂停 vCPU；`--vm-offload`
使用更强的 CPU/设备静默边界，可选写入同文件系统的宿主私有 RAM 文件。
pause 与 offload 冲突，`--vm-ram-file` 要求 offload。活 `resume`（包括
`--vm-load`）继续同一 Execution，不恢复快照。普通 suspend 捕获执行检查点并
停止 Execution；已停止任务的 resume 恢复封存检查点。活状态转换返回包含
`status` 与 `value` 的 JSON。

活 VM 暂停和卸载拒绝 `--request-id`、`--ram-storage` 和显式 `--timeout`。
`resume --vm-load` 拒绝 `--request-id` 和 `--eager-ram`。
调试 socket 不可与任务查找目录、状态审查或生命周期投影混用。

`--vm-socket PATH` 是调试覆盖，要求同时提供 `--vm-session-id ID` 和
`--vm-execution-id ID`；位置 selector 必须匹配显式任务 ID。这些参数只在
status/suspend/resume 内有效，不在普通帮助中展示。`vm.control_socket` 在创建 VM 时选择路径。
CLI 与嵌入式自定义端点都必须位于规范的 `/tmp/pvisor-host-<UID>` 内
（macOS 通常为 `/private/tmp`），各级目录属于同 UID、不是符号链接、权限
`0700`，socket 为 `0600`。不覆盖已有 socket。默认路径为
`sessions/<session-id>/<execution-id>/control.sock`，Execution 结束时清除发现记录。
执行器将整个权限根目录排除在 Guest 访问范围外；这些是宿主记录，不是
Guest 发现文件。调试覆盖的取消限制见
[owner 控制边界](../design/architecture.md#host-limits)；协议见
[owner 协议](../design/architecture.md#host-wire)。

### VM 本地 live 冷压缩 {#vm-cold-ram-compression}

在 Linux x86_64 的 `[vm]` 表中设置 `cold_ram_compression = true`，默认值为 `false`。
runner 自动在私有匿名 RAM 上启动实验性 userfaultfd pager，使用有界
实例本地 `LocalColdRamStore`。它不需要 FUSE 或池，也不是
`vm.ram_compression`。

必须具备 userfaultfd syscall 或 `/dev/userfaultfd` 的内核缺页权限；
编译支持不代表授权。缺少权限时启动失败，不回退，pVisor 不修改全局
sysctl。单用户 ACL 授权/撤销示例及受限映射、构建 feature 见
[实例内压缩](../design/memory-optimization/compression-local.md#direction)。
它拒绝 `vm.ram_backing`、`vm.ram_compression`、`vm.ram_dedup`、
`vm.snapshot_filesystem_pool`、快照捕获/恢复及整 VM offload。
Linux 外部 `vm.memory_pool` 协商物理共享（私有 COW 映射，无需 userfaultfd）
或 sealed 压缩对象（本地解码，要求内核缺页 userfaultfd）；
它与实例本地压缩二选一，并要求私有匿名 RAM。
guest 在短暂捕获/复核窗口之间持续运行，无需应用参与；这是驱逐/refault
探测，不是普通 pause 或真正的读访问热度检测器，不承诺生产密度收益。

### VM RAM 去重建议 {#vm-ram-dedup}

在 `[vm]` 下设置 `ram_dedup = true` 表示显式接受跨工作负载内容共享风险。默认值为 `false`，不承诺节省。它与 `vm.memory_pool`、`vm.ram_compression`、`vm.cold_ram_compression` 和 `PVISOR_EXPERIMENTAL_MEMORY_POOL` 互斥。

Linux 新 VM 在启用去重且未指定 `vm.ram_backing` 时使用私有匿名 RAM，能够接受 KSM 建议；此路径不支持整 VM offload。显式指定的可写 RAM backing 仍使用共享映射，会跳过去重建议。

runner 显式调用 `handle.advise_ram_dedup()`，将尽力而为的建议安装报告写入 stderr；建议失败不阻止执行。Linux 建议覆盖普通私有匿名 RAM 与恢复的私有 COW 映射。live `MAP_SHARED` RAM 被跳过，不转换映射；macOS 对其他条件合格的映射报告不支持。`accepted_bytes` 表示这些区间的建议被接受，不是已合并字节、节省或 KSM scanner 已启用。不修改宿主全局 KSM 参数，不需要新服务。资格检查、快照所有权和验证范围见[当前接入与验证基础](../design/memory-optimization/deduplication.md#direction)。

### 检查本地运行条件 {#doctor}

```bash
pvisor doctor
pvisor doctor --json
```

请在实际启动任务的终端或 runner 中检查。外层沙箱可能改变进程看到的目录所有者、可用设备和
命名空间。所有权检查失败时，核对可执行文件路径和 UID 映射，不要放宽系统目录权限。

按目标模式查看结果。缺少 VM 固件不代表 `@host` 不可用，KVM 检查成功也不能说明 Host 暂存可用。
预检不运行工作负载、不启动客户机，也不能证明隔离生效。用[首次运行练习](../start/first-run.md#agent-style)
验证暂存行为。

退出 0 表示报告生成成功，**不表示所有检查通过**。schema 1 的 `operation` 为 `doctor`。
查看 `checks.owner_executable`、`checks.sandbox_scratch`、`checks.fuse`、`checks.filesystem_namespaces` 和
`checks.network_namespaces`。每项给出 `status`（`available`、`unavailable`、`unknown`
或 `unsupported`）和 `reason`。`unknown` 不是通过；`unsupported` 也可能仅表示该平台未实现
此项探测。FUSE 检查只打开设备，不挂载。`vm` 包含 [VM 报告](#vm-check)；
`next_steps` 分别给出 `host`、`root`、`image` 和 `staged_bind` 的下一步建议。
`cli_version` 表示当前构建的版本。只有五项 Host 检查都是 `available` 时，
`host_checks_passed` 才为 true，不受 VM 可用性的影响。
`sandbox_scratch` 检查能否在暂存的状态目录外创建私有启动文件。如果失败，
请将 `TMPDIR` 指向 `HOME` 和 XDG 状态目录之外的可写目录。

### VM 可用性预检 {#vm-check}

```bash
pvisor doctor --json
```

报告中的 `vm` 对象使用 schema version 1，包含 `operation: "vm-check"`、
`platform`、`architecture`、`backend`、`can_create_vm`、`reason`、
`firmware`、`boot_verified` 和 `scope`。Linux 打开 `/dev/kvm`、要求
KVM API 12，并创建和关闭空 VM。Apple Silicon 尝试创建和销毁 HVF VM。
不改变设备权限，也不启动 guest。

Firmware 为 `embedded`、`bundled_unloaded`、`missing` 或 `unsupported`。
发现 bundled firmware 不等于加载成功；`boot_verified` 始终为 false。
Rootfs、guest 工具、暂存及生命周期能力需要单独检查。
报告虚拟化不可用仍属于成功查询（退出码 0），调用方需检查 JSON 字段，
不能仅看退出码。插件默认值与降级授权见
[插件策略](../guides/agents/plugins.md#execution-policy)。

### VM rootfs 与 executor 边界 {#vm-rootfs}

选择 `--vm` 后，`--rootfs image=<IMAGE>` 直接拉取 OCI/Docker 镜像，不调用 Docker、
Podman 或 Buildah。未提供显式 rootfs 或镜像时，Linux 上默认通过 virtiofs 和
OverlayFS 使用宿主 `/`，保留宿主运行环境、PATH 和 HOME，不拉取镜像。
macOS 上需要显式提供 Linux rootfs 或镜像。
manifest 和 layer digest 会被校验，host 架构选择 `linux/arm64` 或
`linux/amd64`，解包后的 rootfs 成为 pVisor OverlayFS 的共享 lower。
`vm.image_store` 覆盖平台缓存目录。OCI 缓存目标被标为不可变，且该保护在逻辑
checkpoint/fork 后仍然有效，因此 `pvisor apply` 不能改写被其他 Run 共享的
rootfs。

在 Linux 上，`--vm --rootfs host` 选择 host `/` 作为 VM rootfs lower。
`--rootfs <PATH>` 使用准备好的目录，
`--rootfs image=<PATH>` 使用 OCI 镜像或镜像路径；三者互斥，host rootfs 在
macOS 上被拒绝。这是统一 rootfs 语法；
`--mount SOURCE[:TARGET]:stage` 为 guest 工作区组合额外底层，当前工作区是隐式底层；
read/write 显式宿主共享目前仅支持 host executor。工作区改动进入指定 stage 或默认任务存储，退出后保留；
VM 根目录其他写入使用临时 upper，并在 VM 退出时丢弃。

合并后的 rootfs 是 guest `/`，`/workspace` 成为 guest cwd。在 Linux 和
macOS 上，`pvisor-vm` 通过 virtio-fs 直接服务 pVisor 的 rootfs 与
工作区 copy-on-write union。VMM 从不重新导出 host FUSE mount，也不物化或
对账这两棵树。Linux 使用 KVM，Apple Silicon macOS 通过同一 executor 使用
HVF。Linux 静态 musl 和 macOS ARM64 产品构建都内嵌压缩 guest 内核，
运行时不需要固件共享库。Linux 静态构建拒绝 `--vm-library-dir`；
macOS 产品构建始终使用内嵌内核，不受该目录设置影响。源码构建通过 `mise run build` 或 `mise run fw -- build` 准备仓库维护的固件；
运行时只解析本地固件，缺失时报错，不下载或编译。
未指定构建时内核输入的独立 macOS Cargo 构建仍可用 `--vm-library-dir` 选择已有固件目录。OverlayNet `auto` 使用不可绕过的 VM smoltcp IPv4 TCP/DNS driver，而
Gateway 使用经 guest virtual router 的内部路由。Linux 另外用
namespace 和 Landlock 约束 VMM。macOS VMM 仍拥有调用用户的 host 权限，因此
尽管有 guest-kernel 隔离，第一版 OCI-image 也不应被当成敌对多租户边界。

在 host 执行上，四个可见 OverlayNet 策略标志和 Gateway 路由
会自动启用代理 driver。`--safe` 默认暂存工作区，`--mount` 添加显式底层；
工作区写入去向见 [暂存与存储](#暂存与存储)。当 stage 嵌在 base 或 compose 层内时，pVisor 从合并视图
隐藏该子树，并拒绝 guest 重建它。VM Run 不创建 live host mountpoint，
防止 host indexer 递归进入 `<stage>/merged`。若 stage 包含 lower
层，则会被拒绝。在 pVisor 能安全物化完整 merged-vs-base diff 之前，组合 Run
拒绝随后的 `pvisor apply` 命令。
host 的选择性网络规则作用于经过显式代理的流量。host deny-all 使用
namespace 或 Seatbelt 阻止直接出口。
在 pVisor VM 上，`auto` 使用 smoltcp IPv4 TCP/DNS，`off` 让 guest 离线；
deny-all 仍允许已配置的内部 Gateway 路由。各路径的范围见 [网络边界](../guides/policies/network.md)。

#### 使用封存 rootfs {#prepared-rootfs}

通过 Rust SDK 的 `SnapshotStore::prepare_rootfs` 将静止的独立 Linux rootfs
封存到私有 store，用返回基底的 `reference().id` 替换 `BASE_ID`。store 应位于
workspace、stage、所有 guest 暴露路径及 VM 可写 backing/control 路径之外。

```bash
pvisor run --config vm.toml --rootfs-base-store /srv/pvisor-bases --rootfs-base BASE_ID -- /bin/sh
```

首次准备包含复制、完整内容与元数据校验和持久 pin。
后续普通 CLI 由任务管理进程认证该对象，
取得运行期 lease 并接通 Immutable 物理 lower；不会每次重新封存。
默认工作区保持 live；可显式选择[封存工作区](#prepared-workspace)。

`--rootfs-base-store` 与 `--rootfs-base` 必须成对，与 `--rootfs` 和 OCI image
来源冲突；显式 host executor 和 JSON `--spec` 会拒绝。
TOML 对应 `vm.prepared_rootfs.store`、`vm.prepared_rootfs.base.id`，并需显式
选择 `[run] executor = "vm"`；已记录的 `vm.rootfs` 必须与认证结果一致。
store 的 pin 跨进程和 GC 保留，当前没有删除 prepared entry 的接口；外部
改写 store 不受支持。该来源当前不支持 execution checkpoint 捕获/恢复；
workspace 逻辑检查点仍独立。普通目录、OCI 和 lazy
投影的 apply 保护不自动授予这项物理所有权。

Linux x86_64 上，认证后的 prepared rootfs 在 fresh native 启动时，自动为该 VM 请求只读 FLUSH 消除。
在 `[vm]` 下设置 `preserve_readonly_flush = true` 可保留原行为。
guest 必须支持协商，且只有合格的本地 Immutable 只读 fd
才跳过 backend FLUSH；旧 guest 或不合格 fd 仍走原 FLUSH。未选择并认证 prepared
rootfs 的 SDK 调用（包括仅以 `with_rootfs_base` 提供 owner），以及 macOS，
保持原 FLUSH 行为。负项缓存、WB 或 DAX 不因此开启。

#### 使用封存工作区 {#prepared-workspace}

通过 Rust SDK 的 `SnapshotStore::prepare_workspace` 将静止的项目封存到另一个
私有 store，再从真实项目目录运行。用返回基底的 `reference().id` 替换
`WORKSPACE_ID`，用封存 rootfs 的 ID 替换 `ROOTFS_ID`。

```bash
cd /srv/project
pvisor run --config vm.toml --rootfs-base-store /srv/pvisor-bases --rootfs-base ROOTFS_ID \
  --workspace-base-store /srv/pvisor-workspace-bases --workspace-base WORKSPACE_ID \
  --stage /srv/pvisor-stages/review-1 -- /bin/sh
```

首次准备复制并校验内容与元数据，持久 pin
跨进程退出和 GC 保留；后续任务管理进程重新认证 workspace catalog 并取得
运行期 lease，无需重新封存。

读取使用所选固定 generation，宿主项目的后续修改不会进入当前 Run 的快照读视图。
写入进入新的 stage；普通 `pvisor apply` 仍以原 live 项目为目标，对所选写入
路径核对快照基线并保留冲突。这不是对所有读取路径的串行化事务检查。
`apply --target` 已全局删除，prepared workspace 也不例外；写回使用记录目标。

两个工作区参数必须成对，且要求 prepared rootfs、native VM、新 stage 和单个
工作区 lower。TOML 使用 `overlayfs.prepared_workspace.store` 与
`overlayfs.prepared_workspace.base.id`。显式 host、JSON `--spec`、
compose、工作区逻辑 checkpoint fork/恢复与 execution checkpoint 捕获/恢复会被
拒绝；工作区 checkpoint 的创建和只读查看仍独立可用。两个 store 须彼此独立，并处于
项目、stage、guest 暴露路径和 VM 可写 backing/control 路径之外；不要外部改写
store。该入口沿用[prepared rootfs 的限定只读 FLUSH 默认](#prepared-rootfs)，
Linux 上的 Rust native guest 按文件复用不可变 lower 数据页，不要求封存整个工作区。
负项缓存、WB 或 DAX 不因此开启；可显式设置
`vm.preserve_readonly_flush = true` 保留原 FLUSH。

## Run 项目发现 {#run-项目发现}

当前目录是默认项目关联。`--mount` 指定额外宿主底层和可选的 Agent 可见路径。
每个 Run 在 pVisor 默认记录根目录下获得独立目录。若该根会落在
所选 OverlayFS base 或 compose 层内，pVisor 改用系统临时 Run 根，以保持
可写 stage 分离：

```text
project/                         # reusable workspace / default base

~/.pvisor/runs/
└── run-<uuid>/                  # one generated Run and default stage
    ├── run.json
    ├── run-bundle.json          # mode 0600; outcome + safety + changes + effects
    ├── overlay.json             # when OverlayFS is enabled
    ├── upper/
    ├── merged/
    ├── checkpoints/
    ├── lease.lock
    └── control.sock             # while a live OverlayFS Run is available
```

`status`、`inspect --files` 使用的共享生命周期选择器接受 Run id、Run 目录、项目工作区、
`run.json`、upper 或 merged 路径。`apply` 只接受任务 ID、stage 目录或工作区选择器
（包括 `last`），不接受 upper 或 stage 内部路径。项目工作区选择其最新 Run；
apply 写回该 Run 的记录目标或绑定项目范围，不接受覆盖。
`--store` 选择查找存储，不改变写回位置：

```bash
pvisor status /path/to/project
pvisor inspect --files /path/to/project -- rg TODO .
pvisor apply /path/to/project --all
pvisor apply /path/to/project --path src --path tests/unit
pvisor apply /path/to/project --include 'docs/**' --exclude 'docs/generated/**'
pvisor apply /path/to/project --store /path/to/run-store --all --exclude 'build/**'
pvisor drop -i /path/to/project
```

`inspect --files` 创建单独的内核只读视图。`apply` 和 `drop` 拒绝改写 live Run。
过滤后的 apply 是依赖闭合且可重复的：未选路径保持 staged，不透明目录和
hard-link 组保持原子。每个成功 batch 持久化到 `apply-ledger.json`。
overlay 为每个被改写的目标路径记录 durable first-touch fingerprint。若所选
目标路径在 staging 之后发生变化，`apply` fail closed；已准备的 batch 向前
恢复，单个非目录替换用同目录原子 rename 提交。host 文件系统仍不为任意
多文件 batch 提供单一原子提交点。
提交全部剩余改动或丢弃 stage 是终态；`drop` 不能撤销已 apply 的 batch，
`apply` 也不能恢复已丢弃的改动。终态清理删除 `upper`、`work` 和其他一次性
staging 数据，但保留紧凑的 Run/Overlay 元数据、apply ledger 和 capture 产物。

### 共享镜像文件缓存

`pvisor daemon start --cache-server` 提供 OCI 镜像文件服务，默认使用用户缓存目录下的
`pvisor/cache.sock`。服务端可用 `--cache-image-store DIR` 指定已有 OCI store。
Rust 缓存客户端可通过 `PVISOR_CACHE_SERVER` 连接，并对分段读取进行 SHA-256 校验。
可移植镜像通过 `pvisor image publish IMAGE --to URI` 发布。

设置 `--images-max-bytes N` 可启用定期回收，清除共享池中未被引用的镜像数据。
沙箱引用的保留期限见[镜像维护](../guides/daemon/index.md#image-maintenance)。

controller 可带生命周期 API key 请求
`GET /v1/image-metrics`，获取池、GC 和可选 cache worker 计数。

VM 镜像启动会自动探测默认 socket；服务可用时，将远程镜像作为只读 lower 直接接入 virtio-fs 文件服务，不创建中间宿主 FUSE 挂载，
以 1 MiB 数据块按需读取并持久缓存。默认 socket 不存在或已失效时走本地 OCI 准备。
显式指定服务端后连接失败会报错；`PVISOR_CACHE_SERVER=off` 强制本地准备。
显式 rootfs 目录保持原有行为。
完整协议、限制和 SSH 远程访问方式见 [共享镜像缓存协议](shared-image-cache.md)。


本地运行用 `pvisor daemon start --memory-pool`，沙箱部署时可附加 `--memory-pool`。独立内存池进程由 daemon 管理。原生 `pvisor run --config vm.toml --vm-memory-pool SOCKET` 仍是带有平台／协议限制的显式运行时选项，不是服务启动器。

物理/legacy 池丢失会使依赖 VM 失败；Linux sealed 压缩客户端保留本地恢复，停止新发布，通过 daemon `--memory-pool-mode compressed` 选择。启用与预算见 [daemon 池](../guides/daemon/index.md#memory-pool)；历史 macOS 压缩池结果保留其[版本范围](../design/memory-optimization/proof-of-concept.md#v1-integration)。
