# pVisor media kit

**Beyond Containers. Built for Agents.**

An agent-friendly sandbox and container runtime with Docker compatibility, VM isolation, and reviewable execution.

## pVisor 0.5.0 preview {#v050-film}

<video class="pv-release-film" controls playsinline preload="none" poster="../assets/pvisor-0.5.0.webp" src="assets/pvisor-0.5.0.mp4" aria-label="The π Field — pVisor 0.5.0, silent release film"></video>

[Watch the film (MP4, 40 seconds)](assets/pvisor-0.5.0.mp4) · [Release notes and upgrade guide](changelog.md#v050)

**The π Field** is a silent animation. Containers changed how we ship software. Agents are changing how we build it. The matrix shows four design choices: keep OCI images, give each image container its own VM, review staged changes before applying them and read published Image Packs on demand.

## Share the project {#copy}

**Short post**

> pVisor is a container runtime for the agent era. Keep your OCI images, run each image container in its own VM and give agents a staged workspace to explore. [See how it works](https://deeplinknext.github.io/pVisor/why/).

**For an article or meetup**

> An image packages a toolchain. An agent decides what to run next. pVisor lets you keep familiar container workflows while giving each image container its own VM. Choose persistent volumes for services or staged workspaces for changes you want to review. Workers can read published Image Packs on demand. On supported hosts, you can also share identical memory pages across VMs.

Use `pVisor` in text, `pvisor` for the command and `pvisor-sandbox` for the [Python distribution](https://pypi.org/project/pvisor-sandbox/). Link to the [repository](https://github.com/DeepLinkNext/pVisor) and the [release](https://github.com/DeepLinkNext/pVisor/releases) you tried. The four pillars are **Compatibility, Isolation, Control and Efficiency**.

## Artwork {#artwork}

![pVisor: a container runtime for the agent era. Blue cells form the π symbol.](../assets/logos/pvisor-social.png)

- [Sharing card, 1280 × 630 PNG](../assets/logos/pvisor-social.png) · [Chinese card](../assets/logos/pvisor-social-zh.png)
- [Wordmark](../assets/logos/pvisor-logo.png) · [Square icon](../assets/logos/pvisor-icon.png)
- [11-second π field animation](../assets/logos/pvisor-review.gif) · [Chinese animation](../assets/logos/pvisor-review-zh.gif)

Preserve the supplied colors, aspect ratio and letterforms. Use the PNG for a static preview. Suggested GIF alt text: “Blue cells rise from a white grid to form the pVisor π.” The animation illustrates the brand; the number of cells does not represent measured capacity.

## Record a separate 30-second technical demo {#walkthrough}

Use the disposable Python project from the [Codex delegation guide](../guides/agents/codex.md#codex-vm). Check `pvisor agent delegate codex --help` and show the build you used. You need a working VM, Git, Python 3, Node.js 22.19+ and a signed-in host Codex with model credit. Only delegated commands run in the offline VM. These are editing cues, not measured execution times.

| Time | On screen | Narration |
| --- | --- | --- |
| 0–5 s | Run `python3 -B -m unittest checks` on the host. | “The formatter prints 95s. The test expects 1m 35s.” |
| 5–14 s | Delegate the fix and the test run with `pvisor agent delegate codex`. | “Codex can edit and test the code in a staged workspace.” |
| 14–21 s | Compare the VM result with a fresh host run before writeback. | “The test passes in the VM. My checkout still reproduces the bug.” |
| 21–30 s | Review the diff, confirm the target, apply `duration.py` and rerun the host tests. | “I review the patch, apply it and test the updated project.” |

Stop on unexpected output or changes to `checks.py`. Hide credentials, private paths and customer data. Without a model account, demonstrate staging on [Linux](../start/first-run.md#docker-stage) or [Apple Silicon](../start/first-run.md#macos-stage) instead.

## Describe the limits {#scope}

Specify the [supported Docker CLI and Compose subset](../reference/cli.md#container-commands); pVisor does not provide the Docker Engine API. Staging cannot undo [external effects](../security/index.md#boundaries). For performance claims, cite the [workload, machine, comparison and trade-offs](../benchmarks/index.md). Distinguish [proposals](roadmap.md#versioned-execution) from features in a tested build.
