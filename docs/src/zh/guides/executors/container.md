# 迁移原生 OCI 任务

原生 OCI 执行器已退役。`run.executor = "container"` 和 `[container]` 表
会被拒绝，不会自动改为宿主执行。

运行 OCI 镜像，请使用 [VM 容器](../../reference/cli.md#container-commands)：

```bash
pvisor run --rm --network none alpine:3.20 /bin/true
```

已有 Linux rootfs 时，请配置 [VM 任务](vm.md)。启动前重新检查挂载、网络策略、
用户和资源限制。只删除执行器设置会默认选中宿主，可能直接写入项目目录。
独立的 [containerd shim](../infrastructure/integration.md#containerd) 不受影响。
