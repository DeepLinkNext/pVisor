# Accelerating container startup with on-demand loading

## Motivation {#motivation}

When a worker has no local image, on-demand loading can give an agent its first result sooner. For example, a shell command that checks the OS release in a Python image has no use for the interpreter or standard library. A full pull downloads both. pVisor fetches [Image Pack](../reference/shared-image-cache.md#publish-a-local-image) metadata first and downloads compressed chunks as the program reads files.

For a shell command in the same Python image, Docker took 1.44 seconds to pull the image and return the first output, transferring 41.31 MiB. With on-demand loading, pVisor took 253 ms and transferred 1.26 MiB with the default Linux firmware, or 171 ms and 1.33 MiB with RNGK.

## Experiment design {#interpretation}

Cold start time adds the image pull time on an empty client to the time from command launch to the first correct output. It measures how soon a fresh worker can return a result. A shorter cold start means less time waiting for the environment.

### Test environment {#environment}

Docker 29.10.2 and pVisor 0.4.0 fetched images from the same local HTTPS server on a Ryzen 7 9700X host running Fedora Linux/KVM, with no bandwidth shaping. Docker had a two-CPU quota and 512 MiB of memory with no additional swap. Each pVisor VM used 2 vCPUs and 512 MiB with either Linux firmware or the experimental Rust native guest kernel (RNGK).

Docker pulled complete OCI images. pVisor loaded the same images on demand from a published Image Pack V1. The publisher generated the directory index that RNGK downloaded on first use. Each `run --rm` created a fresh instance, first with an empty client cache and then with the cache from the first run. Each workload had three warmup rounds and 30 measured rounds in randomized order.

### Workloads {#workloads}

The same shell command read the OS release in Alpine 3.20 and Python 3.12 slim. A second task in the same Python image started the interpreter, parsed JSON and checked a SQLite query result. Timing included the wait for the first read of each dependency.

## Data and analysis {#results}

### How long does the first start take? {#application-comparison}

Median milliseconds from an empty cache to the first correct output, 30 rounds per cell. Image Pack publication took place before timing began.

| Execution mode | Alpine shell | Shell in Python image | SQLite query in Python image |
| --- | ---: | ---: | ---: |
| Docker full pull | 238 | 1437 | 1474 |
| pVisor Linux on demand | 190 | 253 | 519 |
| pVisor RNGK on demand | 133 | 171 | 377 |

For the same shell command, switching from Alpine to the larger Python image added about 1.2 seconds with Docker, 63 ms with pVisor Linux and 38 ms with RNGK.

### How much data did the worker fetch? {#transfer}

Total HTTPS response body bytes from image pull through normal exit on the first run, including the directory index and other metadata. Each cell shows the median in MiB over 30 rounds.

| Task | Docker full pull | pVisor Linux on demand | pVisor RNGK on demand |
| --- | ---: | ---: | ---: |
| Alpine shell | 3.46 | 0.91 | 0.92 |
| Shell in Python image | 41.31 | 1.26 | 1.33 |
| SQLite query in Python image | 41.31 | 4.77 | 4.84 |

Docker transferred 41.31 MiB for either command. With on-demand loading, only the SQLite query needed the Python interpreter and its dependencies. Both kernels fetched about 3.5 MiB more for the query.

### Running the same command again {#local-access}

With the cache populated, no task fetched image content again. Docker now started the Python query fastest: median time to the result in a new instance was 132 ms for Docker, 333 ms for pVisor Linux and 190 ms for RNGK.

### Sources and reproduction {#preparation}

[Full experiment summary](../assets/benchmarks/image-pack.provenance.json) · [Experiment protocol](https://github.com/DeepLinkNext/pVisor/blob/main/benchmark/storage/image-pack.md) · [Startup with a local image](startup.md) · [Historical V2 results](../lab-notes/lazy-image-v2-results.md)
