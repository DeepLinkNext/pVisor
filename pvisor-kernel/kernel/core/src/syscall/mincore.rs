// SPDX-License-Identifier: MPL-2.0

use ostd::{mm::VmIo, task::disable_preempt};

use super::SyscallReturn;
use crate::{fs::file::Permission, prelude::*, vm::vmar::VMAR_CAP_ADDR};

pub(super) fn sys_mincore(
    addr: Vaddr,
    len: usize,
    vector: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    if !addr.is_multiple_of(PAGE_SIZE) {
        return_errno!(Errno::EINVAL);
    }
    if VMAR_CAP_ADDR.checked_sub(addr).is_none_or(|gap| gap < len) {
        return_errno!(Errno::ENOMEM);
    }
    let space = ctx.user_space();
    let vmar = space.vmar();
    let pages = len.div_ceil(PAGE_SIZE);
    let mut bytes = [0u8; 256];
    let mut done = 0;
    while done < pages {
        let count = (pages - done).min(bytes.len());
        let start = addr + done * PAGE_SIZE;
        let end = start + count * PAGE_SIZE;
        let mappings = vmar.query(start..end);
        if !mappings.is_fully_mapped() {
            return_errno!(Errno::ENOMEM);
        }
        for mapping in mappings.iter() {
            // As on Linux, don't expose cache residency for other users' read-only files.
            let hide = mapping.inode().is_some_and(|inode| {
                inode.owner().ok() != Some(ctx.posix_thread.credentials().fsuid())
                    && inode.check_permission(Permission::MAY_WRITE).is_err()
            });
            let range = start.max(mapping.map_to_addr())..end.min(mapping.map_end());
            for va in range.step_by(PAGE_SIZE) {
                let present = hide || {
                    let guard = disable_preempt();
                    let mut cursor = vmar.vm_space().cursor(&guard, &(va..va + PAGE_SIZE))?;
                    cursor.query()?.1.is_some()
                };
                bytes[(va - start) / PAGE_SIZE] = u8::from(present || mapping.is_cached(va));
            }
        }
        // Copyout can itself fault on the queried address space.
        drop(mappings);
        space.write_bytes(
            vector.checked_add(done).ok_or(Errno::EFAULT)?,
            &bytes[..count],
        )?;
        done += count;
    }
    Ok(SyscallReturn::Return(0))
}
