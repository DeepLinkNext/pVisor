# Retired native OCI task settings

These cases check rejection before launch, including when `--vm` is supplied.
They need the Unix CLI, Bash and Python, not a container runtime or a VM.
For VM-backed image containers see [Docker CLI](../docker-cli/README.md).

Native Scrut specifications own the public promises and checks for this feature.
Each ID is independent; related conventional regressions belong in `regression/`.
Shared resource and review rules are in the [specification README](../README.md).

```sh
mise run cases -- --feature container --list
mise run cases -- --feature container
```

- [S-DOC-030](S-DOC-030.md)
- [S-DOC-031](S-DOC-031.md)
- [S-DOC-032](S-DOC-032.md)
- [S-DOC-033](S-DOC-033.md)
- [S-DOC-048](S-DOC-048.md)
