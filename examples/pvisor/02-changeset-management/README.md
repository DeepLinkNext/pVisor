# 1.2 pVisor 的 changeset 管理

**问题：同一个 staged changeset 能否先查看，再明确选择应用或删除？可复现结论：review 共看到 3 个变化；2 个被应用，1 个被删除且没有进入 base。**

`run.sh` 创建两个独立 Run：第一个通过 `review --json` 查看后 `apply`，第二个查看后
`drop`。`mise run examples -- 02-changeset-management` 执行同一流程并检查最终 base 文件系统。

## Run

### 离线演练 CI 审批

从仓库根目录执行，需要 Cargo、已缓存的 Rust 依赖、Python 3.10+、`diff` 和当前 Unix CLI，不需要 KVM、FUSE 或模型。
脚本通过 OverlayCore 在临时目录记录并封存变更，配合模拟的已停止任务记录，用 CLI 校验选集；不能用于证明隔离或真实任务完成。

```bash
python3 examples/pvisor/02-changeset-management/approval.py target/debug/pvisor
python3 examples/pvisor/02-changeset-management/approval.py target/debug/pvisor --execute
```

默认只读预览。第二条命令要求输入 `DELETE` 后才删除临时项目的 `obsolete.txt`，
核对已提交的批次和未接受的 `notes.txt`。两次演练都检查审批后改成 `--all` 会被拒绝。
退出会清理演练临时目录；真实 CI 必须保留失败现场，不能清理未决写回。

### Host 暂存流程

```bash
./run.sh
mise run examples -- 02-changeset-management  # 从仓库根执行并验证
```

## Links

- [pVisor examples](../README.md)
- [Review and apply effects](../../../docs/src/zh/guides/review-apply.md)
