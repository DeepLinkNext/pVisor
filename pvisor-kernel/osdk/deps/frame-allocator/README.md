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

Pool balancing skips byte targets smaller than one page. If a requested
block is unavailable, balancing tries progressively smaller orders down to
pairs of pages without recursive calls. A one-page target still moves one page.

This crate is part of the [Asterinas](https://github.com/asterinas/asterinas)
project.
