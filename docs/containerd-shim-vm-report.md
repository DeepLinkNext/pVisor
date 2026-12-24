# pVisor containerd shim（VM 模式）测试报告

| 项目 | 内容 |
| --- | --- |
| 被测组件 | `containerd-shim-pvisor-v2`（x86_64-musl 静态构建，`--features vm`，SHA-256 `0b7a401c2b6a2cb4c103ce879bcf66ab88ac64e5c4db2fc7b404146271d4be72`） |
| 测试环境 | Ubuntu 24.04 / containerd v2.2.5 / Kubernetes v1.36.2（kubeadm + Cilium CNI）/ AMD KVM 物理机 |
| 测试条件 | kubelet 全程运行、真实 CRI/CNI 调度、真实 kubelet 生成 OCI spec；节点无公网出口 |
| 测试方式 | 功能:RuntimeClass `pvisor` + kubectl/crictl/ctr 端到端 + OpenSandbox SDK + 单元测试 + 静态检查；压力:单节点分批加压密度摸底 |

## 一、功能测试

### 结论

| 维度 | 结果 |
| --- | --- |
| 功能回归 | **42 项通过 / 0 项失败**（详见下文明细） |
| 工程门禁 | clippy + rustfmt + rustdoc 零告警；单元测试与契约测试通过 |
| 生产判定 | **VM 模式达到生产替换标准**；部署侧限制见第三节 |

### 1. 任务生命周期（7 项）

| # | 测试项 | 验证方法 | 结果 |
| --- | --- | --- | --- |
| 1.1 | Pod 调度与就绪 | RuntimeClass + VM 注解 Pod → `Running/Ready` | ✅ |
| 1.2 | CNI 集成 | Pod IP 由 Cilium 正常分配 | ✅ |
| 1.3 | exec 退出码传播 | `kubectl exec -- sh -c "exit 7"` → 客户端收到 rc=7 | ✅ |
| 1.4 | workload 异常退出上报 | 容器 `exit 3` → Pod status `exitCode: 3` | ✅ |
| 1.5 | 优雅终止 | Pod 删除 → SIGTERM → 上报 exit 143 | ✅ |
| 1.6 | 故障自动恢复 | CrashLoop 后 kubelet 自动重启、恢复 Running | ✅ |
| 1.7 | 宿主内核路径任务 | `ctr` create/start/exit（宿主内核）+ 容器档 cgroup/rootfs 隔离 | ✅ |

### 2. 执行与 IO 流（8 项）

| # | 测试项 | 验证方法 | 结果 |
| --- | --- | --- | --- |
| 2.1 | guest 内核隔离 | workload `uname -r` = 6.12.109（宿主 6.8.0-49） | ✅ |
| 2.2 | 日志-stdout | `kubectl logs` 完整输出 | ✅ |
| 2.3 | 日志-stderr | `echo x 1>&2` 出现在 `kubectl logs` | ✅ |
| 2.4 | exec 基础语义 | 裸命令 / `sh -c` / 参数传递 | ✅ |
| 2.5 | exec stdin 管道 | `kubectl exec -i -- cat` 往返 | ✅ |
| 2.6 | exec 大流量 | 1MiB 输出完整无截断 | ✅ |
| 2.7 | exec 并发与长连接 | 3 路并行、5 路并发互不干扰；31s 长连接正常 | ✅ |
| 2.8 | tty exec | 真实客户端 PTY 下 `isatty(0/1)=True`，窗口尺寸 37x91 生效 | ✅ |

### 3. VM 参数与注解（7 项）

| # | 测试项 | 验证方法 | 结果 |
| --- | --- | --- | --- |
| 3.1 | `vm.cpus` | 注解 =1 → guest 1 核 | ✅ |
| 3.2 | `vm.memory-mib` | 注解 =256 → guest MemTotal 约 264MiB（1024 → 约 1019MiB） | ✅ |
| 3.3 | guest hostname | `uname -n` 正常 | ✅ |
| 3.4 | `vm.log` 诊断 | bundle 内生成 `pvisor-vm.log`，不混入 workload 输出 | ✅ |
| 3.5 | `vm.exec=off` 运行 | `io.pvisor.vm.exec=off` 下 workload 正常执行、输出正常 | ✅ |
| 3.6 | `vm.exec=off` exec | shim 立即返回拒绝（约 0.11s），不挂死 | ✅ |
| 3.7 | 可写 rootfs | exec 内文件写读（virtio-fs 双向） | ✅ |

### 4. 网络能力（7 项）

| # | 测试项 | 验证方法 | 结果 |
| --- | --- | --- | --- |
| 4.1 | 默认关闭 | `off` 模式 → guest 无 eth0（仅 lo）；execd bridge 44772 仍可达 | ✅ |
| 4.2 | public 模式 | 内网 registry2:443 连通（HTTPS 401），ClusterIP 可访问 | ✅ |
| 4.3 | allowlist 放行 | 主机名 + `private:`、IP/ClusterIP、Service DNS 白名单连通 | ✅ |
| 4.4 | allowlist 拒绝 | 白名单外主机、直连 ClusterIP、未授权域名拒绝 | ✅ |
| 4.5 | 合成 DNS | guest resolv.conf → 192.0.2.1，域名解析正常 | ✅ |
| 4.6 | 非法注解 | 未知模式/格式错误/旧语法 fail-closed 拒绝（不静默降级） | ✅ |
| 4.7 | 流量审计 | VM 正常退出输出 per-target allowed/denied/failed 计数 | ✅ |

### 5. 隔离与稳定性（4 项）

| # | 测试项 | 验证方法 | 结果 |
| --- | --- | --- | --- |
| 5.1 | 同 Pod 多 VM 容器 | 双容器独立 Ready | ✅ |
| 5.2 | 容器间文件隔离 | 同 Pod 两 VM 容器文件作用域互不可见 | ✅ |
| 5.3 | 稳定性窗口 | 60s 观测：0 重启、containerID/PodIP 稳定、无 sandbox 重建 | ✅ |
| 5.4 | 事件发布 | containerd task 事件正常发出 | ✅ |

### 6. 资源治理与节点健康（5 项）

| # | 测试项 | 验证方法 | 结果 |
| --- | --- | --- | --- |
| 6.1 | 无 shim 进程残留 | 全部删除后 pgrep = 0 | ✅ |
| 6.2 | 无运行时 socket 残留 | `/run/pvisor-*` = 0 | ✅ |
| 6.3 | 无 VM runner 残留 | 任务删除后进程清零 | ✅ |
| 6.4 | 业务零影响 | 节点 Ready、业务 Pod 正常、containerd/kubelet active | ✅ |
| 6.5 | 镜像/临时文件回收 | 测试对象与临时文件清理干净 | ✅ |

### 7. 工程门禁（4 项）

| # | 测试项 | 结果 |
| --- | --- | --- |
| 7.1 | cargo clippy（`-D warnings`，musl 目标；shim/guest） | ✅ 零告警 |
| 7.2 | rustfmt | ✅ |
| 7.3 | 单元测试与契约测试 | ✅ shim 136 passed / 2 ignored；guest 46/8 ignored；API 契约与 doctests 通过 |
| 7.4 | 交叉构建（musl 静态 PIE，内嵌 guest 内核 6.12.109） | ✅ 产物 18.4MB 静态二进制 |

## 二、压力测试

### 结论

| 维度 | 结果 |
| --- | --- |
| 单节点密度 | **空载 6,000 VM/节点实测（4,079 Pod，节点可用内存 98GiB）；真实负载（每沙盒 128MB 工作集触页）1,839 VM/节点（节点可用内存 79.5GiB）** |
| 单沙盒开销 | 空载全栈约 58MB（runner 约 52MB）；真实负载全栈约 200MB（runner 188.1MB） |
| 稳定性与安全性 | 批次全收敛、零失败、节点无残留；开销随规模线性且零漂移 |

### 1. 测试环境与方法

worker 节点 255 vCPU / 503GiB DRAM，与常驻业务容器共存；沙盒规格 1 vCPU / 256MiB guest，网络关闭（基础 VM 内存开销），经 RuntimeClass + Pod 注解接入，逐 Pod 提交、100 个/批、批间全收敛，节点可用内存低于 80GiB 安全线自动停机。空载超高密度批次以多 VM 容器 Pod 承载（4,079 Pod 承载 6,000 个独立 VM，每个 VM 容器规格与单 VM 容器一致）。
两轮 Pod 镜像：第一轮用 `busybox:1.36-amd64`（空载 `sleep infinity`）；第二轮用 `python:3.12-slim`（guest 内 python3 分配 128MB 工作集逐页触页，每 20-30s 一次计算突发）。

### 2. 结果

| 指标 | 第一轮空载 | 第二轮真实负载 |
| --- | --- | --- |
| 负载形态 | busybox `sleep infinity` | guest 内 python3 分配 128MB 工作集逐页触页，每 20-30s 一次计算突发 |
| 密度（80GiB 安全线） | 6,000 VM/节点（4,079 Pod） | 1,839 VM/节点 |
| 单沙盒宿主开销 | 全栈约 58MB（runner 约 52MB） | 全栈约 200MB（runner 188.1MB） |
| 开销稳定性 | 线性，零失败 | 线性，零失败 |
| 归一化密度 | 约 11,930 沙盒/TB DRAM | 约 3,660 沙盒/TB DRAM |

### 3. 单沙盒成本模型(容量规划)

空载固定底约 58MB（runner 约 52MB）；guest 未触碰的页在宿主上不占内存（KVM 按需分页），已触碰页按约 1.04× 计入宿主内存，全程无放大无泄漏。128MB Python 工作集负载实测全栈约 200MB/VM。

### 4. 外部方案公开数据的对照

下表只陈述各系统**自报**的数值：pVisor 一行为本报告实测，DSec 一行为其公开报告中的生产运行点。

| 方案 | 自报运行点 | 出处 |
| --- | --- | --- |
| pVisor（本报告） | 空载 6,000 VM/节点；128 MB 触页负载 1,839 VM/节点（255 vCPU / 503 GiB 节点，guest 1 vCPU / 256 MiB） | 本报告 §二 |
| DSec 容器后端 | 生产节点稳定运行至少 3,200 个容器 | [DSec §1、§4.3](https://arxiv.org/html/2609.22978v1#S4.SS3)（arXiv 2609.22978v1，2026-09-19） |
| DSec microVM 后端 | 生产节点稳定运行至少 800 个 microVM | 同上 |

DSec 明确这些数字是“demonstrated operating points rather than hard limits”，其报告未给出各后端生产节点的逐项规格或按 DRAM 归一化的密度；报告另自报一个规模单元约 160 个 CPU 节点、约 250 TB DRAM、峰值并发约 38 万（[§2.4](https://arxiv.org/html/2609.22978v1#S2.SS4)）。AgentENV 与 E2B 的公开仓库与文档（[AgentENV](https://github.com/kvcache-ai/AgentENV)、[E2B](https://github.com/e2b-dev/infra)）未给出每节点密度，因此本文不列。

## 三、集成测试

OpenSandbox server v0.2.2（execd v1.1.0）配合 BatchSandbox 模板验证 VM 档 SDK 全参数回归，覆盖生命周期、env/metadata、命令前后台与会话、文件操作、network_policy、ttl/renew、hostPath volume、resource、metrics 及定向 e2e 探针。

### 结论

| 档位 | 回归结果 | 说明 |
| --- | --- | --- |
| pVisor VM | **27 通过 / 0 失败** | 字符串命令、文件 API、网络策略、TTL、续期、卷、资源规格与清理全部通过 |

### 已知限制

| 项 | 行为 |
| --- | --- |
| SDK/execd 版本组合 | SDK 1.1.1 的 argv 列表命令被 execd v1.1.0 拒绝（`RunCommandRequest.Command` 必填）；字符串命令正常。`commands.set_env` 写入的值带字面单引号（如 `"'persisted-value'"`）；无效 key 仍被拒绝 |
| lifecycle hooks | `preStart` / `periodic` hooks 不执行 |
| pause/resume | resume 失败：`Cannot resume sandbox in phase Succeed, expected Paused` |
| snapshot | API 接受创建并返回 id，但节点控制器未配置 snapshot registry，状态为 `Failed / RegistryNotConfigured` |
| NetworkPolicy target | SDK 使用 FQDN/wildcard；egress sidecar v1.1.7 的 DNS+nft 动态放行不支持带端口的 FQDN target |

### 1. 私有镜像拉取

`SandboxImageSpec(image=..., auth=SandboxImageAuth(username=..., password=...))` 端到端验证通过：私有仓库的 SWE-bench 镜像（未带凭据时返回 401）在 VM 档创建成功、exec 正常（guest 6.12.109 / 镜像 Ubuntu 20.04）。两个部署要点：带 auth 时 server 临时 pull secret 会替换模板 `imagePullSecrets`（基础镜像 execd/egress 需节点预缓存或节点级凭据）；冷拉大镜像可能超 SDK 默认 `request_timeout=180`（server 同步等就绪，内部 300s）。

### 2. 性能中位数

9 轮独立沙箱（SDK resource 1 vCPU / 512 MiB；VM 档 2 vCPU / 1024 MiB 模板）中位数：

| 指标 | native runc | pVisor container | pVisor VM |
| --- | --- | --- | --- |
| 沙箱创建→就绪（中位 / p95） | 2.05s / 3.05s | 2.05s / 2.05s | 2.05s / 2.06s |
| 单次命令往返（中位） | 1.03s | 1.03s | 1.08s |
| 销毁（中位） | 0.01s | 0.01s | 0.01s |

**结论：三档创建与销毁持平，VM 档命令往返仅 +0.05s**（1.080s vs 1.032s）；当前 shape-derived 模板（1 vCPU / 256 MiB guest）下 VM 命令往返为 1.08s（+0.05s）。

### 3. 启动耗时拆解

| 口径 | 耗时 | 构成 |
| --- | --- | --- |
| 最小 VM 本体（VMM 起 → guest init 读取启动配置；5 次采样） | **63ms（62–73ms）** | 内嵌内核无固件加载、小内存 guest；virtio 设备激活到 init 读取约 10ms |
| Pod 全程（2 vCPU / 1024 MiB + execd 注入 + 健康探针；API POST → container Running，10 次） | **0.76s（0.76–0.77s）** | 控制面+调度+CNI+shim/容器启动；VM 本体约 63ms；/ping 探针就绪中位 4.65s |
| SDK 全链路（create → ready；2 vCPU / 1024 MiB 模板） | **2.05s** | 上述之外再加注入 staging、egress 门等待、server 1s 轮询发现与健康检查粒度 |

结论：Pod 启动 0.76s、VM 本体约 63ms；SDK 端到端 2.05s 主要受 k8s 控制面与 server 侧 1s 轮询/探针粒度约束，VM 化本身开销为几十毫秒级。

### 4. 并发与端口暴露

单沙箱（2 vCPU / 512 MiB）直接 `kubectl exec echo`：

| 并发客户端 | 成功 | 延迟中位 / p95 | 吞吐 |
| --- | --- | --- | --- |
| 1 | 10/10 | 0.11s / 0.13s | 8.7 次/秒 |
| 8 | 40/40 | 0.14s / 0.17s | 52.4 次/秒 |
| 32 | 64/64 | 0.29s / 0.32s | 102.9 次/秒 |

自动端口暴露（guest 开始监听 → podIP 可连接）4 次触发实测 0.021–0.195s；`auto_expose` 在启动及就绪后 10s 内按 100ms 轮询、稳态按 500ms 轮询，每端口一个代理进程。

## 四、环境受限项

| 项 | 说明 |
| --- | --- |
| 公网出站 | 测试节点无公网出口，公网目标 allowlist 连通性无法在该节点验证（策略路径与内网源等价，已覆盖） |

## 五、语义说明

| 项 | 行为 |
| --- | --- |
| 停止语义 | VM 停止 = 销毁 VM；退出码正确合成上报（143），guest 内信号处理/preStop 类逻辑不执行 |
| 流量审计 | 正常 guest 退出输出 `vm network snapshot` 计数；强制 SIGTERM 删除不输出该快照 |
| vm.log 生命周期 | 位于 `/run/containerd/io.containerd.runtime.v2.task/<ns>/<id>/`（tmpfs），随任务删除回收 |

## 六、设计边界

| 边界 | 影响面 |
| --- | --- |
| 端口入站范围 | `auto_expose` / 注入 bridge 仅暴露选定 TCP 端口（podIP 可达，Cilium NetworkPolicy 生效）；任意入站端口、UDP/ICMP 不支持 |
| `vm.exec=off` | 不创建 control listener 与 host proxy，exec（含 TTY）立即拒绝 |
| 宿主内核路径在 AppArmor 节点 fail-closed | 仅影响该路径的 CRI 容器；VM 模式不受影响 |
| hostNetwork Pod | 触发 containerd ≤2.2.5 上游 panic（已由上游 b32cecd3 修复），pvisor Pod 勿用 hostNetwork |

## 七、上线建议

1. **适用范围**：沙箱执行、RL rollout、SWE-bench 评测、CI 任务等"计算 + 受控出站"型负载
2. **接入方式**：RuntimeClass `pvisor` 定向调度；出站策略经 Pod 注解声明（`io.pvisor.vm.network` 系列）；OpenSandbox NetworkPolicy target 使用 FQDN/wildcard
3. **可观测**：正常退出时记录 `vm network snapshot` 流量计数
4. **容量规划**:按"约 58MB + 1.04 × 沙盒实际触页内存"估算单沙盒宿主开销
5. **灰度路径**：先单容器沙箱负载小流量验证，再扩大至批量 rollout 任务

## 八、内嵌 docker（DinD）存储驱动 A/B（2026-12-17）

同 shim / 同 guest 内核（6.12.109，netfilter+BPF）/ 同 Pod 模板，唯一变量 `--storage-driver`，各取两轮全新 Pod 中位：

| 指标 | overlay2 | vfs | 结论 |
| --- | --- | --- | --- |
| Pod → dockerd ready | 18.38s | 18.40s | 无差异，驱动不参与启动路径 |
| build 6 层×30MB + whiteout | 3.01s | 10.76s | overlay2 快 3.6× |
| docker run 大镜像（180MB，--rm） | 0.81s | 2.58s | overlay2 快 3.2× |
| docker run busybox（--rm） | 0.77s | 2.02s | overlay2 快 2.6× |
| /var/lib/docker 磁盘 | 185.8MB | 970.3MB | overlay2 省 5.2× |

结论：overlay2 支持（RENAME_WHITEOUT + overlay xattr 翻译）落地后，镜像构建与容器启停在热缓存实测下 **2.6~3.6×**、磁盘占用 **5×+**；差距随镜像层数与体积放大（vfs 逐层累积拷贝近似平方级写放大）。dockerd 默认参数（bridge/iptables/MASQ/DNAT/内嵌 DNS）在自建内核上全功能可用，无需 `--iptables=false` 等限制。

## 九、DinD 三拓扑压测（2026-12-17）

三拓扑：① VM 档 Pod → DinD → `docker run`（VM 内 runc）；② 原生 Pod → DinD → `docker run`（宿主 runc，privileged）；③ 每容器一个 pVisor VM（`pvisor run`，guest 内核 6.12.109，CLI SHA-256 `eb41f15a…`）。同节点、同 busybox/dind 镜像、`kubectl exec` 计时口径一致；容器单元 run 统一 `--network none`，①②镜像集本地预置，排除网络方差。

**①②基准条件**：①= RuntimeClass pvisor（VM 档）零特权；②= 普通 RuntimeClass + `privileged: true`（DinD 常规最低要求）。

| 指标 | ① pVisor VM DinD | ② 原生 DinD | ③ pvisor run（每容器一 VM）* |
| --- | --- | --- | --- |
| 容器单元 run（中位/p90） | 726/756ms | 350/361ms | **397/411ms** |
| 全周期（create+start+wait+rm / run-d+wait+rm，中位） | 817ms | 404ms | **406ms** |
| 并发 4 worker × 20 run（20 次总运行，墙钟） | 5.60s | 2.00s | **2.26s** |
| Pod → dockerd ready（①②） | 18.5s | 19.3s | — |
| build 6 层×30MB + whiteout（①②） | 3.34s | 1.94s | — |
| 销毁（kubectl delete --wait，①②） | 1.34s | 1.98s | — |
| 空载内存（①②，dockerd idle，预置 busybox 后进程树 RSS） | ~626MB | ~21MB | — |

结论：①的隔离税 = 稳态操作慢约 2.0~2.1×（726 vs 350ms；817 vs 404ms）+ 每实例约 605MB 内存增量（元数据逐次跨 VM FUSE 往返为主因，见 filesystem 基准），供给持平、销毁更快；换来零特权部署、VM 内核硬隔离、OverlayNet/OverlayCore 全链路管控与可快照。**③是隔离最强的形态（每容器独占 VM 内核），供给成本仅比原生 DinD 慢约 13%（397 vs 350ms），比"VM 内再跑一层 docker"快 1.8×（397 vs 726ms）**——pVisor 的 per-task VM 供给路径本身很快，慢的是 VM 内嵌套 docker/runc 那一层。

*③的外层载体为 native privileged Pod（非 pVisor container 档），原因见下方缺口 2；被测单元 `pvisor run`（CLI SHA-256 `eb41f15a62972867db47a69b4223ec25ec4648fd448cf210902125c163fed684`，0.4.0）不经过外层 runtime，每次 run 含镜像 manifest 解析。pvisor CLI 在容器内使用时 store/home 必须与宿主同名路径挂载（镜像投影元数据记录宿主绝对路径，防符号链接劫持的逐段 readlink 校验会因路径缺失 ENOENT）。

### 压测发现的产品缺口（阻塞"container 档 Pod 内起 pVisor VM"）

1. **container 档 + hostNetwork 组合会打崩 containerd**：shim 对该组合的 RunPodSandbox 返回空 sandbox id，containerd v2.2.5 对空 id nil-deref SIGSEGV（节点级故障，journal 有完整日志链）。两侧都应修：shim 不应返回空 id；containerd 不应对空 id 不设防。
2. **container 档沙盒内无法访问 /dev/kvm**：沙盒 device 策略（BPF）只放行 kubelet 默认设备集，Kvm::new() EPERM；k8s 无"仅追加设备规则"的表达（`devices:` 字段触发 shim 对 `linux.devices` 的 fail-closed 拒绝）。需 shim 支持设备白名单注解或放行 privileged devices。
3. （docker 路径）docker 无法为容器选 VM 档：moby 不把 docker label 映射为 OCI annotation，`--runtime` 名字是唯一通道，shim 侧缺一个"runtime 名→默认档"入口（如 `io.containerd.pvisor-vm.v2` 别名二进制）。

## 十、DinD 全功能验证记录（2026-12-16）

| 检查项 | 结果 |
| --- | --- |
| DOCKERD_READY | ✅ 默认参数启动（约 18s） |
| Storage Driver | ✅ overlay2 |
| Kernel / Cgroup | 6.12.109 / cgroup2（宿主 6.8.0-49，内层容器同 guest 内核） |
| MASQUERADE | ✅ POSTROUTING 规则就位 |
| PULL | ✅ 从私有 registry 拉取 busybox 成功 |
| RUN / build | ✅ docker run；3 层 build + whiteout 删除验证通过 |
| 容器出网 | ✅ 容器→docker0→NAT→guest→overlaynet→集群 echo 全链路 |
| 端口发布 | ✅ `-p 18080:80` DNAT 可访问 |
| DNS | ✅ 内嵌 DNS 解析正常（`nslookup` 返回结果） |

## 十一、RNGK（Rust native kernel）路径实测

| 项目 | 内容 |
| --- | --- |
| 被测组件 | `containerd-shim-pvisor-v2`（x86_64-musl 静态构建，`--features vm`，SHA-256 `34fbae6a698b12357189590a8d19ae5efcfe4ae040528087575d93ec0ad23ce9`；内嵌 Linux 6.12.109 与 RNGK 内核） |
| 测试环境 | 节点 58（255 vCPU / 503GiB，Ubuntu 24.04 / containerd v2.2.5 / Kubernetes v1.36.2 / Cilium 1.20.0-dev） |
| 内核选择 | 节点配置 `vm.guest_kernel=rust-native`；guest `uname -r` 为 `5.13.0`，`/proc/version` 为 Rust native kernel |
| 测试方式 | 与 Linux 内核 VM 路径使用同一套功能用例、脚本、guest 规格（1 vCPU / 256 MiB，网络关闭）、节点条件和 80GiB 可用内存安全线 |

### 1. 功能回归

| 维度 | 结果 |
| --- | --- |
| VM 核心功能（生命周期、KVM/netns/计划、payload 注入、execd HTTP、stdout/stderr、CRI stats、VM 参数/日志/exec=off、非法注解、RAM dedup、同 Pod 多 VM、container tier、退出码、CrashLoop/hostPath、删除清理、auto-expose） | 16/16 通过 |
| 网络（N1–N8、public/allowlist/DNS、ClusterIP/Service DNS、审计快照、NetworkPolicy 入站、非法网络注解） | 10/10 通过 |
| 额外回归（信号/rlimit/env/并发 exec、只读卷、旧网络语法、60s 稳定性、task events、清理） | 6/6 通过 |
| OpenSandbox SDK 全参数回归 | 27/27 通过（4 项 known upstream 与 native/container 基线一致） |
| DinD | RNGK 裁剪内核不包含 netfilter/iptables，`docker:28-dind` 启动失败（`iptables: Failed to initialize nft`）；不属于 RNGK 已支持范围 |

兼容性说明：RNGK 支持 loopback-only 网卡下的 IPv4 wildcard TCP 监听（绑定 `0.0.0.0`）；IPv6 wildcard TCP bind 归一化到 IPv4 loopback，以适配 pvisor guest relay 与管理路径通过 `127.0.0.1` 访问 guest 服务。RNGK 路径下共享注入 payload 使用普通只读挂载，不保留 DAX 窗口；rootfs 为 snapshotter 直接挂载，不启用 root WAL/COW fork。

### 2. 性能对比（节点 58，实测）

| 指标 | Linux 内核 VM 路径 | RNGK 路径 | 变化 |
| --- | --- | --- | --- |
| 最小 VM 本体（VMM 起 → guest init 读取配置；5 次中位） | 63.3ms（62.1–73.2ms） | 49.8ms（48.2–54.7ms） | 约 -21% |
| 内核激活 → guest init | 10.0ms | 2.5ms | 约 -75% |
| Pod API→Running（1C/256MiB，无注入） | 0.407s（0.387–0.433s） | 0.438s（0.412–0.486s） | +7.6% |
| Pod API→Running（2C/1024MiB + execd 注入 + 探针；10 次中位） | 0.764s（0.757–0.773s） | 0.762s（0.751–0.769s） | 基本持平（-0.3%） |
| SDK 创建→就绪（9 轮中位 / p95） | 2.047s / 2.051s | 2.048s / 2.056s | 基本持平 |
| SDK 单次命令往返（9 轮中位） | 1.080s | 1.051s | 约 -2.7% |
| SDK 销毁（9 轮中位） | 0.013s | 0.012s | 持平 |
| 并发 exec 1 客户端（中位 / 吞吐） | 0.114s / 8.7 次/秒 | 0.111s / 9.0 次/秒 | 约 -2.6% / +3.4% |
| 并发 exec 8 客户端（中位 / 吞吐） | 0.142s / 52.4 次/秒 | 0.144s / 54.8 次/秒 | 基本持平 |
| 并发 exec 32 客户端（中位 / 吞吐） | 0.292s / 102.9 次/秒 | 0.256s / 119.5 次/秒 | 约 -12% / +16% |
| 自动端口暴露（4 次，listener→reachable） | 0.021–0.195s | 0.076–0.193s | 同一量级 |

### 3. 密度对比（80GiB 可用内存安全线）

| 指标 | Linux 内核 VM 路径 | RNGK 路径 | 变化 |
| --- | --- | --- | --- |
| 空载密度 | 6,000 VM/节点（4,079 Pod） | 9,212 VM/节点（2,303 Pod，4 VM 容器/Pod） | +53.5% |
| 空载节点可用内存 | 98.0GiB | 80.1GiB | — |
| 空载单沙盒开销（全栈 / runner） | 约 58MB / 51.7MB | 约 40.1MB / 37.2MB（min 28.9 / max 40.8MB） | 约 -30.9% / -28.0% |
| 空载归一化密度 | 约 11,930 沙盒/TB DRAM | 约 18,310 沙盒/TB DRAM | +53.5% |
| 128MB 触页负载密度 | 1,839 VM/节点 | 2,160 VM/节点 | +17.5% |
| 负载节点可用内存 | 79.5GiB | 80.1GiB | — |
| 负载单沙盒开销（全栈 / runner） | 约 200MB / 188.1MB | 约 190.1MB / 176.5MB（min 151.4 / max 183.8MB） | 约 -5.0% / -6.2% |
| 负载归一化密度 | 约 3,660 沙盒/TB DRAM | 约 4,290 沙盒/TB DRAM | +17.3% |

注：负载测试以节点可用内存降至约 80GiB 为停止条件；RNGK 测试节点基线可用内存为 481.2GiB，Linux 路径为 438.7GiB。单沙盒内存开销为同口径指标，按该开销折算负载容量提升约 5%。

结论：RNGK 路径在功能面覆盖标准 Agent/OpenSandbox 用例，空载单沙盒内存下降约 31%、80.1GiB 安全线下实测 9,212 VM；128MB 触页负载单沙盒内存下降约 5%~6%，80.1GiB 安全线下实测 2,160 VM。启动、exec 并发、SDK 控制链路与 Linux 内核路径同量级或略优；rootfs 直接挂载路径未启用 root WAL/COW fork，RNGK 裁剪内核也不支持 DinD 所需的 netfilter/iptables。
