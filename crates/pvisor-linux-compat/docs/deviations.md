# Differences and limits

These are [profile](profile.md) decisions, not results of a particular
run. An excluded target has no verdict, not even a verified refusal.

## Firmware and native guest limits

- **IPv6 (NET-004):** x86-64 Linux FW disables `CONFIG_IPV6`. The mapped
  TCP checks compare RNGK with stock Linux; IPv4 still runs on all three.
- **Process creation (TASK-003):** RNGK returns `ENOSYS` for the tested
  `rseq` requests and `EOPNOTSUPP` for explicit `clone3` TID selection
  and `CLONE_INTO_CGROUP`. The latter must not leave a waitable child.
- **Unix sockets (NET-011):** RNGK refuses unprivileged `SCM_RIGHTS`
  transfers that create the tested cycles with `EPERM`. An independent
  transfer remains possible. Peeking does not remove a queued reference.
- **Directory iteration (TMPFS-011/012):** creation order and cookies
  based on the original index plus two are RNGK requirements for these
  fixtures. Do not compare those values across filesystems.
- **Scheduling (CPU-003/004, SIG-004):** idle-peer placement, bounded
  yield progress and group termination during fork are RNGK stress checks.
  Their thresholds are not general Linux latency guarantees.

## Additional guest guarantees

- **Sparse writes (TMPFS-007/008):** all three kernels check `EFAULT`,
  unchanged size and zero data in the failed-write fixture. Fedora 6.14
  and 7.3 can charge a zero-filled page. Only the pVisor guests must
  preserve the hole (zero blocks and `SEEK_DATA` returning `ENXIO`).
- **Mount identity (VFS-003):** `/` and `/readonly` must be on distinct
  devices in both guests. Stock Linux lacks this fixture.
- **Staged filesystems (VFS-004/005/010):** first unprivileged creation
  must preserve the root-owned sticky parent. The eviction check requires
  full-page eviction and correct rereads after `POSIX_FADV_DONTNEED`.
  Regular-file copy-up must retain logical ownership and mode. For
  `virtiofs/root/copy-up-file`, a missing or changed original lower file
  after guest exit fails the case even if the in-guest checks passed.

## Reference observations outside the profile

For `devfs/ptmx/peer-lock` (PTY-007), locking alone leaves the open slave
writable. A refused peer open can set `TTY_IO_ERROR` in Linux
[pty_open](https://kernel.googlesource.com/pub/scm/linux/kernel/git/torvalds/linux/+/refs/tags/v6.14/drivers/tty/pty.c#219).
On Linux 7.3.11 an existing slave write then returned `EIO` before a
successful reopen. The probe checks before refusal and after reopening;
it does not require RNGK to reproduce the intermediate side effect.
