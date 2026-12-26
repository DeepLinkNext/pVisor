# osdk-frame-allocator

This is the default buddy system frame allocator shipped with
[OSDK](https://crates.io/crates/cargo-osdk). It relies on the physical frame
metadata system in [OSTD](https://crates.io/crates/ostd) to provide a heap-free
implementation of a buddy system allocator for OS kernels. It also features
per-CPU caches and pools for scalable allocations.

If a requested block cannot be allocated locally or globally, the allocator
drains local buddy pools into the global pool so blocks freed on different CPUs
can coalesce. A cache refill takes up to its target count from the smallest usable buddy,
leaving larger runs intact when smaller ones are available. A refill alone does not trigger this recovery: on refill
failure, the allocator retries the caller's actual request.

When enough memory is available, the allocator sets aside one aligned
run of up to 1/64 of free memory, capped at 64 MiB on 4 KiB pages.
Any request can use it after the ordinary pools are exhausted. A batched
release can span both pools. The allocator splits it at the reserve
boundaries before caching so only ordinary frames enter per-CPU caches.

Pool balancing skips byte targets smaller than one page. If a requested
block is unavailable, balancing tries progressively smaller orders down to
pairs of pages without recursive calls. A one-page target still moves one page.

When the free-page reporter enables the root WAL backlog, freed buddies
also supply best-effort 256 KiB hints. Only a successful removal under
the owning pool locks transfers ownership. The sole reporting worker
releases the report queue lock before touching pools. It checks the reserve
for addresses inside it. For other addresses it checks individual local
pools and then the global pool for intact blocks.

Local merges of 16 to 128 KiB also supply hints. If no single pool
holds the block on SMP, the worker tries two local locks in CPU order
without waiting. It verifies a gapless sequence of free buddy heads
before removing any of them. A completed reservation returns through
the normal deallocation path and bypasses hint generation.

The WAL reporting worker allocates a bitmap once after heap initialization,
before taking the queue lock. One bit represents each 256 KiB region up to
the highest physical end address in the boot map. A failed allocation leaves
only immediate reporting enabled. Freeing a buddy atomically marks up to
eight adjacent bits without allocating. An immediate 2 MiB reservation
clears its eight bits. The consumer clears one bit as it starts a region,
so later frees can mark that region for another visit.

The worker selects a slice budget at each quiet interval. Pending bits
estimate demand and can include partially free regions. Below 8 MiB free
the interval is always 200 ms and no reservation is allowed.

| Pending bits | Quiet interval | Total bytes | Total attempts | 32 KiB attempts | 32 KiB successes |
|---|---|---|---|---|---|
| 0–15 | 200 ms | 4 MiB | 256 | 64 | 32 |
| 16 or more | 5 ms | 40 MiB | 1,024 | 256 | 128 |

All sizes share the total limits. A failed 256 KiB claim leads to four
64 KiB attempts. Each failed quarter can be tried as two 32 KiB halves.
The cursor remembers the next untried piece across budget limits, new
activity and pauses for runnable work or immediate reservations. A failed
half is consumed. A fresh hint is required to revisit a finished region.
No new release is required to resume unfinished work.

Each piece needs a fresh ownership check. A mixed chain charges earlier
reservations at 256 KiB each against the free-space limit. Actual bytes
are debited at reservation and credited only after device completion.

This crate is part of the [Asterinas](https://github.com/asterinas/asterinas)
project.
