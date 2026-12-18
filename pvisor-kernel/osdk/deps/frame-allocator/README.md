# osdk-frame-allocator

This is the default buddy system frame allocator shipped with
[OSDK](https://crates.io/crates/cargo-osdk). It relies on the physical frame
metadata system in [OSTD](https://crates.io/crates/ostd) to provide a heap-free
implementation of a buddy system allocator for OS kernels. It also features
per-CPU caches and pools for scalable allocations.

If a requested block cannot be allocated locally or globally, the allocator
drains local buddy pools into the global pool so blocks freed on different CPUs
can coalesce. A cache refill alone does not trigger this recovery: on refill
failure, the allocator retries the caller's actual request.

When the free-page reporter enables the WAL fork backlog, freed buddies
also supply best-effort 256 KiB hints. Only a successful removal under
the owning pool locks transfers ownership. The sole reporting worker
releases the report queue lock before touching pools. It checks individual
local pools and then the global pool for intact blocks.

On SMP guests, local merges of 16 to 128 KiB also supply possible split
addresses in the same 4,096-slot table. If no single pool holds the
block, the worker tries two local locks in CPU order without waiting.
It first verifies a gapless sequence of free buddy heads in those pools,
then removes them while still holding both locks. Failed validation
leaves both lists unchanged. No global drain or heap allocation is needed.
A completed reservation returns as one block through the normal deallocation path,
credits its actual size and bypasses hint generation.

Each quiet interval admits up to 160 successful reservations of 256 KiB.
If the budget runs out, the worker can resume the unvisited suffix after
another quiet interval, up to three times. Reservations already held in
the same chain count against queue and free-space limits. Any unrelated
reservation gives immediate reports priority.

This crate is part of the [Asterinas](https://github.com/asterinas/asterinas)
project.
