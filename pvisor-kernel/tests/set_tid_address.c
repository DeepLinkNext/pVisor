// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

enum mode { REGISTER, REPLACE, CANCEL };
enum { SENTINEL = -1 };

struct check {
    enum mode mode;
    int old_slot;
    int new_slot;
};

static int child(void *arg) {
    struct check *check = arg;
    long tid = syscall(SYS_gettid);
    int old = check->mode == REGISTER ? SENTINEL : (int)tid;
    assert(tid > 0 && check->old_slot == old);

    int *address = check->mode == CANCEL ? NULL : &check->new_slot;
    assert(syscall(SYS_set_tid_address, address) == tid);
    assert(check->old_slot == old && check->new_slot == SENTINEL);
    return 0;
}

static void run_case(enum mode mode) {
    static _Alignas(16) char stack[64 * 1024];
    struct check check = {mode, SENTINEL, SENTINEL};
    int flags = CLONE_VM | SIGCHLD;
    if (mode != REGISTER)
        flags |= CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID;
    int pid = clone(child, stack + sizeof(stack), flags, &check, NULL, NULL, &check.old_slot);
    assert(pid > 0);

    int status;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(check.old_slot == (mode == REGISTER ? SENTINEL : pid));
    assert(check.new_slot == (mode == CANCEL ? SENTINEL : 0));
}

int main(void) {
    run_case(REGISTER);
    run_case(REPLACE);
    run_case(CANCEL);
    puts("SET_TID_ADDRESS_OK");
}
