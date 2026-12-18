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

Local merges of 16 to 128 KiB also supply hints in the same 4,096-slot
table. If no single pool holds the block on SMP, the worker tries two
local locks in CPU order without waiting.
It first verifies a gapless sequence of free buddy heads in those pools,
then removes them while still holding both locks. Failed validation
leaves both lists unchanged. No global drain or heap allocation is needed.
A completed reservation returns as one block through the normal deallocation path,
credits its actual size and bypasses hint generation.

Before each timed wait the worker looks for 16 occupied hint slots.
These cover 4 MiB of candidate address space, including fragments.
Finding that many shortens the quiet interval from 200 ms to 5 ms.
The read-only scan leaves hints and the sweep cursor unchanged.
Only the worker estimates the backlog, so freeing a block requires
no extra accounting.

Each coarse slice admits up to 160 successful reservations of 256 KiB.
If the budget runs out, the worker can resume the unvisited suffix after
another quiet interval, up to three times. The worker puts failed hints
back only in empty slots. After the coarse slices and another quiet
interval, it revisits the scanned prefix at most once and reserves up to
512 aligned 64 KiB blocks. This pass does not advance the coarse cursor.
Every piece is validated and returned independently. Reservations already
held in the same chain count against queue and free-space limits. Any
unrelated reservation gives immediate reports priority.

This crate is part of the [Asterinas](https://github.com/asterinas/asterinas)
project.
