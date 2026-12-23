// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ptrace.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

enum { THREAD = 1, GROUP, USER, RT = 1 << 13, BE = 2 << 13, IDLE = 3 << 13 };
enum { NEWTIME = 0x80 };
static const char current[] = "/proc/self/ns/time";
static const char pending[] = "/proc/self/ns/time_for_children";

static void wait_ok(pid_t pid) {
    int status;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static long get_io(int which, int who) {
    return syscall(SYS_ioprio_get, which, who);
}

static long set_io(int which, int who, int priority) {
    return syscall(SYS_ioprio_set, which, who, priority);
}

static void check_priority(void) {
    assert(setpgid(0, 0) == 0);
    assert(set_io(THREAD, 0, 0) == 0 && get_io(THREAD, 0) == 0);
    assert(setpriority(PRIO_PROCESS, 0, 10) == 0);
    assert(get_io(GROUP, getpgrp()) == BE + 6);
    assert(set_io(THREAD, 0, BE + 13) == 0 && get_io(THREAD, getpid()) == BE + 13);
    assert(set_io(THREAD, 0, 1) == -1 && errno == EINVAL);
    assert(set_io(THREAD, 0, 4 << 13) == -1 && errno == EINVAL);
    assert(get_io(THREAD, 0) == BE + 13);
    assert(get_io(GROUP, -1) == -1 && errno == ESRCH);
    assert(set_io(USER, -1, BE) == -1 && errno == ESRCH);
    assert(set_io(THREAD, 0, BE + 5) == 0);
    int ready[2], done[2];
    assert(pipe(ready) == 0 && pipe(done) == 0);
    pid_t pid = fork();
    assert(pid >= 0);
    char byte;
    if (!pid) {
        assert(get_io(THREAD, 0) == BE + 5);
        assert(set_io(THREAD, 0, BE + 2) == 0);
        assert(write(ready[1], "x", 1) == 1);
        assert(read(done[0], &byte, 1) == 1);
        assert(get_io(THREAD, 0) == IDLE);
        _exit(0);
    }
    assert(read(ready[0], &byte, 1) == 1);
    assert(get_io(THREAD, 0) == BE + 5 && get_io(GROUP, 0) == BE + 2);
    assert(set_io(GROUP, getpgrp(), IDLE) == 0);
    assert(get_io(THREAD, pid) == IDLE && get_io(THREAD, 0) == IDLE);
    assert(write(done[1], "x", 1) == 1);
    wait_ok(pid);
    for (int i = 0; i < 2; ++i) {
        close(ready[i]);
        close(done[i]);
    }

    pid = syscall(SYS_clone, CLONE_IO | SIGCHLD, 0, 0, 0, 0);
    assert(pid >= 0);
    if (!pid) {
        assert(set_io(THREAD, 0, BE + 1) == 0);
        _exit(0);
    }
    wait_ok(pid);
    assert(get_io(THREAD, 0) == BE + 1);
    assert(set_io(USER, 0, BE + 7) == 0 && get_io(USER, 0) == BE + 7);
    assert(set_io(USER, 0, 0) == 0 && get_io(USER, 0) == RT + 4);
    assert(setuid(23456) == 0);
    assert(set_io(USER, 23456, BE + 3) == 0 && get_io(USER, 0) == BE + 3);
    assert(set_io(USER, 0, BE) == -1 && errno == EPERM);
    assert(set_io(THREAD, 0, RT) == -1 && errno == EPERM);
    assert(set_io(THREAD, getppid(), BE) == -1 && errno == EPERM);
    assert(get_io(THREAD, 0) == BE + 3);
}

static void check_ptrace(void) {
    assert(syscall(SYS_ptrace, -1, 0, 0, 0) == -1 && errno == ESRCH);
    assert(syscall(SYS_ptrace, -1, getpid(), 0, 0) == -1 && errno == ESRCH);
    assert(syscall(SYS_ptrace, PTRACE_CONT, 0, 0, -1) == -1 && errno == ESRCH);
    pid_t pid = fork();
    assert(pid >= 0);
    if (!pid) {
        assert(syscall(SYS_ptrace, PTRACE_TRACEME, 0, 0, 0) == 0);
        assert(raise(SIGSTOP) == 0);
        _exit(0);
    }
    int status;
    assert(waitpid(pid, &status, 0) == pid && WIFSTOPPED(status));
    assert(syscall(SYS_ptrace, -1, pid, 0, 0) == -1 && errno == EIO);
    assert(syscall(SYS_ptrace, PTRACE_CONT, pid, 0, 0) == 0);
    wait_ok(pid);
}

static ino_t ns_id(const char *name) {
    struct stat st;
    assert(stat(name, &st) == 0);
    return st.st_ino;
}

static void *check_thread(void *arg) {
    assert(ns_id(current) == *(ino_t *)arg);
    assert(ns_id(pending) != ns_id(current));
    return NULL;
}

static void *private_files(void *arg) {
    int fd = *(int *)arg;
    assert(setns(fd, NEWTIME) == -1 && errno == EUSERS);
    assert(unshare(NEWTIME | CLONE_FILES | CLONE_FS) == 0);
    assert(close(fd) == 0);
    umask(0077);
    return NULL;
}

static void check_mixed(void) {
    int fd = open(current, O_RDONLY);
    assert(fd >= 0);
    umask(0022);
    pthread_t thread;
    assert(pthread_create(&thread, NULL, private_files, &fd) == 0);
    assert(pthread_join(thread, NULL) == 0);
    assert(umask(0022) == 0022 && close(fd) == 0);

    ino_t mnt = ns_id("/proc/self/ns/mnt");
    ino_t time = ns_id(current);
    assert(unshare(CLONE_NEWNS | NEWTIME) == 0);
    assert(ns_id("/proc/self/ns/mnt") != mnt);
    assert(ns_id(current) == time && ns_id(pending) != time);
}

static void *failed_unshare(void *arg) {
    assert(unshare(NEWTIME | CLONE_FILES | CLONE_FS) == -1 && errno == EPERM);
    assert(close(*(int *)arg) == 0);
    umask(0077);
    return NULL;
}

static void check_time(void) {
    ino_t original = ns_id(current);
    assert(ns_id(pending) == original);
    assert(unshare(NEWTIME) == 0);
    ino_t next = ns_id(pending);
    assert(next != original && ns_id(current) == original);
    pthread_t thread;
    assert(pthread_create(&thread, NULL, check_thread, &original) == 0);
    assert(pthread_join(thread, NULL) == 0);
    pid_t pid = fork();
    assert(pid >= 0);
    if (!pid) {
        assert(ns_id(current) == next && ns_id(pending) == next);
        assert(unshare(NEWTIME) == 0);
        char buf[32];
        snprintf(buf, sizeof(buf), "%llu", (unsigned long long)ns_id(pending));
        execl("/probe", "probe", buf, (char *)NULL);
        _exit(1);
    }
    wait_ok(pid);
    assert(ns_id(current) == original && ns_id(pending) == next);
    int fd = open(pending, O_RDONLY);
    assert(fd >= 0 && unshare(NEWTIME) == 0);
    assert(ns_id(pending) != next && ns_id(current) == original);
    assert(setns(fd, NEWTIME) == 0 && close(fd) == 0);
    assert(ns_id(current) == next && ns_id(pending) == next);
    assert(setuid(23456) == 0);
    assert(unshare(NEWTIME) == -1 && errno == EPERM);
    assert(ns_id(current) == next && ns_id(pending) == next);

    fd = dup(STDOUT_FILENO);
    assert(fd >= 0);
    umask(0022);
    assert(pthread_create(&thread, NULL, failed_unshare, &fd) == 0);
    assert(pthread_join(thread, NULL) == 0);
    assert(fcntl(fd, F_GETFD) == -1 && errno == EBADF);
    assert(umask(0022) == 0077);
}

int main(int argc, char **argv) {
    alarm(15);
    if (argc == 2) {
        assert(ns_id(current) == strtoull(argv[1], NULL, 10));
        assert(ns_id(pending) == ns_id(current));
        return 0;
    }
    void (*checks[])(void) = {check_priority, check_ptrace, check_time, check_mixed};
    for (size_t i = 0; i < sizeof(checks) / sizeof(*checks); ++i) {
        pid_t pid = fork();
        assert(pid >= 0);
        if (!pid) {
            alarm(10);
            checks[i]();
            _exit(0);
        }
        wait_ok(pid);
    }
    puts("PROCESS_EDGES_OK");
    return 0;
}
