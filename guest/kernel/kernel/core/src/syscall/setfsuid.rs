// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{Uid, posix_thread::ContextPthreadAdminApi},
};

pub(super) fn sys_setfsuid(uid: i32, ctx: &Context) -> Result<SyscallReturn> {
    let fsuid = if uid >= 0 {
        Some(Uid::new(uid.cast_unsigned()))
    } else {
        None
    };

    debug!("fsuid = {:?}", fsuid);

    let old_fsuid = ctx
        .update_ids(|credentials| credentials.set_fsuid(fsuid))
        .unwrap_or_else(|old| old);

    Ok(SyscallReturn::Return(
        <Uid as Into<u32>>::into(old_fsuid) as _
    ))
}
