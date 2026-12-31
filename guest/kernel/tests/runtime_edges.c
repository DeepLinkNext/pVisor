// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <linux/futex.h>
#include <sched.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/times.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void wait_ok(pid_t child) {
    int status;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static void clocks(void) {
    struct timespec t;
    for (int i = -8; i < 13; i++) {
        long rc = syscall(SYS_clock_getres, i, &t);
        if (i == -5 || i == -1 || i == 10 || i == 12) {
            assert(rc == -1 && errno == EINVAL);
            continue;
        }
        long tick = (i == 5 || i == 6 || (i < 0 && (i & 3) != 2)) ? 10000000 : 1;
        assert(rc == 0 && t.tv_sec == 0 && t.tv_nsec == tick);
    }
    assert(syscall(SYS_clock_getres, CLOCK_MONOTONIC, NULL) == 0);
    assert(syscall(SYS_clock_getres, CLOCK_MONOTONIC, (void *)1) == -1 && errno == EFAULT);
    struct tms a, b;
    long start = syscall(SYS_times, &a);
    assert(start > 0 && syscall(SYS_times, NULL) >= start);
    usleep(30000);
    assert(syscall(SYS_times, &b) >= start + 2);
    assert(b.tms_utime >= a.tms_utime && b.tms_stime >= a.tms_stime);
    assert(syscall(SYS_times, (void *)1) == -1 && errno == EFAULT);
    assert(syscall(SYS_sched_rr_get_interval, -1, &t) == -1 && errno == EINVAL);
    assert(syscall(SYS_sched_rr_get_interval, 0, NULL) == -1 && errno == EFAULT);
    for (int policy = 0; policy <= SCHED_RR; ++policy) {
        struct sched_param param = {.sched_priority = policy ? 1 : 0};
        assert(syscall(SYS_sched_setscheduler, 0, policy, &param) == 0);
        assert(syscall(SYS_sched_rr_get_interval, getpid(), &t) == 0);
        assert(t.tv_sec == 0 && t.tv_nsec == (policy == SCHED_RR ? 100000000 : 0));
    }
    struct sched_param normal = {0};
    assert(syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &normal) == 0);
}

struct lock {
    struct robust_list link;
    int owner;
};

static void robust(void) {
    struct lock *lock = mmap(NULL, 4096, PROT_READ | PROT_WRITE,
                             MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    assert(lock != MAP_FAILED);
    struct robust_list_head head = {.futex_offset = offsetof(struct lock, owner)};
    head.list.next = &head.list;
    int ready[2], done[2];
    assert(pipe(ready) == 0 && pipe(done) == 0);
    pid_t child = fork();
    assert(child >= 0);
    struct robust_list_head *out;
    size_t size = 0;
    char byte;
    if (!child) {
        assert(syscall(SYS_set_robust_list, &head, sizeof(head)) == 0);
        assert(syscall(SYS_set_robust_list, NULL, 1) == -1 && errno == EINVAL);
        assert(syscall(SYS_get_robust_list, 0, &out, &size) == 0);
        assert(size == sizeof(head) && out == &head);
        lock->owner = syscall(SYS_gettid);
        lock->link.next = &head.list;
        head.list.next = &lock->link;
        assert(write(ready[1], "x", 1) == 1);
        assert(read(done[0], &byte, 1) == 1);
        _exit(0);
    }
    assert(read(ready[0], &byte, 1) == 1);
    assert(syscall(SYS_get_robust_list, child, &out, &size) == 0);
    assert(size == sizeof(head) && out == &head);
    assert(syscall(SYS_get_robust_list, -1, &out, &size) == -1 && errno == ESRCH);
    size = 0;
    assert(syscall(SYS_get_robust_list, 0, NULL, &size) == -1 && errno == EFAULT);
    assert(size == sizeof(head));
    assert(write(done[1], "x", 1) == 1);
    wait_ok(child);
    assert(lock->owner == FUTEX_OWNER_DIED);
    for (int i = 0; i < 2; ++i) {
        close(ready[i]);
        close(done[i]);
    }
    assert(munmap(lock, 4096) == 0);
}

static void signals(void) {
    int sig = SIGRTMIN + 1;
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, sig);
    assert(sigprocmask(SIG_BLOCK, &mask, NULL) == 0);
    siginfo_t in = {.si_code = SI_QUEUE}, out;
    in.si_pid = getpid();
    in.si_uid = getuid();
    struct timespec timeout = {.tv_sec = 1};
    for (int thread = 0; thread < 2; ++thread) {
        for (int i = 0; i < 2; ++i) {
            in.si_value.sival_int = 73 + i;
            long rc = thread ? syscall(SYS_rt_tgsigqueueinfo, getpid(), gettid(), sig, &in)
                             : syscall(SYS_rt_sigqueueinfo, getpid(), sig, &in);
            assert(rc == 0);
        }
        for (int i = 0; i < 2; ++i) {
            assert(sigtimedwait(&mask, &out, &timeout) == sig);
            assert(out.si_code == SI_QUEUE && out.si_pid == getpid());
            assert(out.si_value.sival_int == 73 + i);
        }
    }
    assert(syscall(SYS_rt_sigqueueinfo, getpid(), 0, NULL) == -1 && errno == EFAULT);
    assert(syscall(SYS_rt_sigqueueinfo, getpid(), 257, &in) == -1 && errno == EINVAL);
    assert(syscall(SYS_rt_tgsigqueueinfo, 0, gettid(), 0, &in) == -1 && errno == EINVAL);
    in.si_code = SI_USER;
    assert(syscall(SYS_rt_sigqueueinfo, getppid(), 0, &in) == -1 && errno == EPERM);
}

static void keys(void) {
    char *p = mmap(NULL, 4096, PROT_NONE, MAP_ANONYMOUS | MAP_PRIVATE, -1, 0);
    assert(p != MAP_FAILED);
    assert(syscall(SYS_pkey_alloc, 1, 0) == -1 && errno == EINVAL);
    assert(syscall(SYS_pkey_alloc, 0, 8) == -1 && errno == ENOSPC);
    assert(syscall(SYS_pkey_alloc, 0, 16) == -1 && errno == EINVAL);
    assert(syscall(SYS_pkey_alloc, 0, 0) == -1 && errno == ENOSPC);
    assert(syscall(SYS_pkey_mprotect, p, 4096, PROT_READ | PROT_WRITE, 0) == 0);
    p[0] = 42;
    assert(syscall(SYS_pkey_mprotect, p, 4096, PROT_NONE, 1) == -1 && errno == EINVAL);
    assert(p[0] == 42);
    assert(syscall(SYS_pkey_free, 0) == 0);
    assert(syscall(SYS_pkey_free, 0) == -1 && errno == EINVAL);
    assert(syscall(SYS_pkey_mprotect, p, 4096, PROT_NONE, 0) == -1 && errno == EINVAL);
    assert(syscall(SYS_pkey_mprotect, p, 4096, PROT_READ, -1) == 0);
    assert(munmap(p, 4096) == 0);
}

int main(void) {
    alarm(12);
    clocks();
    robust();
    signals();
    keys();
    puts("RUNTIME_EDGES_OK");
    return 0;
}
