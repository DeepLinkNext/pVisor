# pVisor VM

For a standard OCI image, start with [`pvisor run IMAGE`](../../start/first-run.md#docker-style). Each image container boots its own guest kernel through `pvisor-vm`. Linux uses KVM and Apple Silicon macOS uses HVF. The VM accesses files through virtio-fs and networking through the pVisor smoltcp data plane.

The native VM executor below is for existing `spawn` workflows with explicit rootfs and stage storage. Its mount syntax differs from [container binds](../../reference/cli.md#container-staged-binds).

```bash
task=$(mktemp)
printf '[run]\nexecutor = "vm"\n[vm]\nimage = "ubuntu:24.04"\n' > "$task"
pvisor run --config "$task" \
  --stage ../stage-vm --mount "${PWD}:stage" -- /bin/sh
```

For a first try, [keep one file using Alpine](../../start/first-run.md#macos-stage). The default VM workspace stages the current project, so you can omit `--mount` here.

## Prepare a rootfs

| Source | Option | Behavior |
| --- | --- | --- |
| OCI image | `--rootfs image=<IMAGE>` | Pulls the image directly without Docker, Podman, or Buildah; verifies the manifest and layer digests and selects `linux/arm64` or `linux/amd64` to match the host architecture |
| Prepared directory | `--rootfs <PATH>` | Uses an existing Linux rootfs |
| Host root, Linux only | `--rootfs host` | Uses the host `/` as a read-only lower layer and keeps the host PATH and HOME; it exposes host content to reads |

Pin image digests when you need reproducibility. `--image-store` overrides the image cache directory; when several VMs share image files, use the [shared image cache](../../reference/shared-image-cache.md). On macOS you must provide a Linux rootfs or image explicitly.

## Where writes go

- The merged rootfs is the guest `/`. This example starts in the project's absolute path. Check `pwd` inside the guest and use relative paths for project files.
- Workspace changes go to the chosen stage or the default task storage and survive exit for review and apply.
- Other writes to the VM root use a temporary upper that is discarded when the VM exits.
- The image cache is marked immutable; `apply` cannot rewrite a rootfs shared with other Runs.

## Networking

| Mode | Behavior |
| --- | --- |
| `--overlaynet auto` (default) | Static guest IPv4 addresses, synthetic DNS, and policy-controlled IPv4 TCP; the guest has no direct network bypass |
| `--overlaynet off` | No guest networking; offline |

Unsupported UDP, IPv6, ICMP, QUIC, and inbound forwarding fail closed. `deny-all` still allows configured internal Gateway routes; for full offline operation, disable the Gateway and use `off`. The VM does not support `proxy` mode.

## Platform setup

- **Linux**: needs an accessible `/dev/kvm`; the static musl build embeds the guest kernel, so no firmware shared libraries are needed at run time.
- **macOS**: build and sign the Hypervisor entitlement with `mise run build -- release`; product builds embed the compressed guest kernel. Source builds prepare the repository-maintained firmware before compilation; installed packages need no firmware dylib, runtime download or compiler.

## Known gaps

- On Linux the VMM is additionally confined with namespaces and Landlock; **on macOS the VMM still holds the calling user's host permissions**, so despite guest kernel isolation it is not a hostile multi-tenant boundary.
- Host connectors and shared files remain part of the boundary.
- `--safe` requires the VM to use the existing `auto` network boundary, but it does not select the VM automatically.

## Memory options

`--memory` sets guest RAM capacity, not actual physical occupancy. On macOS / Apple Silicon, set `vm.memory_pool` to the socket path to share immutable compressed cold blocks; it defaults off, and pool loss fails attached VMs. `vm.ram_backing` selects a separate new RAM file and does not itself guarantee savings. `vm.ram_compression` uses the Linux FUSE Seekable compression path and is mutually exclusive with the pool. Read the [experiments and usage decisions](../../benchmarks/vm-memory/index.md) before enabling it.
