# System Bench：单镜像、多语言构建与测试

每个软件是一个独立测试，默认每个后端、每个软件都创建新实例。
镜像和源码只需准备一次。`--resident` 让每个后端仅启动一个实例，连续运行所选软件。
两种模式都执行真实编译和上游测试，不调用模型。

## 运行

需要 Linux x86-64、可读写 `/dev/kvm`、Docker、`skopeo`、`curl`、Python 3.10+、
GNU Bash 及同时嵌入两种内核的 pVisor。从仓库根目录开始：

```bash
mise run build
cd examples/system-bench
./run.sh list
./run.sh prepare
./run.sh all zlib                 # 只测 C / zlib，三端分别执行
./run.sh all fmt xxhash           # 两个独立测试，各有一个记录目录
./run.sh docker junit             # 单端排查，也可选 linux-fw 或 rngk
./run.sh all                      # 12 个独立测试，各运行三端
./run.sh all --resident itoa nanoid zlib
./run.sh verify .work/run-XXXXXX  # 替换成打印的记录目录，只读已有结果
```

默认使用仓库 `target/debug/pvisor`。可在准备和运行前 `export PVISOR_BIN=/绝对路径/pvisor`。
`prepare` 校验 [上游源码及 SHA-256](sources.json)，用 Linux FW 构建工具链镜像，
再用 `skopeo` 将同一份 OCI 制品导入 Docker。基础镜像是解析 `ubuntu:latest` 时的
Ubuntu 26.04 Linux/amd64，固定在 [Dockerfile](Dockerfile) 的 manifest 摘要。
APT 软件源随时间更新；不同机器重新构建不保证逐字节相同。
本机用 `.work/image.json` 记录并复查层摘要、用户、工作目录及环境变量。
只在准备时联网；同一工作树不要并发准备。Docker 镜像和 `.work/` 下的 pVisor 镜像保留复用。

## 测试范围

| 选择器 | 语言、项目 | 构建 | 上游检查和计数单位 |
|---|---|---|---|
| [zlib](tasks/zlib.sh) | C · zlib 1.3.1 | configure、Make | `make test`，静态库、共享库和 64 位测试组 |
| [cjson](tasks/cjson.sh) | C · cJSON 1.7.19 | CMake | 含 Utils 的 CTest 测试程序 |
| [fmt](tasks/fmt.sh) | C++ · fmt 11.1.4 | CMake | base、format、ranges 三个 GoogleTest 程序 |
| [xxhash](tasks/xxhash.sh) | Go · xxHash 2.3.0 | `go build`、`go test -c` | 根包顶层测试，不含插件和外部基准模块 |
| [itoa](tasks/itoa.sh) | Rust · itoa 1.0.15 | `rustc` 编译库和测试程序 | `tests/test.rs`，不启用可选依赖 |
| [junit](tasks/junit.sh) | Java · JUnit 4.13.2 | OpenJDK 21 `javac --release 8`、自带 Hamcrest | JUnitCore 运行 `junit.tests.framework.AllTests` |
| [nanoid](tasks/nanoid.sh) | Node.js · Nano ID 5.1.5 | esbuild 打包 ESM | `node --test` 对构建产物执行 index、non-secure 测试 |
| [sqlite](tasks/sqlite.sh) | C · SQLite 3.49.1 | configure、Make、Tcl testfixture | `select1`、`trans`、`lock` 三组断言 |
| [git](tasks/git.sh) | C · Git 2.49.1 | Make，关闭网络、翻译、GUI 等可选依赖 | `make unit-tests` 的 TAP 通过项，不是完整集成套件 |
| [libuv](tasks/libuv.sh) | C · libuv 1.51.0 | CMake，`uv_run_tests` | 11 项独立测试，覆盖事件循环、线程、子进程、文件监视、TCP 和 UDP 绑定 |
| [redis](tasks/redis.sh) | C · Redis 7.4.5 | Make，libc 分配器、`REDIS_TEST` | `redis-server test all` 的 15 个内置测试组，不含 Tcl 集成套件 |
| [lua](tasks/lua.sh) | C · Lua 5.4.8 | Make，Linux 目标 | 另行校验同版本官方测试包，`_U=true` 运行 `all.lua` 的便携子集，整套计 1 |

`tasks/*.sh` 只在容器内运行，不要在宿主机直接执行。源码包是外部代码，使用隔离测试机。
运行时只读挂载输入副本，`--network none`，不挂载工作树、Docker socket 或凭据。
每端 2 CPU、4 GiB；Docker 的资源限制和 VM 的 vCPU、内存不是完全相同的隔离机制。
各软件在独立临时目录解包、构建、测试，每个阶段由 Python 限时 1800 秒。
tar 包直接使用 Ubuntu 自带的 GNU tar 解包，覆盖 `openat2(RESOLVE_BENEATH)`；
SQLite 使用 `unzip`。
常驻模式共享实例内的环境与缓存，不适用于要求软件间互相隔离的场景。

Redis 的 `util` 测试要求短写后 `mincore` 能观察到文件页，再用
`POSIX_FADV_DONTNEED` 回收。Linux FW 默认的 FUSE 写穿模式不保证部分页驻留；
包含 Redis 的 Linux FW 实例因此启用 `PVISOR_VM_FS_WRITEBACK=1`，并在
`summary.json` 记录 `linux_fw_writeback`。常驻模式下这会影响同一实例内的所有项目。
用 `PVISOR_VM_FS_WRITEBACK=0 ./run.sh linux-fw redis` 可复现写穿模式的断言失败。
不改变产品默认值、RNGK 的 WAL 或上游测试。

## 结果

每次运行打印 `.work/run-*`。`summary.json` 保存软件列表、镜像、输入摘要、后端退出码和
适用时的 pVisor 摘要；各端 `.log` 保留上游输出和 `SYSTEM:` 阶段记录。
`seconds` 为客体内阶段耗时，**不含网络准备、镜像导入和启动**。
阶段通过要求执行顺序完整、退出码为零、未发现 `Segmentation fault` 诊断、
测试报告有正数通过项。三端通过还要求每个
软件的计数分别与 Docker 一致。计数单位见上表，不跨项目相加；相同计数不能证明
二进制、逐项输出或系统调用等价。单端记录不参与三端验收。
失败时检查对应日志，独立模式下其余软件继续执行，最终返回非零。

无需虚拟机的测试：`python3 -B -m unittest discover -v`。
