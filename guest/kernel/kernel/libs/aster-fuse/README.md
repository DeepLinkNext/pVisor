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

Negotiating `PVISOR_DATA_OBJECT` extends only `OPEN` replies from 16 to 24
bytes. A qualified read-only open returns a nonzero object ID and a fixed
length; the ID identifies data within the session, not permission to open
it. `CREATE` and `OPENDIR` retain the base reply even on these sessions.

Virtio-fs device bit 11 (`PVISOR_METADATA_OPS`) enables `UNLINK_NLINK`
(`0x50560006`). The header identifies the parent. The body is the pinned
child node ID as a little-endian u64 followed by the NUL-terminated leaf
name. Success returns one little-endian u64: a post-unlink link count or
`u64::MAX` if unavailable. The two host operations are not atomic. An
unavailable observation must never cause a retry of the mutation.
Standard `UNLINK` remains header-only on success.

`FUSE_FALLOCATE` sends the open handle, offset, length, mode and zero
padding. The client requests allocation with mode 0 or KEEP_SIZE (1);
success has no reply payload.

## Scope

This crate only describes the FUSE protocol. It does not choose a transport,
submit requests, manage queues, or own I/O buffers. Those responsibilities
belong to the filesystem client built on top of it.
