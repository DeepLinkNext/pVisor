# code-from-image

`test.sh` 按固定上游 `environment/code.png` 的伪代码对原始图片和二进制摘要计算两次
SHA-256，在容器内运行上游测试。`run.sh` 仅回放 `bysZHnt`：原轨迹最后用错误常量
覆盖计算结果，不作验收依据。其他轨迹涉及猜测摘要或盐值，未收录。
