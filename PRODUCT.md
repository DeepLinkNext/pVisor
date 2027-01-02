# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Users

- Developers who already use containers and want to give coding agents a working
  toolchain without giving every experiment direct write access to their project.
- Engineers building CI, evaluation or agent platforms who need to compare
  isolation, compatibility and the cost of running many independent tasks.

## Product Purpose

pVisor is an open-source **container runtime for the agent era**.
中文定位：**面向 Agent 时代的容器运行时**。

An image packages the tools. An agent chooses what to run
next from the results it sees. The runtime gives that work an execution
boundary and lets the developer decide how its results reach the project.

Success means a developer can run a familiar workload, explain what it could
access, and verify what changed. Platform teams also need to know how many
tasks finish correctly within their resource budget.

## Positioning

**Beyond Containers. Built for Agents.**

pVisor combines existing OCI images, a dedicated VM per image container and
optional staged workspaces. Execution isolation and accepting changes are
separate decisions. A service can write to a persistent volume; an agent can
build and test against private edits while the original project stays unchanged.

Execution infrastructure for agentic computing is the long-term vision.
Keep it distinct from the runtime available today. A tutorial, a particular
agent integration or a single file operation does not define the product.

## Operating Context

The bilingual [documentation site](docs/README.md), [README](README.md) and
[中文 README](README.zh-CN.md) support self-service evaluation. The web surface
explains a locally installed runtime; the browser simulation runs no workloads.

The [first container](docs/src/en/start/container-quickstart.md) needs no
model account. The documented hosts are Linux x86_64 with KVM and Apple Silicon
macOS with Hypervisor.framework. Distinguish a released CLI from a source
build before recommending commands.

## Capabilities and Constraints

- **Compatibility / 兼容:** reuse OCI images and a subset of Docker CLI
  workflows without a Docker daemon. Compose support is experimental.
  pVisor does not provide the Docker Engine API.
- **Isolation / 隔离:** each image container has its own guest kernel.
  Linux `@host` uses the host kernel. Mounts, credentials and network access
  still determine what a workload can reach.
- **Control / 可控:** staged changes can be reviewed, applied or discarded.
  A writable bind writes through. A successful test in a stage does not verify
  a different selection. Retest the resulting project. Discarding pending edits
  cannot undo earlier writes or external requests.
- **Efficiency / 高效:** published Image Packs support on-demand reads.
  Supported hosts can share identical memory pages across VMs. Compare cold
  and warm runs, memory savings and readback cost for the actual workload.

## Brand Commitments

Use **pVisor** in prose, `pvisor` for the CLI and `pvisor-sandbox` for the
Python distribution. Keep PolicyVisor only as a historical name. Preserve
the [original π + Visor artwork](docs/overrides/assets/logos/README.md) and
the chosen **The π Field / 计算矩阵** identity. The matrix represents
independent execution environments, not a measured concurrency level.
Reserve version numbers for release artwork.

## Evidence on Hand

- [First run](docs/src/en/start/first-run.md) and [review and apply](docs/src/en/guides/review-apply.md)
  document commands, observable results and recovery boundaries.
- [Benchmarks](docs/src/en/benchmarks/index.md) provide workload-specific
  evidence. Cite the build, environment, baseline and trade-offs.
- The [media kit](docs/src/en/community/media-kit.md) and
  [browser demo](docs/overrides/home-demo.html) are illustrations, not
  terminal recordings, customer results or performance measurements.
- [Release notes](docs/src/en/community/changelog.md) identify version changes.
  [Roadmap proposals](docs/src/en/community/roadmap.md) are not shipped features.
- [Workspace versions](docs/src/en/reference/cli.md#workspace-versions)
  landed on `main` in PR #365, after stable `0.4.0`. A retained file view is distinct
  from a writeback record, a running process and a verified subset of files.

## Product Principles

1. Preserve familiar workflows and name the first compatibility boundary.
2. Make it possible to tell what ran, what changed and what was accepted.
3. Evaluate resource use per correctly completed task, not by startup time alone.
4. Give developers a way to verify a claim before asking them to trust it.

## Accessibility & Inclusion

Keep English and Simplified Chinese equivalent in commands, outcomes and
limitations. Support mobile and desktop reading, keyboard navigation, visible
focus and reduced motion. Provide a readable alternative to motion and
simulation, and keep essential safety information next to the relevant action.
