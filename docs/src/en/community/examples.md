# Test file changes, network access and model routing

For a VM-backed workflow, start with [an image container](../start/container-quickstart.md) or [an evaluation job](../start/infrastructure.md). The [`examples/`](https://github.com/DeepLinkNext/pVisor/tree/main/examples) scripts below check individual file, network and model-call behaviors. Each `run.sh` manages its own `.work/` directory and reports persistent outputs.

```bash
mise run examples
```

## pVisor

| Example | Description |
| --- | --- |
| `01-filesystem-isolation` | Transactional workspace isolation |
| `02-changeset-management` | Review, apply and discard |
| `03-network-isolation` | Explicit proxy policy and its boundaries |
| `04-gateway-llm-control` | Embedded Gateway routing without a local transcript |

Requires macOS or Linux, Cargo, Python 3 and common POSIX tools such as `jq`. Filesystem examples require Linux FUSE3. Run `mise run examples -- 01-filesystem-isolation 02-changeset-management` for FUSE-dependent examples 01/02, or `mise run examples -- 03-network-isolation 04-gateway-llm-control` for examples 03/04 without FUSE.

Start with `pvisor/01-filesystem-isolation`, then changeset management.

See [Guides](../guides/index.md) for tasks. Examples validate product paths; [CLI reference](../reference/cli.md) defines exact command syntax.
