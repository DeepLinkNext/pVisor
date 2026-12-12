// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <linux/sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static void check_rejected(struct clone_args args, int expected_errno) {
    long result = syscall(SYS_clone3, &args, sizeof(args));
    if (result == 0)
        _exit(1);
    assert(result == -1 && errno == expected_errno);
    assert(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
}

int main(void) {
    struct clone_args args = {.exit_signal = SIGCHLD};
    long pid = syscall(SYS_clone3, &args, sizeof(args));
    if (pid == 0)
        _exit(0);
    int status;
    assert(pid > 0 && waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);

    int requested_tid = 1234;
    args.set_tid = (uintptr_t)&requested_tid;
    args.set_tid_size = 1;
    check_rejected(args, EOPNOTSUPP);

    args = (struct clone_args){.flags = CLONE_INTO_CGROUP, .exit_signal = SIGCHLD};
    check_rejected(args, EOPNOTSUPP);

    args.flags = UINT64_C(1) << 63;
    check_rejected(args, EINVAL);
    puts("CLONE3_CONTRACT_OK");
}
