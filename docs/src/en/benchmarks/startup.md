# Can a fresh VM start at Docker-like speed?

## Motivation {#motivation}

`pvisor run` starts a fresh VM with its own kernel for each task and returns the first line of output in about the same time as `docker run`. An agent can spend longer starting an environment than checking a script. Fast startup makes it practical to give each short task its own VM and discard it afterward.

With a local Alpine image, median time to first output was about a tenth of a second: 94 ms for Docker, 124 ms for pVisor with the default Linux firmware and 88 ms with the experimental Rust native guest kernel (RNGK).

## Experiment design {#interpretation}

Ready latency is the time from process launch to the first correct line of shell output. It measures how soon a new environment can run a command. Lower latency gives the agent a result sooner.

### Launching from the command line {#direct-launch-design}

On the same Linux/KVM host, Docker and both pVisor configurations used `run --rm` to print a fixed string from the same local Alpine 3.20 image. Each run created a fresh instance. No VMs were reserved. Docker had a two-CPU quota and 128 MiB of memory with no additional swap. Each pVisor VM had 2 vCPUs and 128 MiB of memory.

After one warmup round, the runner tested all three configurations in randomized order for 30 rounds. It checked output, exit status and instance removal after every run and kept all slow samples.

### Native processes and reference VMs {#vm-design}

Native starts the host shell directly. Firecracker and QEMU each boot a VM with 2 vCPUs and 128 MiB using the same Fedora kernel and minimal root disk. These independent measurements give a sense of scale. Each used three warmups and 60 Criterion statistical samples.

## Data and analysis {#results}

### Startup latency by execution mode {#ready}

| Execution mode | Median Ready (ms) | N |
| --- | ---: | ---: |
| Native | 0.86 | 60 |
| **pVisor VM · RNGK** | **87.77** | 30 |
| Docker | 94.15 | 30 |
| **pVisor VM · Linux FW** | **124.33** | 30 |
| Firecracker | 275.95 | 60 |
| QEMU microvm | 295.30 | 60 |
| QEMU Q35 | 640.72 | 60 |

In paired rounds, pVisor with the default Linux firmware took about 30 ms longer than Docker. The difference between RNGK and Docker was not statistically significant. The slowest RNGK run took 1.28 seconds. See the [latency distribution](../lab-notes/vm-startup-performance-analysis.md#run-limited).

### Sources and reproduction {#run}

[Same-image pilot](../lab-notes/vm-startup-performance-analysis.md#run-limited) · [Reference VM measurements](../lab-notes/vm-startup-performance-analysis.md#reference-vms) · [Reproduction guide](https://github.com/DeepLinkNext/pVisor/blob/main/benchmark/startup/README.md#prepared-environment-measurements)
