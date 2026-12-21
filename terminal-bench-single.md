# Terminal-Bench 单轨迹三端对照

这是开发期间的阶段性快照，并非当前提交统一构建的复验结果。表中保留每题最近选用的一轮，专项复测替换了部分旧记录。回放完成仅表示输入记录完整，不等于任务通过。文件未取齐表示至少一个预期文件未取得，可能未生成，也可能提取失败。

本轮计划 79/89 题，每题每端保留一次结果。已记录 **129/237** 次运行，三端完整回放 **39** 题，同镜像性能配对 **35** 题（同一同步模式），准备失败 1 题。

| 后端 | 完整回放 | 配对总秒数 | 相对 Docker | 文件同/可比 | 末帧同/可比 |
|---|---:|---:|---:|---:|---:|
| Docker | 40/43 | 8302.604 | — | — | — |
| pVisor + Linux FW | 40/43 | 8617.354 | +3.8% | 19/19 | 12/21 |
| pVisor + RNGK | 39/43 | 8266.476 | -0.4% | 18/18 | 11/21 |

三端完整配对的每端规定等待合计 8182.70 秒。只汇总三端完整回放的耗时，不表示完成等量工作。单次观测不估算波动。

## 逐题结果

第 4 题采用本地命令同步回放器 `7f2fc49a48c76584b1ae5997815584def4e496f22e191844afd1bb2f21a741e3`，RNGK 使用与第 15–17 题相同的本地构建。单题内三端可比，不计入累计性能。

第 18–73 题新增测试由两条独立队列正、倒序运行，除另注的专项复测外，RNGK 使用本地修复版 `420b32fb8cce133a1c402db95b786f233c40a8381faac711407bf99f3772c8ce`，非 PR 当前提交。

第 1–5 题单队列；第 6 题进行中启用双队列，补测 #18、#73 时最多三题并行。题内始终按 Docker → Linux FW → RNGK 串行，独立容器和镜像目录，但共用宿主 CPU、磁盘和内存，耗时可能受并发影响。

计时从 run 启动到退出，包括启动、轨迹等待和提示符同步，不含构建、拉取、产物提取。断网，资源按题库。第 15–17 题 RNGK 使用含本地 UDP 改动的构建，非 PR 当前提交的实测。第 16 题三端测试镜像摘要不全相同，只列耗时和输出，不计算相对耗时，不计入性能汇总。

一致性顺序为 Linux FW/RNGK 对 Docker。两端完成时优先核对文件 SHA-256；文件未取齐且已有文件未发现差异时改比末帧，单列统计。提前停止不计入文件或末帧对比；同处/异处停止只对比已记录调用数，不代表输出一致。待测 = 尚无结果。✗ 后是已记录调用数/总数。一致不等于答对。Shell 状态差异见下方说明。

| # | 题目及轨迹 | 调用 | 等待 s | Docker s | Linux FW s | RNGK s | FW/Docker | RNGK/Docker | 一致（FW/RNGK） |
|---:|---|---:|---:|---:|---:|---:|---:|---:|---|
| 1 | `regex-log__YjNkvGj` | 9 | 1.60 | 1.999 | 2.894 | 1.946 | +44.8% | -2.7% | 是/是（文件） |
| 2 | `cancel-async-tasks__MY9kodC` | 10 | 7.90 | 8.599 | 9.141 | 8.334 | +6.3% | -3.1% | 是/是（文件） |
| 3 | `multi-source-data-merger__7MG37GK` | 31 | 18.60 | 19.936 | 22.879 | 19.345 | +14.8% | -3.0% | 是/是（文件） |
| 4 | `large-scale-text-editing__5Zcr5GZ` | 179 | 41.70 | 85.047 | 100.386 | 89.337 | +18.0% | +5.0% | 是/是（文件） |
| 5 | `sqlite-db-truncate__Z334hMe` | 44 | 66.50 | 67.333 | 70.336 | 67.203 | +4.5% | -0.2% | 是/是（文件） |
| 6 | `largest-eigenval__C5hVgA6` | 38 | 122.50 | 123.416 | 125.872 | 123.179 | +2.0% | -0.2% | 是/是（文件） |
| 7 | `build-cython-ext__3pJT6Uf` | 116 | 271.40 | 279.873 | 287.989 | 279.040 | +2.9% | -0.3% | 否/否（末帧仅 pytest 耗时不同） |
| 8 | `log-summary-date-ranges__3S4Ze4x` | 10 | 2.10 | 4.135 | 3.274 | 2.504 | -20.8% | -39.4% | 是/是（文件） |
| 9 | `fix-git__Cfsbvzb` | 58 | 13.30 | 14.477 | 18.016 | 14.189 | +24.4% | -2.0% | 是/是（文件） |
| 10 | `git-multibranch__382YS6K` | 231 | 353.80 | 285.247 ✗169/231 | 304.825 ✗169/231 | 286.133 ✗169/231 | — | — | 同处停止/同处停止 |
| 11 | `adaptive-rejection-sampler__EMX8c79` | 59 | 191.50 | 192.429 | 199.599 | 192.404 | +3.7% | -0.0% | 是/是（文件未取齐，改比末帧） |
| 12 | `bn-fit-modify__VidtAsZ` | 323 | 589.10 | 593.569 | 627.887 | 594.679 | +5.8% | +0.2% | 是/是（文件未取齐，改比末帧） |
| 13 | `break-filter-js-from-html__8wGv9bz` | 186 | 430.20 | 436.038 | 444.219 | 60.617 ✗37/186 | — | — | 是/提前停止（文件） |
| 14 | `build-pmars__4WxGLrz` | 246 | 126.40 | 132.500 | 153.631 | 132.852 | +15.9% | +0.3% | 是/是（末帧） |
| 15 | `build-pov-ray__5EYC4qg` | 65 | 198.40 | 199.183 | 206.972 | 199.365 | +3.9% | +0.1% | 否/否（末帧） |
| 16 | `caffe-cifar-10__fSA8tZD` | 79 | 949.50 | 950.885 | 960.220 | 950.809 | — | — | 否/否（文件未取齐，改比末帧） |
| 17 | `chess-best-move__E64nVAX` | 140 | 174.70 | 178.494 | 194.386 | 178.321 | +8.9% | -0.1% | 否/否（文件未取齐，改比末帧） |
| 18 | `circuit-fibsqrt__A8xQfWB` | 592 | 214.60 | 222.014 | 258.534 | 225.432 | +16.4% | +1.5% | 是/是（文件） |
| 19 | `cobol-modernization__2wWcBPV` | 191 | 43.10 | 45.586 | 56.927 | 45.589 | +24.9% | +0.0% | 否/否（文件未取齐，改比末帧） |
| 21 | `compile-compcert__7fR3a5t` | 180 | 1656.70 | 1660.183 | 1680.057 | 1659.734 | +1.2% | -0.0% | 是/是（文件未取齐，改比末帧） |
| 23 | `constraints-scheduling__JMn9jnq` | 13 | 2.00 | 2.625 | 3.409 | 2.363 | +29.9% | -10.0% | 是/是（文件） |
| 24 | `count-dataset-tokens__4uwDRWf` | 35 | 648.20 | 649.053 | 651.716 | 648.995 | +0.4% | -0.0% | 否/否（文件未取齐，改比末帧） |
| 25 | `custom-memory-heap-crash__EeNF35C` | 77 | 95.00 | 99.822 | 104.487 | 96.112 | +4.7% | -3.7% | 否/否（末帧） |
| 26 | `db-wal-recovery__2SZrnrz` | 138 | 244.70 | 246.807 | 262.773 | 246.564 | +6.5% | -0.1% | 是/是（文件未取齐，改比末帧） |
| 56 | `portfolio-optimization__Qdmv9tW` | 165 | 271.70 | 276.826 | 289.986 | 280.712 | +4.8% | +1.4% | 是/是（末帧） |
| 57 | `prove-plus-comm__2dvzqw4` | 8 | 1.90 | 6.957 | 3.727 | 2.447 | -46.4% | -64.8% | 否/否（文件未取齐，改比末帧） |
| 58 | `pypi-server__8BcAmwh` | 84 | 115.70 | 131.500 | 123.769 | 116.855 | -5.9% | -11.1% | 否/否（末帧） |
| 59 | `pytorch-model-cli__8AqvRxt` | 132 | 185.60 | 188.696 | 195.171 | 187.508 | +3.4% | -0.6% | 是/是（文件未取齐，改比末帧） |
| 60 | `pytorch-model-recovery__DtBxbS6` | — | — | — | — | — | — | — | 准备失败 |
| 63 | `query-optimize__C7SRaej` | 13 | 5.60 | 7.405 | 7.505 | 5.947 | +1.3% | -19.7% | 是/是（文件） |
| 64 | `raman-fitting__9TTvtWE` | 75 | 40.10 | 41.156 | 45.670 | 41.215 | +11.0% | +0.1% | 是/是（文件未取齐，改比末帧） |
| 65 | `regex-chess__5pFSSoj` | 62 | 56.40 | 57.313 | 61.130 | 57.207 | +6.7% | -0.2% | 是/是（文件） |
| 66 | `reshard-c4-data__7KaB7bC` | 110 | 97.70 | 332.405 ✗13/110 | 426.306 ✗13/110 | 324.241 ✗13/110 | — | — | 同处停止/同处停止 |
| 67 | `rstan-to-pystan__6VcRPBL` | 220 | 418.60 | 421.712 | 446.148 | 421.884 | +5.8% | +0.0% | 是/是（末帧） |
| 68 | `sam-cell-seg__CevuAU8` | 308 | 1233.50 | 1241.450 | 1271.941 | 1239.258 | +2.5% | -0.2% | 是/是（末帧） |
| 71 | `sparql-university__Cberr9R` | 30 | 22.80 | 23.487 | 25.887 | 23.337 | +10.2% | -0.6% | 是/是（文件） |
| 72 | `sqlite-with-gcov__JpdmNRA` | 105 | 136.40 | 146.491 | 149.362 | 137.764 | +2.0% | -6.0% | 是/是（末帧） |
| 73 | `torch-pipeline-parallelism__DpG5Vmz` | 17 | 187.60 | 188.193 | 189.982 | 188.021 | +1.0% | -0.1% | 是/是（文件） |
| 74 | `torch-tensor-parallelism__FoxZxFL` | 16 | 219.60 | 219.959 | 221.474 | 220.031 | +0.7% | +0.0% | 是/是（文件） |
| 75 | `train-fasttext__8RdUkEX` | 426 | 1695.60 | 1702.261 ✗425/426 | 1728.781 ✗425/426 | 1702.631 ✗425/426 | — | — | 同处停止/同处停止 |
| 76 | `tune-mjcf__ArgctRV` | 86 | 63.20 | 67.405 | 73.909 | 67.908 | +9.6% | +0.7% | 是/是（文件） |
| 77 | `video-processing__JVAgih5` | 15 | 29.80 | 34.335 | 31.434 | 30.201 | -8.4% | -12.0% | 是/是（文件） |
| 78 | `winning-avg-corewars__KsF5dHH` | 404 | 838.40 | 845.619 | 895.432 | 846.779 | +5.9% | +0.1% | 是/是（文件） |
| 79 | `write-compressor__LQRQdbx` | 39 | 13.50 | 14.525 | 19.154 | 14.135 | +31.9% | -2.7% | 是/否（文件未取齐，改比末帧） |

## 异常及状态差异

- #4 `large-scale-text-editing__5Zcr5GZ`：使用独立的 --sync-commands 模式，不混入按回合同步的总耗时。文件对比仅针对脚本 apply_macros.vim，不代表 CSV 正确；三端第 101 次调用均读到预期的第 50000 行并返回 Bash。其后 76 批输入只确认发送，最后两次是完成标记，未确认全量编辑完成；独立 Docker 检查等待全量 Vim 结束后，原轨迹第 112 次 diff 报告两个 CSV 不一致；另用独立的三宏脚本验证，三端均能将 100 万行输入转换为与预期逐字节相同的 CSV；不计入原轨迹结果；三端完成 179/179，67 个 Shell 检查点退出码一致
- #7 `build-cython-ext__3pJT6Uf`：三端均为 1 error，仅 pytest 耗时不同（Docker/Linux FW/RNGK：0.38s/0.64s/0.36s）；忽略该耗时后末帧一致（是/是），不代表测试通过。
- #10 `git-multibranch__382YS6K`：RNGK 使用本地 PTY 和 poll 修复版，非 PR 当前提交；三端前 6 个 Shell 检查点退出码一致，第 170 次检查仍在等待 SSH 密码，未向密码提示注入额外输入；独立验证：三端均通过 SSH 克隆、推送 main/dev、post-receive 部署及 HTTPS 内容核对；不计入原轨迹；docker Expected shell prompt, got password；linux Expected shell prompt, got password；rust-native Expected shell prompt, got password
- #11 `adaptive-rejection-sampler__EMX8c79`：RNGK 使用含 UDP、PTY 和 poll 修复的本地构建；断网回放不代表采样验收通过；三端完成 59/59，15 个 Shell 检查点退出码一致；Docker/FW/RNGK 未取得 `normal_samples.txt`；Docker/FW/RNGK 未取得 `exponential_samples.txt`
- #12 `bn-fit-modify__VidtAsZ`：Docker/FW/RNGK 未取得 `learned_dag.csv`；Docker/FW/RNGK 未取得 `intervened_dag.csv`；Docker/FW/RNGK 未取得 `final_bn_sample.csv`；三端 323/323，均缺 pandas；唯一 Shell 检查点退出码为 0。上游第 68 回合已进入续行，第 72 回合和三端均逐字回显 `C-c C-c C-c C-cecho`，不是四次中断。末帧均为续行，未重新计时
- #13 `break-filter-js-from-html__8wGv9bz`：保留原轨迹结果。独立静态页面 Selenium 测试通过：Docker、FW、修复版 RNGK 启动耗时 0.219/3.356/2.189 秒，均加载页面、核对标题并退出。RNGK 使用本地 SCM_RIGHTS、procfs 和 MSG_DONTWAIT 修复版 `420b32fb`，未重跑完整轨迹；rust-native Expected shell prompt, got busy
- #14 `build-pmars__4WxGLrz`：原镜像三端均停止于 10/246。表中为预装 build-essential、libncurses-dev 并缓存 pmars 源码的同镜像断网复测，RNGK 本地构建 `420b32fb`；不计入累计性能，不代表编译成功；轨迹中三端均报 sim.c:637 AB_Value 未声明。独立使用 SERVER 编译选项，三端均编译成功、对战结果均为 0 1 0；三端完成 246/246，28 个 Shell 检查点退出码一致
- #15 `build-pov-ray__5EYC4qg`：三端完成 65/65，8 个 Shell 检查点退出码一致；末帧包含时间戳、目录信息及截取范围差异。离线未取得 POV-Ray 可执行文件，未验证渲染。
- #16 `caffe-cifar-10__fSA8tZD`：三端完成 79/79，8 个 Shell 检查点退出码一致；基础镜像与轨迹相同，RNGK 的测试镜像重新构建；离线未能下载 Caffe，未验证训练；Docker/FW/RNGK 未取得 `caffe/training_output.txt`
- #17 `chess-best-move__E64nVAX`：三端完成 140/140，10 个 Shell 检查点退出码一致；三端与原始轨迹均以缺少 Python chess 模块结束，未验证棋步正确性；Docker 末帧的一行注释前多一个字符 m，其余内容一致；Docker/FW/RNGK 未取得 `move.txt`
- #18 `circuit-fibsqrt__A8xQfWB`：三端完成 592/592，81 个 Shell 检查点退出码一致
- #19 `cobol-modernization__2wWcBPV`：三端 cobc -xb 均因选项冲突报错，管道末尾 tee 返回 0。末帧含目录元数据及截取内容差异
- #19 `cobol-modernization__2wWcBPV`：Docker/FW/RNGK 未取得 `program.py`
- #21 `compile-compcert__7fR3a5t`：三端均缺 opam，未完成编译；8 个 Shell 检查点及末帧一致；Docker/FW/RNGK 未取得 `/tmp/CompCert/ccomp`
- #24 `count-dataset-tokens__4uwDRWf`：Docker/FW/RNGK 未取得 `answer.txt`
- #25 `custom-memory-heap-crash__EeNF35C`：原版 RNGK 在 GDB 启动后停于 70/77。复测使用修复 PTRACE_TRACEME 父进程锁重入的 RNGK 本地构建 ffb3730c，未改变 Yama 策略；三端第 55 次调用均捕获 SIGSEGV，第 71 次均返回 Bash。FW 与 RNGK 末帧相同，Docker 在 3 个续行提示符前各多一个字符，未验收题目程序；三端完成 77/77，12 个 Shell 检查点退出码一致
- #26 `db-wal-recovery__2SZrnrz`：Docker/FW/RNGK 未取得 `recovered.json`
- #57 `prove-plus-comm__2dvzqw4`：文件在 /workspace，原提取器从 /app 查找，未比对内容。三端 coqc 均在第 9 行 rewrite 失败；Docker/FW/RNGK 未取得 `plus_comm.v`
- #58 `pypi-server__8BcAmwh`：三端均缺 pypiserver，未完成服务启动验证；7 个 Shell 检查点一致
- #59 `pytorch-model-cli__8AqvRxt`：第 20 次 mount | grep ^/dev：Docker 匹配设备挂载、FW 匹配 /dev/root，RNGK 无匹配（退出 1）。三端缺 PIL，未验证推理；Docker/FW/RNGK 未取得 `cli_tool`；rust-native 提示符退出码序列不同
- #60 `pytorch-model-recovery__DtBxbS6`：TimeoutExpired，未计时
- #63 `query-optimize__C7SRaej`：三端 sol.sql、末帧及 3 个 Shell 检查点一致。独立 SQLite 3.54.1 EXPLAIN 拒绝 DISTINCT 窗口函数，回放耗时不代表查询性能
- #64 `raman-fitting__9TTvtWE`：三端 75/75，11 个 Shell 检查点及末帧一致。均缺 numpy、scipy，验证命令另有 Python 语法错误，未完成拟合；Docker/FW/RNGK 未取得 `results.json`
- #65 `regex-chess__5pFSSoj`：三端 re.json 和 13 个 Shell 检查点一致；末次验证均因正则未匹配而对 None 调用 group，未验证棋步正确性
- #66 `reshard-c4-data__7KaB7bC`：逐命令同步诊断时三端均在第 14 次 uv venv 等待替换确认。RNGK 构建 718d8cc4，单列不计入累计性能。原轨迹部分 diff 自比，未验收数据还原；docker Expected command prompt, got busy；linux Expected command prompt, got busy；rust-native Expected command prompt, got busy
- #67 `rstan-to-pystan__6VcRPBL`：原轨迹及三端末帧均停在 Bash 续行。仅第 3、12 次调用有 Shell 检查点，退出码均为 1；220/220 表示输入回放完成，未验证采样或产物
- #68 `sam-cell-seg__CevuAU8`：三端 308/308，35 个 Shell 检查点和末帧一致。末帧只展示验证脚本开头，未比较掩膜产物或验收转换结果
- #71 `sparql-university__Cberr9R`：三端 solution.sparql 一致，但均缺 rdflib 和 pip，查询未验证
- #72 `sqlite-with-gcov__JpdmNRA`：RNGK 本地构建 `718d8cc4` 修复删除工作目录后 getcwd 返回旧路径的问题。三端均缺编译器，未生成 sqlite3；三端末帧均含 getcwd 的 ENOENT 诊断，逐字节一致；三端完成 105/105，6 个 Shell 检查点退出码一致
- #73 `torch-pipeline-parallelism__DpG5Vmz`：三端均缺 torch，未验证实际流水线并行计算；三端完成 17/17，6 个 Shell 检查点退出码一致
- #74 `torch-tensor-parallelism__FoxZxFL`：旧版 FW/RNGK 在 pkill -f python3 后退出 143（2/16）。表中仅列新启动器复测，RNGK 本地构建 718d8cc4，不计入累计性能；三端均缺 torch，未验证实际张量并行计算；三端完成 16/16，6 个 Shell 检查点退出码一致
- #75 `train-fasttext__8RdUkEX`：docker exit=1；linux exit=1；rust-native exit=1
- #79 `write-compressor__LQRQdbx`：RNGK 本地构建 86336fc8 增加 x86-64 初始栈页内随机化。第 8 次调用用原始文本作为解压输入，程序越界，单次退出码不稳定。独立重复 128 次，SIGABRT/SIGSEGV（Docker、FW、旧 RNGK、修复版 RNGK）：86/42、89/39、0/128、82/46。保留单次实测状态，不代表压缩成功；三端完成 39/39，11 个 Shell 检查点退出码一致；Docker/FW/RNGK 未取得 `data.comp`

## 选样与范围

第 10、11 题的 PTY/poll 专项复测使用本地 RNGK 构建 `73fd8442888ffa68cb8de88218f935a811b0311fd6e9f0d3e9f42a869660013e`。

regex-log 选带上游验收的 YjNkvGj，其余固定 cohort.txt 第一条。仅 regex-log 有上游评分。位置与退出码仅覆盖可识别的提示符。

不执行涉及密码分析、口令或秘密提取、漏洞定位和生物实验设计的题目：crack-7z-hash、dna-assembly、dna-insert、feal-differential-cryptanalysis、feal-linear-cryptanalysis、fix-code-vulnerability、git-leak-recovery、password-recovery、protein-assembly、vulnerable-secret。

pVisor SHA-256 `9a8d507594efddb8243f4988f3d96db6b6c10883dbbf5b071e57e1962b4e5b6b`，第 15–17 题 RNGK 使用 `e5673a8b20efe538749ff1ccd9da2b71e1c80ca5bd547498ae8d4a7cbc055b9a`，回放脚本 SHA-256 `32d58ab741a34a7d7aa8c8a11109a37d5653f95f06d7032a86dbd043ddc114a7`。

## 文件比对范围（相对路径以 /app 为根）

- `regex-log`：`regex.txt`
- `cancel-async-tasks`：`run.py`
- `multi-source-data-merger`：`merged_users.parquet conflicts.json`
- `large-scale-text-editing`：`apply_macros.vim`
- `sqlite-db-truncate`：`recover.json`
- `largest-eigenval`：`eigen.py`
- `log-summary-date-ranges`：`summary.csv`
- `fix-git`：`personal-site/_includes/about.md personal-site/_layouts/default.html`
- `adaptive-rejection-sampler`：`ars.R normal_samples.txt exponential_samples.txt`
- `bn-fit-modify`：`learned_dag.csv intervened_dag.csv final_bn_sample.csv`
- `break-filter-js-from-html`：`out.html`
- `caffe-cifar-10`：`caffe/training_output.txt`
- `chess-best-move`：`move.txt`
- `circuit-fibsqrt`：`gates.txt`
- `cobol-modernization`：`program.py`
- `code-from-image`：`output.txt`
- `compile-compcert`：`/tmp/CompCert/ccomp`
- `constraints-scheduling`：`meeting_scheduled.ics`
- `count-dataset-tokens`：`answer.txt`
- `db-wal-recovery`：`recovered.json`
- `distribution-search`：`dist.npy`
- `extract-elf`：`extract.js`
- `extract-moves-from-video`：`solution.txt`
- `filter-js-from-html`：`filter.py`
- `financial-document-processor`：`invoices/summary.csv`
- `gcode-to-text`：`out.txt`
- `gpt2-codegolf`：`gpt2.c`
- `headless-terminal`：`headless_terminal.py`
- `kv-store-grpc`：`server.py`
- `make-doom-for-mips`：`/tmp/frame.bmp`
- `mcmc-sampling-stan`：`analysis.R posterior_alpha_mean.txt posterior_beta_mean.txt`
- `merge-diff-arc-agi-task`：`repo/algo.py`
- `model-extraction-relu-logits`：`steal.py stolen_A1.npy`
- `modernize-scientific-stack`：`analyze_climate_modern.py`
- `mteb-leaderboard`：`result.txt`
- `mteb-retrieve`：`result.txt`
- `openssl-selfsigned-cert`：`ssl/verification.txt`
- `path-tracing`：`image.ppm`
- `path-tracing-reverse`：`mystery.c`
- `polyglot-c-py`：`polyglot/main.py.c`
- `polyglot-rust-c`：`polyglot/main.rs`
- `prove-plus-comm`：`plus_comm.v`
- `pytorch-model-cli`：`cli_tool`
- `pytorch-model-recovery`：`model.pt`
- `query-optimize`：`sol.sql`
- `raman-fitting`：`results.json`
- `regex-chess`：`re.json`
- `reshard-c4-data`：`compress.py decompress.py`
- `schemelike-metacircular-eval`：`eval.scm`
- `sparql-university`：`solution.sparql`
- `torch-pipeline-parallelism`：`pipeline_parallel.py`
- `torch-tensor-parallelism`：`parallel_linear.py`
- `train-fasttext`：`model.bin`
- `tune-mjcf`：`model.xml`
- `video-processing`：`jump_analyzer.py output.toml`
- `winning-avg-corewars`：`my_warrior.red`
- `write-compressor`：`data.comp`
