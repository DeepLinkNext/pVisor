# Docker basic command specifications

Read [spec.md](spec.md) for the feature contract. This feature owns individual
container and image commands; multi-service project behavior belongs to
[docker-compose](../docker-compose/spec.md).

## Regression tests

The [Podman gate](../../podman/README.md) runs selected upstream Bats tests
unchanged against `pvisor`. The [local regressions](regression/README.md)
include Rust integration targets, Bats `system/`, Go `e2e/` and upstream
inventory checks. Runtime tests need Linux/KVM or Apple Silicon/HVF with
matching firmware; parser tests do not establish container execution.

## Native Scrut contracts

The new [offline image lifecycle](S-DOCKER-001.md) and
[inert command refusal](S-DOCKER-002.md) cases use the real executable, private
stores and independent filesystem oracles. They require Bash and Python 3, not
a VM, FUSE or a registry. They do not replace the VM runtime regressions.

```sh
mise run cases -- --feature docker-cli --list
mise run cases -- --feature docker-cli
```
