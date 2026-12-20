// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <linux/sched.h>
#include <signal.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static void check_detached(void) {
    int pidfd = -1;
    long pid = syscall(SYS_clone, CLONE_DETACHED | CLONE_PIDFD | SIGCHLD,
                       NULL, &pidfd, NULL, NULL);
    if (pid == 0)
        _exit(1);
    assert(pid == -1 && errno == EINVAL && pidfd == -1);

    struct clone_args args = {.flags = CLONE_DETACHED, .exit_signal = SIGCHLD};
    pid = syscall(SYS_clone3, &args, sizeof(args));
    if (pid == 0)
        _exit(1);
    assert(pid == -1 && errno == EINVAL);
    assert(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);

    pid = syscall(SYS_clone, CLONE_DETACHED | SIGCHLD, NULL, NULL, NULL, NULL);
    if (pid == 0)
        _exit(37);
    assert(pid > 0);
    int status;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 37);
}

static void check_wait_events(void) {
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0)
        _exit(42);

    siginfo_t info = {0};
    assert(waitid(P_PID, pid, &info, WEXITED | WNOWAIT) == 0);
    assert(info.si_pid == pid && info.si_code == CLD_EXITED && info.si_status == 42);

    // Observe a known zombie without consuming an unrequested exit.
    assert(syscall(SYS_waitid, P_PID, pid, &info, WSTOPPED | WNOHANG, NULL) == 0);
    assert(info.si_pid == 0 && info.si_signo == 0);
    assert(waitid(P_PID, pid, &info, WCONTINUED | WNOHANG) == 0);
    assert(info.si_pid == 0);
    assert(syscall(SYS_wait4, pid, NULL, WEXITED, NULL) == -1 && errno == EINVAL);
    assert(syscall(SYS_wait4, pid, NULL, WNOWAIT, NULL) == -1 && errno == EINVAL);
    assert(waitid(P_PID, pid, &info, WEXITED) == 0);
    assert(info.si_pid == pid && info.si_code == CLD_EXITED && info.si_status == 42);
    assert(waitpid(pid, NULL, WNOHANG) == -1 && errno == ECHILD);
}

int main(void) {
    // An unknown number takes the dispatcher's fallback, not the rseq handler.
    assert(syscall(-1L) == -1 && errno == ENOSYS);
    for (int i = 0; i < 3; ++i)
        assert(syscall(SYS_rseq, NULL, 0, 0, 0) == -1 && errno == ENOSYS);
    check_detached();
    check_wait_events();
    puts("SYSCALL_COMPAT_OK");
}
