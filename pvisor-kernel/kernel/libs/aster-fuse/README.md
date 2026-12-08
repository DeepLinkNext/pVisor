# aster-fuse

`aster-fuse` is the shared FUSE protocol crate for Rust native kernel.

It provides the common protocol vocabulary used by in-kernel filesystem clients
that talk to FUSE-compatible servers. Keeping these definitions in one crate
allows clients to share the same request and reply formats instead of maintaining
their own copies.

The pVisor `READINDEX` extension decodes bounded directory pages. The caller
owns lookup references from decoded backing records and releases unused
references with `BATCH_FORGET`. The extension requires pVisor device negotiation
because its FUSE INIT bit overlaps the standard io_uring capability.
Standard `READDIRPLUS` shares the aligned-record decoder, but uses opaque
directory cookies, transfers lookups independently of attribute TTL, and
does not transfer lookup references for `.` or `..`.
On a negotiated image mount, the `READDIRPLUS_EOF` request flag asks for
a 64-bit exhaustion indicator before the standard records. The indicator is
one only on the final page. The reply budget includes the indicator.

With the private image batch device feature, `ReadImageBatch` names the shared
parent in the request header. The body contains 2–16 inode and length pairs
for whole files of at most 4 KiB. A successful reply concatenates exactly those
lengths in request order. Each output span can map its own destination page.

Negotiating `PVISOR_DATA_OBJECT` extends only `OPEN` replies from 16 to 24
bytes. A qualified read-only open returns a nonzero object ID and a fixed
length; the ID identifies data within the session, not permission to open
it. `CREATE` and `OPENDIR` retain the base reply even on these sessions.

When `PVISOR_OPEN_ATTR` is also negotiated, a read-only `OPEN` can
request a `GETATTR` reply for its opened handle appended after the
24-byte prefix. The server can omit the suffix, in which case the client
uses ordinary `GETATTR`. The suffix does not change authorization or
qualify an object for immutable caching.

## Scope

This crate only describes the FUSE protocol. It does not choose a transport,
submit requests, manage queues, or own I/O buffers. Those responsibilities
belong to the filesystem client built on top of it.
