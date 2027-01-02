// SPDX-License-Identifier: MPL-2.0

use super::*;

const QUERY: i32 = 0;
const PRIVATE: i32 = 1 << 3;
const REGISTER: i32 = 1 << 4;

fn barrier(command: i32, flags: i32) -> i64 {
    // SAFETY: all arguments are scalar.
    unsafe { rc(libc::syscall(libc::SYS_membarrier, command, flags, 0)) }
}

pub(super) fn register(s: &mut Suite) {
    s.contract("syscall/membarrier/private", Scope::Portable, || {
        let supported = i64::from(PRIVATE | REGISTER);
        ensure!(barrier(QUERY, 0) & supported == supported);
        ensure!(barrier(REGISTER, 1) == -i64::from(libc::EINVAL));
        ensure!(barrier(PRIVATE, 0) == -i64::from(libc::EPERM));
        ensure!(barrier(REGISTER, 0) == 0 && barrier(REGISTER, 0) == 0);
        let worker = std::thread::spawn(|| (0..32).all(|_| barrier(PRIVATE, 0) == 0));
        ensure!((0..32).all(|_| barrier(PRIVATE, 0) == 0));
        ensure!(worker.join().unwrap());
        Ok(())
    });
}
