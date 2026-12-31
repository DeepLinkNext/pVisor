// SPDX-License-Identifier: MPL-2.0

//! System call dispatch in the ARM architecture.

#[path = "./generic.rs"]
mod generic;

use crate::syscall::{
    mprotect::{sys_pkey_alloc, sys_pkey_free, sys_pkey_mprotect},
    rename::sys_renameat,
};

generic::define_syscalls_with_generic_syscall_table! {
    SYS_RENAMEAT = 38 => sys_renameat(args[..4]);
    SYS_PKEY_MPROTECT = 288 => sys_pkey_mprotect(args[..4]);
    SYS_PKEY_ALLOC = 289 => sys_pkey_alloc(args[..2]);
    SYS_PKEY_FREE = 290 => sys_pkey_free(args[..1]);
}
