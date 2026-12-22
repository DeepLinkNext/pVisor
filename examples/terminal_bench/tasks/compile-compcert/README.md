# 第 21 题：从源码构建 CompCert 3.13.1

运行前确认用途符合 [CompCert 3.13.1 许可](https://github.com/AbsInt/CompCert/blob/v3.13.1/LICENSE)。
INRIA 许可仅限非商业教育、研究或评估；商业用途需另获 AbsInt 授权。含源码的镜像及
`ccomp` 不属于仓库的 Apache-2.0 授权范围，分发须遵守上游条款。

`examples/terminal_bench/numbered/21/test.sh` 使用固定的 Ubuntu 24.04 题目镜像。仅独立解法在准备时从
签名的 Debian Bookworm 仓库安装匹配的 Coq、OCaml、Menhir 和外部证明库；
源码包的 SHA-256 对应[上游 opam 记录](https://github.com/coq/opam-coq-archive/blob/master/released/packages/coq-compcert/coq-compcert.3.13.1/opam)
中 SHA-512 校验通过的 `v3.13.1` 归档。该版本的 `ccomp -version` 显示 `3.13`。

每端在 2 CPU、4 GiB 和 600 秒内离线解包、检查证明、提取 OCaml、构建并安装运行库，
再用固定的[官方测试与两个 C 探针](https://github.com/harbor-framework/terminal-bench-2/tree/69671fbaac6d67a7ef0dfec016cc38a64ef7a77c/compile-compcert/tests)
验收。`examples/terminal_bench/numbered/21/verify.sh` 核对三个 pytest 结果及 `artifact-0`（`ccomp` 本体），
不在宿主执行二进制。超时或未取到文件都不算通过。
