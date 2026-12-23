# 第 21 题：CompCert 3.13.1 构建轨迹

运行前确认用途符合 [CompCert 3.13.1 许可](https://github.com/AbsInt/CompCert/blob/v3.13.1/LICENSE)。
INRIA 许可仅限非商业教育、研究或评估；商业用途需另获 AbsInt 授权。含源码的镜像及
`ccomp` 不属于仓库的 Apache-2.0 授权范围，分发须遵守上游条款。

`examples/terminal_bench/tasks/21/test.sh` 使用固定的 Ubuntu 24.04 题目镜像，禁网回放
默认轨迹，不再运行 `solution.sh`。轨迹中的在线安装可能失败。`verify.sh` 对比三端
调用、终端和 `ccomp` 产物；未取得文件时不能确认一致。

历史独立解法曾从签名的 Debian Bookworm 仓库安装匹配的 Coq、OCaml、Menhir 和外部证明库；
源码包的 SHA-256 对应[上游 opam 记录](https://github.com/coq/opam-coq-archive/blob/master/released/packages/coq-compcert/coq-compcert.3.13.1/opam)
中 SHA-512 校验通过的 `v3.13.1` 归档。该版本的 `ccomp -version` 显示 `3.13`。

仅使用 `verify.sh --record` 复核历史独立解法记录，不在宿主执行二进制。
