// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <linux/futex.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int words[4];
static atomic_int entering;

static atomic_int token;

static void *yield_peer(void *unused) {
    (void)unused;
    for (int i = 1; i <= 128; i++) {
        while (atomic_load(&token) != 2 * i - 1)
            assert(sched_yield() == 0);
        atomic_store(&token, 2 * i);
        assert(sched_yield() == 0);
    }
    return NULL;
}

static void check_voluntary_yield(void) {
    cpu_set_t saved, one;
    assert(sched_getaffinity(0, sizeof(saved), &saved) == 0);
    CPU_ZERO(&one);
    int cpu = sched_getcpu();
    assert(cpu >= 0 && cpu < CPU_SETSIZE);
    CPU_SET(cpu, &one);
    assert(sched_setaffinity(0, sizeof(one), &one) == 0);
    pthread_t peer;
    assert(pthread_create(&peer, NULL, yield_peer, NULL) == 0);
    unsigned calls = 0;
    for (int i = 1; i <= 128; i++) {
        atomic_store(&token, 2 * i - 1);
        while (atomic_load(&token) != 2 * i) {
            assert(sched_yield() == 0);
            if (i > 1)
                ++calls;
        }
    }
    assert(pthread_join(peer, NULL) == 0);
    // Bound work rather than wall time: a guest may be descheduled by its host.
    assert(calls < 128 * 16);
    assert(sched_setaffinity(0, sizeof(saved), &saved) == 0);
}

static long futex(int *addr, int op, int val, long arg, int *other, unsigned bits) {
    return syscall(SYS_futex, addr, op | FUTEX_PRIVATE_FLAG, val, arg, other, bits);
}

static void *wait_bit(void *arg) {
    struct timespec until;
    assert(clock_gettime(CLOCK_MONOTONIC, &until) == 0);
    until.tv_nsec += *(int *)arg * 1000000L;
    until.tv_sec += until.tv_nsec / 1000000000L;
    until.tv_nsec %= 1000000000L;
    atomic_store(&entering, 1);
    long ret = futex(words, FUTEX_WAIT_BITSET, 0, (long)&until, NULL, 1);
    return (void *)(intptr_t)(ret == 0 ? 0 : errno);
}

static void interrupt_wait(int sig) {
    (void)sig;
}

static pthread_t move_waiter(int *ms) {
    pthread_t waiter;
    atomic_store(&entering, 0);
    assert(pthread_create(&waiter, NULL, wait_bit, ms) == 0);
    while (!atomic_load(&entering))
        sched_yield();
    // Avoid racing Linux's initial wait setup, which can retry at the original
    // address on a spurious wake. Require an actual wake-free move below.
    long moved;
    do {
        assert(nanosleep(&(struct timespec){.tv_nsec = 1000000}, NULL) == 0);
        moved = futex(words, FUTEX_REQUEUE, 0, 1, words + 1, 0);
        assert(moved >= 0);
    } while (!moved);
    assert(moved == 1);
    return waiter;
}

static void check_requeue(int expected) {
    int ms = expected == ETIMEDOUT ? 250 : 2000;
    pthread_t waiter = move_waiter(&ms);
    assert(futex(words + 1, FUTEX_REQUEUE, 0, 0, words + 2, 0) == 0);
    assert(futex(words + 1, FUTEX_REQUEUE, 0, 1, words + 2, 0) == 1);
    assert(futex(words + 2, FUTEX_WAKE_BITSET, 1, 0, NULL, 2) == 0);
    if (!expected)
        assert(futex(words + 2, FUTEX_WAKE_BITSET, 1, 0, NULL, 1) == 1);
    if (expected == EINTR)
        assert(pthread_kill(waiter, SIGUSR1) == 0);
    void *result;
    assert(pthread_join(waiter, &result) == 0);
    assert((intptr_t)result == expected);
    for (int i = 0; i < 3; i++)
        assert(futex(words + i, FUTEX_WAKE, 1, 0, NULL, 0) == 0);
}

static void check_wake_op(void) {
    int ms = 2000;
    pthread_t waiter = move_waiter(&ms);
    unsigned cmp = FUTEX_OP(FUTEX_OP_ADD, 0, FUTEX_OP_CMP_LT, -3);
    assert(futex(words + 3, FUTEX_WAKE_OP, 1, 1, words + 1, cmp) == 0);
    words[1] = -2;
    unsigned op = FUTEX_OP(FUTEX_OP_ADD, -1, FUTEX_OP_CMP_LT, 0);
    assert(futex(words + 3, FUTEX_WAKE_OP, 1, 1, words + 1, op) == 1);
    assert(words[1] == -3);
    void *result;
    assert(pthread_join(waiter, &result) == 0 && !result);
    words[1] = 0;
}

static void check_mixed(void) {
    int ms = 2000;
    pthread_t a = move_waiter(&ms);
    pthread_t b = move_waiter(&ms);
    assert(futex(words + 1, FUTEX_REQUEUE, 1, 1, words + 2, 0) == 2);
    assert(futex(words + 2, FUTEX_WAKE, 1, 0, NULL, 0) == 1);
    void *result;
    assert(pthread_join(a, &result) == 0 && !result);
    assert(pthread_join(b, &result) == 0 && !result);
}

// Reuse one thread across claims, address changes, rejected waits and cancellation.
static void *repeat_wait(void *unused) {
    (void)unused;
    for (int i = 0; i < 128; ++i) {
        int *addr = words + (i & 1);
        assert(futex(addr, FUTEX_WAIT_BITSET, 0, 0, NULL, 1) == 0);
        if (i % 16 == 15) {
            struct timespec zero = {0};
            assert(futex(addr, FUTEX_WAIT, 0, (long)&zero, NULL, 0) == -1);
            assert(errno == ETIMEDOUT);
            assert(futex(addr, FUTEX_WAIT, 1, 0, NULL, 0) == -1 && errno == EAGAIN);
        }
    }
    assert(futex(words, FUTEX_WAIT, 0, 0, NULL, 0) == -1 && errno == EINTR);
    assert(futex(words + 1, FUTEX_WAIT, 0, 0, NULL, 0) == 0);
    return NULL;
}

static void check_repeat_wait(void) {
    pthread_t waiter;
    assert(pthread_create(&waiter, NULL, repeat_wait, NULL) == 0);
    for (int i = 0; i < 130; ++i) {
        long moved;
        do {
            moved = futex(words + (i & 1), FUTEX_REQUEUE, 0, 1, words + 2, 0);
            assert(moved >= 0);
            if (!moved)
                sched_yield();
        } while (!moved);
        assert(moved == 1);
        if (i == 128) {
            assert(pthread_kill(waiter, SIGUSR1) == 0);
        } else {
            if (i < 128)
                assert(futex(words + 2, FUTEX_WAKE_BITSET, 1, 0, NULL, 2) == 0);
            assert(futex(words + 2, FUTEX_WAKE, 1, 0, NULL, 0) == 1);
        }
    }
    assert(pthread_join(waiter, NULL) == 0);
    assert(futex(words + 2, FUTEX_WAKE, 1, 0, NULL, 0) == 0);
}

struct scheduling {
    uint32_t size, policy;
    uint64_t flags;
    int32_t nice;
    uint32_t priority;
    uint64_t runtime, deadline, period;
};

static void check_nice(int expected) {
    struct scheduling attr = {0};
    assert(syscall(SYS_getpriority, PRIO_PROCESS, 0) == 20 - expected);
    assert(syscall(SYS_sched_getattr, 0, &attr, sizeof(attr), 0) == 0);
    assert(attr.nice == expected && attr.policy == SCHED_OTHER);
    assert(syscall(SYS_sched_getscheduler, 0) == SCHED_OTHER);
}

static void *check_thread(void *arg) {
    check_nice(*(int *)arg);
    assert(setpriority(PRIO_PROCESS, syscall(SYS_gettid), 19) == 0);
    check_nice(19);
    return NULL;
}

static void check_priority(void) {
    int nice = 18;
    assert(setpriority(PRIO_PROCESS, 0, nice) == 0);
    check_nice(nice);
    pthread_t thread;
    assert(pthread_create(&thread, NULL, check_thread, &nice) == 0);
    assert(pthread_join(thread, NULL) == 0);
    check_nice(nice);
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        check_nice(nice);
        struct scheduling attr = {.size = sizeof(attr), .policy = SCHED_OTHER, .nice = 19};
        assert(syscall(SYS_sched_setattr, 0, &attr, 0) == 0);
        check_nice(19);
        struct sched_param param = {0};
        assert(syscall(SYS_sched_setscheduler, 0, SCHED_IDLE, &param) == 0);
        assert(syscall(SYS_sched_getscheduler, 0) == SCHED_IDLE);
        assert(syscall(SYS_getpriority, PRIO_PROCESS, 0) == 1);
        _exit(0);
    }
    int status;
    assert(waitpid(child, &status, 0) == child && status == 0);
    check_nice(nice);
}

int main(void) {
    alarm(12);
    struct sigaction action = {.sa_handler = interrupt_wait};
    assert(sigaction(SIGUSR1, &action, NULL) == 0);
    assert(futex(words, FUTEX_REQUEUE, -1, 0, words + 1, 0) == -1 && errno == EINVAL);
    assert(futex(words, FUTEX_REQUEUE, 0, -1, words + 1, 0) == -1 && errno == EINVAL);
    check_requeue(0);
    check_requeue(ETIMEDOUT);
    check_requeue(EINTR);
    check_mixed();
    check_wake_op();
    check_repeat_wait();
    check_voluntary_yield();
    check_priority();
    puts("SYNC_PRIORITY_OK");
}
