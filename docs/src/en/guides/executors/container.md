# Migrating native OCI tasks

The native OCI executor is retired. `run.executor = "container"` and the
`[container]` table are rejected, not translated to host execution.

For an OCI image, use a [VM-backed container](../../reference/cli.md#container-commands):

```bash
pvisor run --rm --network none alpine:3.20 /bin/true
```

For a prepared Linux rootfs, configure a [VM task](vm.md). Review its mounts,
network policy, user and resource limits before launch. Removing the executor
setting alone selects the host by default and can write directly to your project.
The separate [containerd shim](../infrastructure/integration.md#containerd)
is unaffected.
