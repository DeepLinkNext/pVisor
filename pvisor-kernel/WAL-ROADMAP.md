# RNGK Rootfs WAL 演进计划

在相同资源预算、任务结果和持久化要求下，对比 RNGK 与 Firecracker + ext4。
优先保证同步、故障恢复和读回正确，再优化每实例占用与任务耗时。
复选框表示对应范围的验收状态，不代表跨平台承诺或性能收益。

## 当前边界

Guest 和 Host 必须匹配 [WAL ABI](kernel/core/src/fs/fs_impls/virtiofs/wal_abi_version)
（当前为 10）。不匹配时回退到普通根；`PVISOR_REQUIRE_ROOT_WAL=1` 要求启动失败。
协议、对象类型与限制见 [Guest 契约](README.md#tests-and-hardware-acceptance)
和 [Host 实现](../crates/pvisor-vm/src/root_stage.rs)。

- **传输不等于发布，发布不等于持久化。** [Guest 日志](kernel/core/src/fs/fs_impls/virtiofs/wal_stream.rs)
  只提交完整帧前缀。交换前失败保留原 Upper；交换后屏障失败时新树已可见，但不确认同步。
  重试同一前缀的屏障，不重复追加或交换。未发布的 Guest 日志不提供崩溃恢复。
- **预算不等于实际占用。** 2 MiB 限制在途传输，256 MiB 限制上次成功同步后的帧。
  已确认前缀可归还预算，逻辑偏移不回绕。分别观察存活数据、spool 已分配块、
  恢复副本和文件缓存，不能用日志逻辑长度代表物理占用。
- **回收有两条路径。** Guest 可提示释放已同步且无引用的完整 64 KiB 块，排除映射前缀。
  独立 Linux x86_64 根可显式启用[实验性 checkpoint 读回](../crates/pvisor-vm/README.md#guest-checkpoint-handoff-experimental)：
  Host 校验并固定存活区间，Guest 只切换已确认的块。它不适用于 fork 根，
  也不提供掉电恢复或净内存收益保证。

## Phase 0：正确性与故障边界

- [x] **WAL-01：whiteout。** 不能编码的 Lower 名称在产生副作用前返回 `ENAMETOOLONG`；
  后续无关写入仍可同步。
- [x] **WAL-02：时间设置。** 验证显式时间、`UTIME_NOW`、`UTIME_OMIT` 和权限。
- [x] **WAL-03：时间基准。** 用真实源码时间戳验证 zlib 无改动不重编、单文件修改只重编相应对象。
- [ ] **WAL-04：复合事务。** [rename 与 whiteout](kernel/core/src/fs/fs_impls/overlayfs/inode/dir/rename.rs)
  使用同一帧。仍需在分配失败、提交瞬间强停与并发 checkpoint 下验证：
  已确认前缀不能暴露半次逻辑操作。
- [x] **WAL-05：同步和错误。** 文件、目录、卷及退出同步各有明确范围；
  `O_SYNC`、`O_DSYNC` 写入等待屏障。等待超时不能释放未确认的 DMA 缓冲区。
- [x] **WAL-06：身份与权限。** 验证非 root 符号链接、硬链接、权限及重挂载；
  不支持的操作不能静默成功。

验证入口：[Guest 探针](../tests/root_stage_guest.rs)、
[Docker、Executor 与 pipeline](../tests/hardware/root_stage.py)、
[Linux 兼容性检查](../crates/pvisor-linux-compat/README.md)。

## Phase 1：传输、读回与回放

- [x] **WAL-10：文件缓存。** 按可用页调整缓存预算，为关键分配保留余量。
- [x] **WAL-11：合并读回。** 合并相邻区间并做有界预读。
  保留碎片写、截断、逐出、跨窗口读取与预读失败回退检查。
- [x] **WAL-12：小写入。** 复用写记录缓冲，顺序追加使用快速路径。
- [x] **WAL-13：传输与发布分离。** 慢屏障期间后继写入受预算限制，不能提前确认。
- [x] **WAL-14：短命对象。** 回放批次可丢弃最后一个名称消失时尚未物化的写入；
  仍有硬链接的对象必须保留。减少回放字节数不等于任务加速。
- [ ] **WAL-15：Copy-up 同步。** 分别测只打开、修改 1 字节、截断重写和只改属性。
  不直接删除同步屏障；涉及新对象引用时一并验证 WAL-20～22。

## Phase 2：数据引用与回收

- [ ] **WAL-20：数据引用。** 明确不可变 Lower、已冻结数据块和零区间的身份、校验与释放条件。
- [ ] **WAL-21：Lower extent。** 不能以路径替代内容身份；覆盖稀疏洞和截断后扩展。
- [ ] **WAL-22：延迟 Copy-up。** 分别对 16 MiB、1 GiB 文件改 1 字节，验证未修改区间、
  Lower 不变和 Guest 传输量不随原文件线性增长。另报最终物化成本。
- [ ] **WAL-23：分段与代际。** 验证旧读者跨代访问，以及预留、连续提交、传输、
  发布、持久化游标不能越过未完成区间。
- [ ] **WAL-24：有界回收。** 分别验证无引用块回收与存活块交接。循环覆盖、创建和删除
  的累计写入超过 256 MiB 后，固定存活集的物理占用应趋稳；真实空间耗尽应返回 `ENOSPC`。
  同时检查丢失确认、过期映射、字节不匹配和读回内容。
- [ ] **WAL-25：脱名对象。** 删除或覆盖后，打开的 FD、私有映射、在途 I/O 和旧代际
  保留必要引用，最后一个引用释放后再回收。
- [ ] **WAL-26：事务边界。** 修改前预留完整事务资源；在取消、短写和并发提交下，
  checkpoint 只采纳连续完成的事务。

## Phase 3：发布、持久化和恢复

保持同步成功后普通 Upper 目录立即可见的契约。后台物化需要先明确调用方、重启和导出语义。

- [ ] **WAL-30：减少双副本。** 测量按变更对象构造候选树、reflink 和不支持 clone 时的回退。
- [ ] **WAL-31：版本化 manifest。** 明确对象索引、版本根与 POSIX Upper 的关系。
- [ ] **WAL-32：精确持久化。** 独立 Linux 根在支持的文件系统上按层同步文件与目录，
  交换后同步移动的 Upper 和双方父目录。其他平台及不满足条件的树使用卷级屏障。
  扩大适用范围前，逐项验证回退、可见性和失败重试。
- [ ] **WAL-33：合并提交。** 仅让同一持久化前缀覆盖的请求共享屏障；
  分别报告串行和并发 `fsync` 延迟及屏障次数。
- [ ] **WAL-34：恢复与清理。** 在落盘、索引提交、版本切换、屏障与回收处注入故障。
  分别验证 Guest 停止、VMM 退出和宿主掉电。
- [ ] **WAL-35：跨实例共享。** [本机 fork 检查](../tests/hardware/root_wal_fork.py)
  验证共享 checkpoint 与私有修改。继续验证引用撤销、按需物化和多实例内存密度。

## 验收与对照

按 [B-FS-ENG](../benchmark/REGISTRY.md#b-fs-eng) 做机制对照，按
[B-VM-GUEST-ENG](../benchmark/REGISTRY.md#b-vm-guest-eng) 检查默认路径。
同机、同 vCPU/RAM、同工具链和输入，使用新 VM 和平衡随机区组。强制并核验 RNGK WAL，
注明 Firecracker 独立可写 ext4 的基础镜像共享方式。Linux FW 作为同 VMM 对照。

| 维度 | 必报指标 |
| --- | --- |
| 任务 | Git status/grep/add、zlib 全量与增量、覆盖写、写后回读、并发写；分列命令、同步、启动、退出和完整生命周期 |
| 磁盘 | 基础镜像共享量、每实例独占 extent、运行时峰值、退出后保留量、实际写入字节 |
| 内存与 CPU | Guest 可用页、Host PSS、memfd 已分配量、Host CPU 时间、多实例密度；标明重叠，不直接相加 |
| 可靠性 | 归档哈希、Git 树、文件字节、权限、时间、重挂载结果、失败后状态；缺测或校验失败不算通过 |

每项保留基线与候选 SHA、制品哈希、命令、原始数据位置、配对中位变化和区间。
区间跨零记为“未证实”。更新验收状态时附实现、验收证据和未覆盖平台。
