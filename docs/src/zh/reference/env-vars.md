# 环境变量

通常只需要设置任务存储位置，以及明确传给 Agent 的凭据。宿主上的变量影响 pVisor 自身；任务实际收到的变量由环境投影规则决定。

```bash
task=$(mktemp)
printf '[run]\nexecutor = "host"\nprofile = "safe"\n' > "$task"
PVISOR_RUN_HOME="$HOME/.pvisor/runs" pvisor run --config "$task" \
  --stage ../stage-env-001 --overlaynet-deny-all -- /bin/sh -c 'printf "%s\n" "$PVISOR_RUN_ID"'
```

任务通过沿用的 `PVISOR_RUN_ID` 变量打印自己的 Session ID。需要联网凭据时，按[凭据与环境指南](../guides/policies/credentials.md)使用 `--pass-env`。

## 常用宿主设置

使用[已保存的工作区版本](cli.md#workspace-versions)前，用 `pvisor status` 或 `pvisor review`
核对实际采用的存储后端。使用封存 rootfs 时，
[单 VM 的 FLUSH 配置](config.md#prepared-rootfs)替代原来的进程级覆盖。

| 变量 | 当前行为 |
| --- | --- |
| `PVISOR_RUN_HOME` | 默认任务存储根目录；未设置用 `~/.pvisor/runs`，无 HOME 时用系统临时目录 |
| `PVISOR_GUEST_KERNEL` | `linux` 选择 Linux 固件，`rust-native` 选择 RNGK。未设置时，Linux x86_64 上的镜像容器[优先使用兼容的内嵌 RNGK](../design/architecture.md#backend-selection)，配置文件启动的 VM 任务默认使用 Linux。 |
| `PVISOR_STAGE_BACKEND` | 未设置或使用 `auto` 时，符合条件的 RNGK 工作区采用 WAL + LSM。`native` 实时读取宿主基础目录。两者都不会将直写挂载改为暂存。 |
| `PVISOR_IMAGE_STORE` | 统一的本地镜像目录；显式任务/cache image-store 参数优先，见[路径优先级](shared-image-cache.md#local-image-store) |
| `PVISOR_IMAGE_BLOB_TARGET_MIB` | 宿主写入端的镜像包池目标：`32`（新池默认）或 `64`，见[池策略](../design/experimental/image-pack/index.md#packing) |
| `PVISOR_GCS_ENDPOINT` | OpenDAL 的 GCS API 宿主端点覆盖；非 loopback 必须用 HTTPS。仓库仍通过 `gs://BUCKET/PREFIX` 指定 |
| `PVISOR_OCI_INSECURE_BLOB_HOSTS` | 允许 OCI blob 使用明文 HTTP 重定向的 `host[:port]` 逗号列表；为空时拒绝所有明文重定向。HTTPS 重定向无需列出 |
| `PVISOR_CACHE_SERVER` | 共享镜像缓存端点；`off` 使用本地 Image Pack 池，未设置时探测按用户的 Unix socket，缺失则使用本地池 |
| `PVISOR_CACHE_READ_ONLY` | 对象仓库只读模式（`true`/`1` 或 `false`/`0`）。未配置仓库时，`PVISOR_CACHE_SERVER=off` 选择可写本地池，不能同时启用只读模式。 |
| `PVISOR_CACHE_TOKEN` | TCP 缓存端点的共享密钥，至少 16 字节；不要通过 `--pass-env` 交给 Agent |
| `PVISOR_BIN` | 已废弃的 Python 启动器覆盖；安装的原生脚本不读取它。直接调用二进制路径或通过 `PATH` 选择 |
| `XDG_CONFIG_HOME` | 用户策略根；未设置用 `~/.config` |
| `HOME` / `PATH` | 存储、工具发现与环境投影的宿主输入；safe 下 HOME 会重定向 |

缓存的端点语法、安全要求和失败行为见[共享镜像缓存](shared-image-cache.md)。不要把宿主读取变量与 Agent 可见变量混为一谈；显式投影用 `--pass-env NAME`。

## Daemon 凭据 {#daemon}

`OPEN_SANDBOX_API_KEY` 为独立 `pvisor daemon start --sandbox-server` 提供生命周期 key。使用至少 32 字节的受保护随机秘密，不放在 argv 中，不投影给工作负载。客户端通过 `OPEN-SANDBOX-API-KEY` HTTP header 发送它；环境变量名称使用下划线，HTTP 名称使用连字符。

默认 daemon 端点在返回的 headers 中提供沙箱范围的 `X-PVISOR-SANDBOX-TOKEN`，客户端必须保留。它不是宿主环境设置，也不是生命周期凭据。见[端点认证](../guides/daemon/index.md#endpoints)。原生 cache/pool 凭据与任务环境投影相互独立。

## 运行时注入

`PVISOR_RUN_ID`、`PVISOR_RUNTIME`、`PVISOR_STORAGE`、`PVISOR_AGENT`、`PVISOR_ROLE` 标识任务执行环境。Session 控制端点由宿主持有。

启用代理时还会注入 `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY` 及小写形式。它们只为客户端指定代理，不单独提供不可绕过的网络隔离。完整投影以 Bundle 的 `environment` 变量名清单为准。

`PVISOR_KRUN_RUNNER_SPEC`、`PVISOR_KRUN_NETWORK_FD` 等是内部启动协议；`PVISOR_KRUN_LOG` 和 `PVISOR_KRUN_ENOMEM_WORKAROUND` 是 VM 诊断设置，不是稳定产品配置。使用上表配置宿主；内部变量留给启动器与诊断工具管理。

## 启动诊断与源码构建 {#build-and-diagnostics}

`PVISOR_STARTUP_TIMING=1` 启用启动阶段 checkpoint、持久化计时和 frontend/owner 关联日志。默认关闭；`0` 保持关闭。它只影响诊断输出；任务策略、Run 记录、工作负载输出、错误、警告和暂存提示不变。`PVISOR_STARTUP_PROFILE=1` 独立启用详细 JSON 计时 span。

以下是宿主侧私有诊断开关，仅在 guest idle 已启用且 VM 恰有一个 vCPU 时影响 guest 内核命令行，由 `pvisor-vm/src/builder.rs` 读取；其他配置忽略它们。它们会改变 guest 行为，不只影响诊断输出，也不是稳定产品设置。在适用配置中，各变量仅接受 `0` 或 `1`，非法值或编码会使启动失败。

| 变量 | 未设置时的默认值 | guest 命令行效果 |
| --- | --- | --- |
| `PVISOR_DIAG_PSI_IDLE_QUIESCE` | `1` | `psi_idle_quiesce=0` 或 `1` |
| `PVISOR_DIAG_PSI_IDLE_DEFER` | `1` | `psi_idle_defer=0` 或 `1` |
| `PVISOR_DIAG_WATCHDOG_IDLE_DEFER` | `1` | `pvisor_watchdog_defer=0` 或 `1` |
| `PVISOR_DIAG_GUEST_PSI` | 不覆盖，沿用内核默认值 | 设置时追加 `psi=0` 或 `1` |

`PVISOR_VM_FS_WRITEBACK` 控制 guest 写回。未设置时，新建 staged VM 会话默认关闭，恢复会话保留原协商模式。`1`、`true` 或 `on` 请求开启，`0`、`false` 或 `off` 显式关闭。显式关闭时拒绝恢复已开启写回的快照。取值区分大小写，空值、非 UTF-8 和其他非法值现在会导致配置失败。guest 写回与 host 写缓存互斥。验证范围为 Linux x86_64/KVM，不能据此外推 macOS。

固件协商 bit 42，按实际脏页与临时 FUSE WRITE 页施加背压，不累计 write 字节。每连接/BDI 的软压力目标是内核实际 RAM 的1/8，截在16–256 MiB，最多保留256个句柄 lease；提交与完成使用独立队列。干净页缓存不计入目标，rootfs/workspace独立BDI可各有一份，Linux全局dirty/回收规则继续约束总量。原生BDI另尽力申请16 MiB最低份额，失败有警告，不是固定字节保证。

提前提交提示为压力目标的1/4，截在1–16 MiB；小量写入由10 ms timer推进，协商的单次WRITE上限为1 MiB。入队在连接锁外只读近似脏页数，不重复逐folio背压检查，也不调度空pending；实际压力检查、完整性回写前后的两次WRITE屏障和错误传播保留。有界scatterlist元数据在启动request virtqueue前预分配，由VQ锁保护并复用；文件页与每请求argbuf保持完成期所有权，其他原子分配仍然存在。

普通CLI的WB0/1对照中，七工具整体与Ready未检出收益，新会话默认关闭。按版本限定的正确性证据、逐工作负载结果与来源见[独立实验](../lab-notes/filesystem-io-performance-analysis.md#guest-writeback-tuning)。

在 guest 中读取 `/sys/module/fuse/parameters/pvisor_wb_budget_bytes` 可查看生效目标；这是只读诊断参数，不能经 sysfs 或 boot argument 设置。可写close可延迟完成，只读close保留原生FLUSH，fsync/O_SYNC和最终syncfs的错误边界保留。新宿主按FORGET保留unlink/rename覆盖后的upper对象引用或lower逻辑属性；仍有detached/orphan引用时snapshot返回Unsupported，旧快照未知计数的有限节点保守保留到DESTROY。完整Agent IOCP/offload仍未验收。

`PVISOR_VM_FS_HOST_WRITEBACK` 是默认关闭的实验性 host 写缓存：未设置或 `0` 关闭，`1` 启用，其他值拒绝。当前只支持 Linux staged virtio-fs、guest writeback 关闭和 DAX 关闭；每连接 64 MiB payload、1024 个在途项，相邻连续写按最多 1 MiB 或 10 ms 聚合。显式同步与退出仍观察后台错误；完整 Agent IOCP 和自动卸载尚未接通。范围与同步合同见 [EXP-003](../design/experimental/agent-io-completion/index.md#host-write-buffer)。

`PVISOR_VM_FS_HOST_WRITEBACK_CONFIG` 是私有工程调参 JSON，接受五个字段：`capacity_mib` 为 4–256、`tasks` 为 1–4096、`batch_kib` 为 4–4096 且不超过容量、`chunks` 为 1–64、`delay_us` 为 0–50000。未设置沿用上述默认参数；未知、重复字段、错误类型和越界值拒绝。前台资格检查不获取 native 写 I/O 锁，后台重检资格，同步屏障报告错误。这些不是稳定产品设置。曲线和适用范围见[文件系统 I/O 实验](../lab-notes/filesystem-io-performance-analysis.md)。

下面两个变量影响 Linux x86_64 musl 与 macOS ARM64 产品**构建时**嵌入的 guest 内核：

| 变量 | 输入 | 优先级 |
| --- | --- | --- |
| `PVISOR_KRUNFW_KERNEL_BUNDLE` | 含 `kernel.bin` 与 `kernel.json` 的目录 | 设置时优先使用 |
| `PVISOR_KRUNFW_PATH` | 要提取内核的宿主可加载 libkrunfw 库（Linux `.so`，macOS `.dylib`） | 未设置 bundle 时使用 |

更换这两个输入后重新构建 CLI。运行已经构建好的产品二进制时设置这些变量，不会替换其中的内核；动态固件入口与平台条件见[平台矩阵](platforms.md)。构建源见 `crates/pvisor-vm/build_kernel.rs`。
