// SPDX-License-Identifier: MPL-2.0

//! System V shared segments. The namespace owns live keys; after IPC_RMID
//! only the VM mappings keep storage alive, including inherited mappings.

use super::{IPC_PRIVATE, IpcFlags, IpcKey, IpcNamespace};
use crate::{
    prelude::*,
    process::{Gid, Pid, Uid, credentials::capabilities::CapSet},
    security::lsm::hooks as lsm_hooks,
    time::clocks::RealTimeCoarseClock,
    vm::{
        page_cache::{Vmo, VmoFlags, VmoOptions},
        perms::VmPerms,
        vmar::{
            MmapMode, VMAR_CAP_ADDR, VMAR_LOWEST_ADDR, VmarMapOffset, is_userspace_vaddr_range,
        },
    },
};

const SHMMNI: usize = 4096;
const SHM_RDONLY: u32 = 0o10000;
const SHM_DEST: u32 = 0o1000;

#[derive(Default)]
pub(super) struct Segments {
    next_id: i32,
    by_id: BTreeMap<i32, Segment>,
}

struct Segment {
    key: IpcKey,
    uid: Uid,
    gid: Gid,
    mode: u32,
    size: usize,
    creator: Pid,
    last_pid: Pid,
    created: u64,
    attached: u64,
    detached: u64,
    owner: Option<Arc<Vmo>>,
    backing: Weak<Vmo>,
}

/// Linux 64-bit `shmid64_ds`, including `ipc64_perm`. IDs are not recycled.
#[repr(C)]
#[derive(Clone, Copy, Default, Pod)]
pub(crate) struct ShmidDs {
    key: i32,
    uid: u32,
    gid: u32,
    cuid: u32,
    cgid: u32,
    mode: u32,
    seq_and_padding: u64,
    unused: [u64; 2],
    size: u64,
    atime: u64,
    dtime: u64,
    ctime: u64,
    cpid: u32,
    lpid: u32,
    nattch: u64,
    reserved: [u64; 2],
}

fn now() -> u64 {
    RealTimeCoarseClock::get().read_time().as_secs()
}

impl IpcNamespace {
    fn capable(&self, ctx: &Context, capability: CapSet) -> bool {
        lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
            self.owner.as_ref(),
            ctx.posix_thread,
            capability,
        ))
        .is_ok()
    }

    fn check_access(&self, ctx: &Context, segment: &Segment, bits: u32) -> Result<()> {
        let credentials = ctx.posix_thread.credentials();
        let shift = if credentials.euid() == segment.uid {
            6
        } else if credentials.egid() == segment.gid || credentials.groups().contains(&segment.gid) {
            3
        } else {
            0
        };
        if (segment.mode >> shift) & bits != bits && !self.capable(ctx, CapSet::IPC_OWNER) {
            return_errno!(Errno::EACCES);
        }
        Ok(())
    }

    pub(crate) fn shmget(
        &self,
        ctx: &Context,
        key: IpcKey,
        size: usize,
        flags: u32,
    ) -> Result<i32> {
        let mode = flags & 0o777;
        let flags = IpcFlags::from_bits(flags & !0o777).ok_or(Errno::EINVAL)?;
        if !(flags - (IpcFlags::IPC_CREAT | IpcFlags::IPC_EXCL)).is_empty() {
            return_errno!(Errno::EINVAL);
        }
        let mut table = self.shm.lock();
        if key != IPC_PRIVATE {
            if let Some((&id, segment)) = table.by_id.iter().find(|(_, s)| s.key == key) {
                if flags.contains(IpcFlags::IPC_CREAT | IpcFlags::IPC_EXCL) {
                    return_errno!(Errno::EEXIST);
                }
                if size > segment.size {
                    return_errno!(Errno::EINVAL);
                }
                self.check_access(ctx, segment, (mode | mode >> 3 | mode >> 6) & 7)?;
                return Ok(id);
            }
            if !flags.contains(IpcFlags::IPC_CREAT) {
                return_errno!(Errno::ENOENT);
            }
        }
        if size == 0 || size > VMAR_CAP_ADDR - VMAR_LOWEST_ADDR {
            return_errno!(Errno::EINVAL);
        }
        table.by_id.retain(|_, s| s.backing.strong_count() != 0);
        if table.by_id.len() >= SHMMNI {
            return_errno!(Errno::ENOSPC);
        }
        let id = table.next_id.checked_add(1).ok_or(Errno::ENOSPC)?;
        let vmo = VmoOptions::new(size).flags(VmoFlags::SYSV_SHM).alloc()?;
        let credentials = ctx.posix_thread.credentials();
        table.by_id.insert(
            id,
            Segment {
                key,
                size,
                mode,
                uid: credentials.euid(),
                gid: credentials.egid(),
                creator: ctx.process.pid(),
                last_pid: 0,
                created: now(),
                attached: 0,
                detached: 0,
                backing: Arc::downgrade(&vmo),
                owner: Some(vmo),
            },
        );
        table.next_id = id;
        Ok(id)
    }

    pub(crate) fn shmat(&self, ctx: &Context, id: i32, addr: Vaddr, flags: u32) -> Result<Vaddr> {
        if flags & !SHM_RDONLY != 0 {
            return_errno!(Errno::EINVAL);
        }
        let mut table = self.shm.lock();
        let segment = table.by_id.get_mut(&id).ok_or(Errno::EINVAL)?;
        let vmo = segment.backing.upgrade().ok_or(Errno::EINVAL)?;
        if addr != 0
            && (!addr.is_multiple_of(PAGE_SIZE) || !is_userspace_vaddr_range(addr, vmo.size()))
        {
            return_errno!(Errno::EINVAL);
        }
        let writable = flags & SHM_RDONLY == 0;
        self.check_access(ctx, segment, if writable { 6 } else { 4 })?;
        let mut perms = VmPerms::READ;
        let mut may = VmPerms::MAY_READ;
        if writable {
            perms |= VmPerms::WRITE;
            may |= VmPerms::MAY_WRITE;
        }
        let user = ctx.user_space();
        let mut map = user
            .vmar()
            .new_map(vmo.size(), perms)
            .vmo(vmo)
            .may_perms(may)
            .map_mode(MmapMode::Shared);
        if addr != 0 {
            map = map.offset(VmarMapOffset::FixedNoReplace(addr));
        }
        let base = map.build().map_err(|err| match err.error() {
            Errno::EEXIST => Error::new(Errno::EINVAL),
            _ => err,
        })?;
        segment.attached = now();
        segment.last_pid = ctx.process.pid();
        Ok(base)
    }

    pub(crate) fn shmdt(&self, ctx: &Context, base: Vaddr) -> Result<()> {
        let segment = ctx.user_space().vmar().detach_shm(base)?;
        let backing = Arc::downgrade(&segment);
        drop(segment);
        let mut table = self.shm.lock();
        if let Some(s) = table
            .by_id
            .values_mut()
            .find(|s| s.backing.ptr_eq(&backing))
        {
            s.detached = now();
            s.last_pid = ctx.process.pid();
        }
        Ok(())
    }

    pub(crate) fn remove_shm(&self, ctx: &Context, id: i32) -> Result<()> {
        let mut table = self.shm.lock();
        let s = table.by_id.get_mut(&id).ok_or(Errno::EINVAL)?;
        if s.backing.strong_count() == 0 {
            return_errno!(Errno::EINVAL);
        }
        if ctx.posix_thread.credentials().euid() != s.uid && !self.capable(ctx, CapSet::SYS_ADMIN) {
            return_errno!(Errno::EPERM);
        }
        s.key = IPC_PRIVATE;
        s.mode |= SHM_DEST;
        s.owner = None;
        Ok(())
    }

    pub(crate) fn stat_shm(&self, ctx: &Context, id: i32) -> Result<ShmidDs> {
        let table = self.shm.lock();
        let s = table.by_id.get(&id).ok_or(Errno::EINVAL)?;
        let vmo = s.backing.upgrade().ok_or(Errno::EINVAL)?;
        self.check_access(ctx, s, 4)?;
        let nattch = vmo.rmap().lock().mapping_count() as u64;
        Ok(ShmidDs {
            key: s.key,
            uid: s.uid.into(),
            gid: s.gid.into(),
            cuid: s.uid.into(),
            cgid: s.gid.into(),
            mode: s.mode,
            size: s.size as u64,
            atime: s.attached,
            dtime: s.detached,
            ctime: s.created,
            cpid: s.creator,
            lpid: s.last_pid,
            nattch,
            ..Default::default()
        })
    }
}
