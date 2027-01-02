# 真实应用的 Compose 部署验收

这里部署公开发布的应用镜像，不用 sleep 服务或模拟后端替代应用。
这是独立、显式运行的本地验收，不加入默认 `mise run examples`。

| 入口 | 输入 | 通过说明 |
| --- | --- | --- |
| `deploy_awesome.py` | 固定上游归档，原始端口、镜像、Compose 文件和 Dockerfile | 应用响应符合预期，服务仍在运行，项目清理成功 |
| `check_awesome.py` | 同一归档 | 配置和构建输入预检，不启动 VM |
| `deploy_network_apps.py` | 同一归档的 WireGuard 和 Pi-hole 隔离改编 | 真实隧道收发或 DNS/DoH 转发，不计入原样部署 |
| `deploy.py` | 下列十组改编配置 | 业务流程和跨重建持久化，单独计分 |

## 部署原始 Awesome Compose 项目

需要 Linux x86_64/KVM、当前 CLI 和配套固件、Python 3.10+、`ip`、支持
`--map-current-user --keep-caps` 的 `unshare` 和可用的非特权用户及网络命名空间。
镜像拉取、VM 构建需要外网；全量构建和缓存需预留数十 GB。使用普通用户在专用
测试机器运行。归档校验只固定示例源码，不锁定上游可变的镜像标签和依赖服务器。

### 源码构建回归

[Nightly Build](../../../.github/workflows/nightly.yml) 使用同一提交的已校验 Linux
KVM 制品，按 UTC 星期轮换，每天 3–4 个独立 runner 任务，每周覆盖 23 个项目。
在 `main` 手动启动 Nightly Build 并选中 `all_compose_sources` 可一次运行全部
23 项。该操作也会触发已有的夜间任务和发布流程，不是单独的测试入口。
只验证某个应用时请用下面的本地命令。

```bash
cd examples/pvisor/08-compose-apps
python3 source_matrix.py plan           # 全部项目
python3 source_matrix.py plan --day 1   # 周一
python3 source_matrix.py run --project flask-redis \
  --archive ../../../target/awesome-compose.tar.gz \
  --binary ../../../target/product/release/pvisor \
  --output ../../../target/flask-redis.json
```

固定的 39 项中有 27 项声明本地构建。排除需要许可的 `aspnet-mssql`、
需要宿主 Docker socket 的 `traefik-golang` 和两项需要 WasmEdge 的项目。
其余 23 项执行原始配置、强制源码构建、隔离启动、应用探针及清理。
`--from-source` 使 `deploy_awesome.py` 对所有声明 `build` 的服务执行
`compose build --no-cache`，即使本地已有同名标签；没有构建服务的项目不通过。
上游基础镜像和构建时软件包仍从公网获取，网络故障与限流也会导致失败。

每个 `source_matrix.py run` 使用新的临时存储、RNGK、每服务默认 2048 MiB、
每条 `RUN` 900 秒、启动和探针各 600 秒；`spring-postgres` 先等数据库。
上传的 JSON 含源码版本、二进制摘要、构建服务、镜像摘要、阶段和验收结果；
不上传原始日志、配置、卷或私有存储。报告路径必须是新文件。轮换覆盖不等于
同一提交全量通过；只有同一轮中实际执行的项目才计入该轮结果。

### 选择本地部署项目

先按[预检说明](#复测原始-awesome-compose-项目)下载 `target/awesome-compose.tar.gz`。
从仓库根目录执行：

```bash
python3 examples/pvisor/08-compose-apps/deploy_awesome.py \
  --binary target/debug/pvisor --archive target/awesome-compose.tar.gz \
  --case flask-redis --case nginx-golang-postgres

python3 examples/pvisor/08-compose-apps/deploy_awesome.py \
  --binary target/debug/pvisor --archive target/awesome-compose.tar.gz \
  --all --timeout 600 --build-timeout 900
```

每次建立私有 `.work/awesome-*/`，只在本次运行内共享镜像和构建缓存。先验证归档
SHA-256，保留可执行位，再逐项目执行 `config --check-runtime`，检查宿主输入
没有超出该项目目录，然后按需 `pull` 和 `compose build`。不挂载宿主 Docker
socket（Portainer、Traefik），不代为接受 Minecraft 和 SQL Server 许可。
这四项记为 `blocked`，其他不支持的配置记为 `fail` / `runtime_config`。

每次 `up --wait --no-build` 和探针都在新的、只有回环接口的网络命名空间里运行。
不改写上游端口，不能创建命名空间就报错，不回退到宿主网络。应用可通过项目网络
互连，但运行期间没有外网。`--timeout` 分别给启动和应用探针设置预算（默认各
180 秒），同时将本次 `up` 的 `PVISOR_OCI_START_DEADLINE_NS` 设为对应的单调时钟
截止时间。`--build-timeout` 是每条 Dockerfile `RUN` 的秒数（默认 300）；
构建命令另有 `max(1200, 3 × 每步秒数)` 的总上限。增大预算会改变测试条件，
不代表使用产品默认值也能通过。

要区分默认内存不足与应用不兼容，可在单独一轮加 `--default-memory-mib 1536`。
它通过 `compose --default-memory 1536MiB` 设置**每个未声明内存限制的服务**的
Guest RAM，不修改上游文件、显式内存限制或构建预算。报告的
`default_memory_mib_override` 记录该值，未指定时为 `null`。不同内存预算的
结果必须分开统计，不可回填默认轮次。

对比 Guest 内核时，显式传 `--guest-kernel linux` 或 `--guest-kernel rust-native`
（RNGK，需 CLI 已内嵌对应内核）。该选项同时用于 Dockerfile 构建、服务启动
和探针命令。脚本不继承外部 `PVISOR_GUEST_KERNEL`；未指定时保留 CLI 自动
选择，报告中 `guest_kernel` 为 `auto`，不能据此断言使用了哪种内核。
对比运行阶段时应核对两轮的 `compose_sha256` 和 `images` 摘要，区分复用
镜像与从源码构建。选中子集的通过率与全量 `passed / 39` 分开报告。
HTTP 重试期间，若无自动重启策略的服务已终止，探针立即失败并记录退出码；
仍在运行或允许自动重启的服务保留原等待预算。

`spring-postgres` 的上游文件没有声明依赖关系。默认仍然一次启动整个项目。
可选 `--spring-db-first` 只对这个项目先执行 `up --wait --no-build db`，
通过 `pg_isready -h 127.0.0.1` 确认数据库可接受 TCP 连接后，再启动整个项目。
两步共用启动预算，不重启失败的后端。报告记录 `spring_db_first` 和各项目
的 `startup`；`postgres-first` 不是默认一次启动的成绩。例如：

```bash
python3 examples/pvisor/08-compose-apps/deploy_awesome.py \
  --binary target/release/pvisor --archive target/awesome-compose.tar.gz \
  --all --timeout 600 --build-timeout 900 --default-memory-mib 1536 \
  --spring-db-first --publish-udp --elk-search-first
```

`--publish-udp` 允许上游声明的 IPv4 UDP 端口在隔离网络内发布，报告记录
`publish_udp`。预检脚本也接受同名选项，只检查配置，不绑定端口。
`--elk-search-first` 只为 ELK 分阶段启动：先以 `up -d` 启动 Elasticsearch，
允许它在启动预算内从初始 `unhealthy` 恢复；同一实例通过上游健康检查后
才对全栈执行 `up --wait --no-build`。不修改检查命令、重试次数或间隔。
报告中标记为 `elasticsearch-first`，不计入默认启动成绩。
ELK 样例使用文件输入；检查 TCP/UDP 端口映射、Logstash
输出计数、Elasticsearch 中的 Nginx 日志和 Kibana 就绪状态，不将它视为
UDP 收发测试。pgAdmin 使用 `[::]:80`，需重新构建启用双栈监听的 Linux
固件（`mise run fw -- build -j4`），不能沿用旧的 IPv4-only 固件。

只有以下条件**全部**满足才算成功：

1. 所有服务启动，声明的健康条件通过，`compose ps -q` 返回预期数量的运行实例。
2. 使用 `compose port` 查询实际端点，运行 [应用探针](awesome_probes.py)。
   例如连续两次请求验证 Redis 计数递增、通过反向代理读取数据库样例行、
   安装 WordPress 后读取站点标题。前端检查 HTML、脚本及适用的后端 API，
   不运行浏览器。Nginx + Node.js 先直连验证两个上游，再连续请求代理两次；
   Spring 还需查询到应用初始化的 `greetings` 表中唯一的 `Docker` 记录。
   Gitea、pgAdmin 的 HTTP 与 PostgreSQL 查询是分开检查的，
   不证明应用已配置连接该数据库。
3. 探针后仍是同一组运行实例。执行 `down -v` 后没有 Session 记录、卷目录或
   非内置网络。启动或业务失败也尝试清理，清理失败则停止后续项目。

查看启动时打印的 `live-report.json`。报告逐项目更新，包含阶段、验收项、镜像
摘要、超时设置和清理结果。`counts.passed / counts.corpus` 是全量已验证比例，
分母固定为 39；`--case` 只决定本次选择，不缩小总分母。`not_run` 含未选或因清理
失败未执行的项目。任何选中项未通过均返回非零，包括 `blocked`，所以目前 `--all`
会返回非零。原始日志、容器存储和上游输入可能含凭据，**不要共享整个运行目录**。
本项不证明跨重建持久化、自动重启、浏览器交互或生产可用性。

## 单独验收网络应用（改编）

使用上面的固定归档、Linux x86-64/KVM 及内建 WireGuard 的新版固件。
每个命令独立拉取镜像，使用私有存储、动态 `127.0.0.1` 端口和命名卷，
每台 VM 默认 1024 MiB。只在受信任的测试机运行。报告位于启动时打印的
`.work/network-*/network-report.json`，以 `profile: adapted` 标明改编，
分别记录原始文件和实际配置摘要。不要共享运行目录、日志或卷。

```bash
python3 examples/pvisor/08-compose-apps/deploy_network_apps.py \
  --archive target/awesome-compose.tar.gz --binary target/release/pvisor --case wireguard

python3 examples/pvisor/08-compose-apps/deploy_network_apps.py \
  --archive target/awesome-compose.tar.gz --binary target/release/pvisor --case pihole-cloudflared-DoH
```

- WireGuard：不授予 `SYS_MODULE`，不挂载宿主的配置、模块或头文件目录。
  仅允许 `NET_ADMIN`，保留上游的 `src_valid_mark=1`，使用 `pid: private`
  启动镜像的 s6，关闭配置二维码输出。服务端初始化后，第二台测试 VM
  只读挂载同一临时配置卷，使用自动生成的 `peer1`。测试机在隔离网络
  命名空间里中继两个已发布 UDP 端口的数据报。必须发生握手，双向流量
  非零且隧道内三次 ping 均收到回复。不验证公网 VPN、NAT 或任意 UDP 出站。
- Pi-hole：宿主需安装 `dig`。此项**需要公网访问**，只在宿主回环地址发布
  端口，并非无外网命名空间验收。允许服务请求的 `NET_ADMIN`、`SYS_NICE`
  和 `SYS_TIME`，不复用示例密码。由于 virtio-fs 不接受运行时 `setcap`，
  先把原始 FTL 可执行文件复制到 Guest 的临时 devtmpfs，再运行官方入口，
  不给宿主文件添加权限。检查 FTL 用户、管理登录页、两个服务的 TCP/UDP
  DNS A 记录、Pi-hole 的转发日志及 dnscrypt-proxy 的 Cloudflare DoH 就绪日志。
  不测试 DHCP、NTP、管理登录认证或广告拦截效果。

只检查原始文件的运行时声明时，可给 `check_awesome.py` 加
`--publish-udp --allow-guest-cap NET_ADMIN --allow-guest-cap SYS_NICE --allow-guest-cap SYS_TIME`。
该预检不做上述改编，不校验宿主挂载的可用性，仍拒绝 `SYS_MODULE`。

## 场景与来源

| 场景 | 上游参考 | 业务验收 |
| --- | --- | --- |
| WordPress + MariaDB | [Awesome Compose WordPress](https://github.com/docker/awesome-compose/tree/master/wordpress-mysql) | HTTP 安装站点、通过 WordPress API 发布文章、HTTP 读取、down/up 后再次读取 |
| Gitea rootless + PostgreSQL | [Gitea 1.24 rootless 安装](https://docs.gitea.com/1.24/installation/install-with-docker-rootless) | HTTP 注册用户、REST API 创建带初始提交的仓库、down/up 后读取仓库 |
| Nginx + Grafana OSS | [Grafana Docker 安装](https://grafana.com/docs/grafana/latest/setup-grafana/installation/docker/) | 通过 Nginx 访问健康接口、认证创建 dashboard、down/up 后读取 dashboard |
| Nextcloud + PostgreSQL + Redis | [官方容器示例](https://github.com/nextcloud/docker/blob/master/.examples/docker-compose/insecure/postgres/apache/compose.yaml) | WebDAV 二进制 PUT/GET/PROPFIND、独立未认证访问拒绝、重建后读取及删除 |
| MinIO + Nginx | [官方 Compose 示例](https://github.com/minio/minio/blob/master/docs/orchestration/docker-compose/docker-compose.yaml) | SigV4 创建 bucket、1 MiB 二进制对象读写/列表、认证拒绝、重建后读取及删除 |
| Celery + Redis + Flower | [Flower 镜像](https://github.com/mher/flower/blob/v2.0.1/Dockerfile) | 认证发现真实 worker、prefork 执行后台任务、Redis AOF 结果跨重建保留 |
| SeaweedFS + Nginx | [SeaweedFS 3.80](https://github.com/seaweedfs/seaweedfs/tree/3.80) | 独立的 S3 case，使用同一 SigV4/二进制对象断言；不计作 MinIO 通过 |
| CouchDB + Nginx | [CouchDB 3.4.3 官方镜像](https://github.com/apache/couchdb-docker/tree/main/3.4.3) | 文档/64 KiB 附件、Mango 查询、旧 revision 冲突拒绝、重建保留及删除 |
| RabbitMQ + Nginx | [RabbitMQ 官方镜像](https://github.com/docker-library/docs/tree/master/rabbitmq) | 真实 durable queue/persistent message，通过管理 HTTP API 发布/消费/重新入队、重建保留及确认删除；不是 AMQP 客户端协议验收 |
| Prometheus + Grafana | [Prometheus 3.5.0](https://github.com/prometheus/prometheus/tree/v3.5.0) | init 服务初始化非 root 卷、真实 self-scrape、Grafana 数据源代理查询、历史样本及 dashboard 跨重建保留 |

这些是针对 pVisor 当前 Compose 子集的**明确改编配置**，不是上游文件原样兼容的声明：

- 这些改编配置不依赖 `restart` 策略、自定义网络、`expose` 或 Docker secrets。
  默认项目网络仍连接各服务；这不等价于实现自动重启或网络分区。
- 发布的 HTTP 端口只绑定 `127.0.0.1`，由 runner 选择空闲端口。
- 使用固定应用版本/数据库版本族，实际拉取的 manifest digest 写入报告。
  WordPress 示例的旧 MariaDB 10.6 改为 11.4；Gitea 示例的 PostgreSQL 14 改为 16。
- 绑定数据目录改为 pVisor 管理的命名卷；增加数据库健康条件与显式 VM 预算。
- Gitea 关闭 SSH，只测 HTTP/API；使用安装锁定配置自动初始化数据库。
  Grafana 关闭遥测和更新检查，另外增加 Nginx 反向代理。
- Nextcloud 固定为 31.0.10 Apache/PostgreSQL 16，使用 Redis 密码及命名卷，
  Redis `/data` 也显式声明命名卷，避免 `down/up` 留下旧匿名 RDB 卷；
  去掉上游 cron、restart 和 SELinux `:z/:Z`，不宣称 cron/TLS/升级已验证。
- MinIO 默认尝试官方示例所用的 2025-09-06 镜像，显式源码构建模式固定为
  官方 `RELEASE.2025-09-07T16-13-09Z`；改为单实例命名卷和 Nginx；
  不测试四节点分布式、故障转移或 erasure coding。只绑定 S3 端口，不发布 console。
- Celery/Flower 共用 `mher/flower:2.0.1` 的实际 Celery/Redis 依赖；
  只读挂载 `tasks.py` 中的加法任务，不用同步本地函数替代队列执行。
  Redis 配置密码和 AOF，Flower 配置 Basic Auth；不宣称 Flower 历史本身持久化。
  镜像声明了 `/data` volume，worker 和 Flower 分别使用明确命名卷，避免
  默认 `down/up` 后留下上一代无法重新关联的匿名卷；最终 `down -v` 清理三者。
- Flower API 显式请求 `refresh=1` 重新 inspect worker，避免把首次 inspect
  早于 worker 就绪造成的空缓存误判为队列故障。
- SeaweedFS 使用单实例 `weed server -s3`，内部 master/volume/filer/gateway
  不是跨 VM 集群，不验证副本和故障转移。仅 Nginx 的 S3 HTTP 端口发布到 loopback。
  随机 S3 凭证 JSON 仅生成在私有 `.work`，只读挂载，成功清理后删除。
- CouchDB 使用单节点配置和数据库命名卷；Nginx 代理 HTTP，强制有效用户。
  init 服务创建并授权持久化 database 子目录；只读 INI 挂在 `/run`，
  启动前复制到 guest 私有 rootfs，再 exec 官方 Tini/入口脚本准备权限并降权。
  不忽略 chown 失败，不放开宿主绑定；实际检查 Erlang 数据库进程的 real/effective/
  saved/fs UID 均为 5984，重建后也检查。不能直接以非 root 跳过官方入口的准备，
  因为 `NODENAME` 仍需要修改镜像内的 `vm.args`。
  测试 revision 冲突，不覆盖复制、分片或集群故障恢复。
- RabbitMQ 使用管理插件镜像、稳定的 `RABBITMQ_NODENAME=rabbit@localhost`，
  避免每次 VM 启动的 hostname 变化切换 Mnesia 数据目录。
  单节点内存高水位显式设为 256 MiB、disk free limit 为 64 MiB，仅用于本地验收。
  Nginx 保留编码的 `%2F` vhost；不发布 AMQP 或 Erlang distribution 端口。
- Prometheus 使用官方非 root 用户，一次性 `init` 服务创建并授权卷内 data 子目录，
  通过 `service_completed_successfully` 依赖启动；不是把 init 退出当作服务故障。
  不只对空卷执行 chown：空卷在后续镜像首次挂载时仍会被 image volume copy-up 初始化；
  有 data/database 子目录后，不会把 init 的权限准备重新覆盖。
  每秒采集自身指标，Grafana 通过项目 DNS 访问 Prometheus，只有 Grafana 发布 loopback 端口。
  历史查询使用重建前保存的具体时间与 process-start 值，并要求重建后产生更新的值，
  不能用同名新样本冒充旧 WAL 数据。
- 密码每次随机生成，仅通过进程环境及应用的私有运行存储传递，不写入源配置和公开报告。

Runner 另行下载 Awesome Compose 的 WordPress、Flask/Redis，
以及 Nextcloud、MinIO 的上游原文件，
执行 **config 校验**，记录来源 URL、下载内容 SHA-256 和原始错误。
不会自动删除未知字段来使原配置通过，也不会把这个校验当作部署成功。

## 复测原始 Awesome Compose 项目

`check_awesome.py` 独立于部署 runner。它校验固定上游归档的 SHA-256，
在临时目录解包，使用独立 Docker Compose 可执行文件（本次对照为 v5.8.1）
枚举项目和构建参数。不会连接宿主 Docker daemon、拉镜像、启动服务或执行 Dockerfile。
从仓库根目录运行：

```bash
mkdir -p target
curl -fL https://codeload.github.com/docker/awesome-compose/tar.gz/2fee7d3e736cd8a6576bdbc8ac8b85508b5f5959 \
  -o target/awesome-compose.tar.gz
python3 examples/pvisor/08-compose-apps/check_awesome.py \
  --archive target/awesome-compose.tar.gz --binary target/debug/pvisor \
  --docker-compose /path/to/docker-compose > target/awesome-report.json
jq .counts target/awesome-report.json
```

以 `project_preflight` 为主要指标：固定 39 个项目，必须通过 `config` 且服务清单一致；
上游有本地构建的项目还必须通过 `compose build --check`。
`all_build_projects` 把配置未通过的本地构建项目也算作失败（固定 27 个），
`compose_build` 只统计能加载配置的构建项目。`standalone_build` 分别检查
36 个服务，不受 pVisor 是否能解析整个项目影响。双向 JSON 导出只检查能否解析。
`runtime_config` 单独统计 `config -q --check-runtime`，即 39 个项目中有多少
没有已知的 VM 配置阻塞项。这个指标不改变 `project_preflight` 的分子或分母。
例如，能解析并保留 `network_mode: host` 不代表 VM 可以共享宿主网络。
报告用 `null` 表示通过，字符串记录首个错误；上游清单变化或工具运行异常会中止计分。
报告中可能包含本地路径。预检通过不代表镜像可构建、外部服务可用或应用部署成功。

## 运行

需要 Linux x86_64/KVM、已构建的 pVisor CLI/固件、Python 3.10+、
Docker Hub 网络访问和数 GB 可用磁盘。镜像版本用于隔离测试，不构成生产安全或升级建议。

```bash
python3 examples/pvisor/08-compose-apps/deploy.py \
  --binary target/debug/pvisor
```

CLI 必须能找到匹配的固件（例如 `target/debug/libkrunfw.so.5`）。
可传 `--case wordpress`、`--case gitea`、`--case grafana`、`--case nextcloud`、
`--case minio`、`--case celery`、`--case seaweedfs`、`--case couchdb`、
`--case rabbitmq`、`--case monitoring`；可重复指定，省略则运行全部十个。
默认共用 `target/compose-acceptance/images` 镜像缓存；已有
`PVISOR_IMAGE_STORE` 环境变量优先。

例如只运行数据库、消息队列和监控场景：

```bash
python3 examples/pvisor/08-compose-apps/deploy.py --binary target/debug/pvisor \
  --case couchdb --case rabbitmq --case monitoring
```

若 MinIO 官方镜像访问被 registry 拒绝，默认路径仍记录为拉取失败，不尝试
未知第三方镜像。当前可显式构建固定的官方源码（需 Python 3.12+、Go 1.24+、
GitHub 及 Go module 网络访问，首次编译会下载依赖）：

```bash
python3 examples/pvisor/08-compose-apps/build_minio.py
python3 examples/pvisor/08-compose-apps/deploy.py --binary target/debug/pvisor \
  --case minio --minio-build-manifest target/compose-acceptance/minio-source/build.json
```

构建脚本核对固定源码归档 SHA-256，每次从新解压的源码编译 Linux amd64 静态二进制，
保留 Go module 缓存，并记录源码、go.mod、编译器和产物摘要。
Runner 再核对二进制摘要，通过 pVisor build 打包 Alpine 基础镜像、真实 MinIO
二进制及 AGPL 许可证，只拉取 Nginx，不对本地 MinIO tag 执行 registry pull。
本地镜像和源码构建来源明确写入报告；不发布镜像，不宣称为官方预构建镜像。
`--case seaweedfs` 是另一实现的独立 S3 验收，不能代替 MinIO 的结果。

新镜像可能需要数 GB 下载与解压空间。每个栈顺序部署并清理，不同时保留全部栈。
Nextcloud 安装和 Flower worker 发现默认各有 150 秒就绪预算，Celery 结果等待
45 秒，S3 单操作 30 秒；这些是本地验收上限，不是性能承诺。
可显式传 `--nextcloud-install-timeout 600` 测试较慢的首次初始化：
报告记录所选预算及实际安装就绪耗时，初始化期间每分钟采集进程状态和文件数量。
这个选项不改变 rsync/ownership 或业务断言。

Runner 的二进制 HTTP、方法、JSON/form、cookie 隔离、错误脱敏，
以及本地 MinIO 构建的摘要拒绝和拉取范围可独立回归：

```bash
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover \
  -s examples/pvisor/08-compose-apps -p 'test_*.py' -v
```

这些 loopback 单测只校验 runner，不替代真实应用/KVM 的业务验收。
Runner 按当前 Session v4 的 `session.json` 读取身份、容器 Profile 和状态；
成功退出的初始化服务对应 `terminal` 状态及退出码 0。清理后残留的 Session
或卷目录都会使验收失败，不会因旧记录文件名消失而误判清理成功。

### 数据库 socket 的历史诊断对照

默认配置保留 MariaDB `/run/mysqld`、PostgreSQL `/var/run/postgresql`
socket 目录，修复后的运行时已通过，不需要以下绕过。若复测旧运行时在根文件系统上创建 Unix socket 报
`Operation not permitted`，可另跑明确标注的应用配置对照：

```bash
python3 examples/pvisor/08-compose-apps/deploy.py \
  --binary target/debug/pvisor --case wordpress --case gitea \
  --database-sockets-in-shm
```

该选项显式设置数据库 socket 目录为 guest 已有的 tmpfs `/dev/shm`，
PostgreSQL 同时设置 `PGHOST`，并在显式对照模式下将其原本的空
`/var/run/postgresql` 目录替换为指向 `/dev/shm` 的 symlink：官方入口脚本
在执行初始化 SQL 时会清空 `PGHOST`，所以只改客户端环境不够。
默认模式不修改目录，非空目录也不会递归删除。MariaDB 不修改入口脚本。
这个选项本身只是应用配置绕过，不能作为根文件系统 Unix socket 修复证据，也不代表
Compose 已支持 `tmpfs`。默认失败和对照结果保存在不同运行目录，报告的
`database_socket_variant` 明确区分 `default` 与 `dev-shm`。

HTTP 普通请求超时为 10 秒；Gitea 首次创建带初始提交的仓库涉及 Git
子进程和磁盘写入，单独使用 60 秒上限并在报告记录实际耗时和上限。
这个上限不是性能 SLA；请求超时也不能单独证明运行时有功能缺陷。

每次运行在本目录被忽略的 `.work/<唯一运行目录>/` 中建立独立私有容器存储，
保存脱敏日志和增量 `report.json`。每个场景完成后执行 `down -v`；
失败也会收集日志并尝试清理。容器记录和卷目录都必须清空；
清理失败单独记录并使 runner 返回非零，
不要将清理失败当作成功。

报告明确区分原文件校验、拉取、部署、业务断言、持久化和清理。
一个场景失败不阻止其余场景执行；任何部署/业务/清理失败使总退出码非零。
运行目录可能含应用自行生成的密钥与数据库，不应复制或公开整个 `.work/`；
共享时仅使用 runner 生成的脱敏报告与日志。

## 证据边界

以本次生成的报告为准，不预先假定应用能够启动。通过表示本地 HTTP/API
工作流及命名卷重建验收通过，不代表上游完整 Compose 配置兼容、
生产部署、TLS、邮件、SSH、故障自动重启、备份或跨平台已经验证。

在 [2026-11-14 的 Linux x86_64/KVM 验收](https://github.com/DeepLinkNext/pVisor/blob/492b19957b7acc1e9f0112b62d4c49232cec0418/examples/pvisor/08-compose-apps/RESULTS.md)
中，十组改编配置分别通过了业务和重建持久化检查，并非一次全量运行的结果。
WordPress、Gitea 复验使用默认数据库 socket 路径。以下结果有额外条件：

| 场景 | 通过条件 | 不能据此认定 |
| --- | --- | --- |
| Nextcloud | 修复管理卷符号链接所有权后，首次安装预算设为 600 秒 | 默认 150 秒预算足够 |
| MinIO | 从固定版本的官方源码构建 | Quay 镜像可拉取（当时返回 401） |
| CouchDB | 复用本地缓存镜像 | 远端 TLS 拉取已恢复 |

旧清理判据曾漏掉 Redis 的匿名卷，不能只看 `down -v` 的退出码。
另一次并行 KVM 回归中，依赖检查与失败收集读到的迁移服务退出码不一致
（137 与 0）；串行复验通过不能解释该差异。
