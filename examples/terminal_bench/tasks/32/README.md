# fix-ocaml-gc

`test.sh` 在全新题目镜像中独立验收，不复用回放工作区。`pool_sweep` 跳过压缩的
空闲槽后，应再前进一个固定宽度的槽，而不是按块头中的长度前进。脚本校验
`runtime/shared_heap.c` 原始摘要，修正步长，用 `diff -u` 生成补丁，然后运行
`./configure`、`make -j2` 和 `make -C testsuite one DIR=tests/basic`。
原版 pytest 用例读取本轮 `tee` 生成的 `tests.txt`。任一步失败均不通过。
`artifact-0` 至 `artifact-3` 依次为 `major_gc.c`、补丁、`shared_heap.c` 和 `tests.txt`。

`run.sh` 仍回放 `mPsTEEo`，比较 `major_gc.c` 和轨迹写出的候选补丁。缺少补丁仍报错。
其他轨迹可能未写出同名补丁。排除尝试终止 PID 1 的 `w2Hu5qi`。

验收文件来自 [固定版本](https://github.com/harbor-framework/terminal-bench-2/tree/69671fbaac6d67a7ef0dfec016cc38a64ef7a77c/fix-ocaml-gc)
的 `tests/test_outputs.py`，与 [Apache-2.0 版本](https://github.com/harbor-framework/terminal-bench-2/blob/2fd12b88aafdd04a52c298e3940bcb189f9766d6/fix-ocaml-gc/tests/test_outputs.py)
字节一致。镜像内 [OCaml 源码](https://github.com/sadiqj/ocaml/blob/tag_purposefully_broken_sweeping_changes/LICENSE)
适用 LGPL-2.1 及其链接例外，分发修改后的源码或构建结果须遵守该许可。
