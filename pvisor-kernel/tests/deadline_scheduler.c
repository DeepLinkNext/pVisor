// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <inttypes.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static uint64_t now_ns(clockid_t clock) {
    struct timespec ts;
    assert(clock_gettime(clock, &ts) == 0);
    return (uint64_t)ts.tv_sec * 1000000000 + (uint64_t)ts.tv_nsec;
}

static atomic_uint turn;

// No blocking call or explicit yield while both threads are runnable.
static void contend(unsigned id) {
    uint64_t end = now_ns(CLOCK_MONOTONIC) + 2000000000;
    for (unsigned i = 0; i < 6; i++) {
        unsigned spins = 0;
        while (atomic_load_explicit(&turn, memory_order_acquire) != id) {
            if (++spins % 4096 == 0)
                assert(now_ns(CLOCK_MONOTONIC) < end);
        }
        atomic_store_explicit(&turn, 1 - id, memory_order_release);
    }
}

struct contender {
    int policy;
    struct sched_param param;
    sem_t ready;
    sem_t start;
};

static void *peer(void *arg) {
    struct contender *c = arg;
    assert(syscall(SYS_sched_setscheduler, 0, c->policy, &c->param) == 0);
    assert(sem_post(&c->ready) == 0);
    assert(sem_wait(&c->start) == 0);
    contend(1);
    return NULL;
}

static void check_contention(int policy, int priority) {
    struct contender c = {.policy = policy, .param = {.sched_priority = priority}};
    assert(sem_init(&c.ready, 0, 0) == 0 && sem_init(&c.start, 0, 0) == 0);
    atomic_store_explicit(&turn, 0, memory_order_relaxed);
    pthread_t thread;
    assert(pthread_create(&thread, NULL, peer, &c) == 0);
    assert(sem_wait(&c.ready) == 0);
    assert(syscall(SYS_sched_setscheduler, 0, policy, &c.param) == 0);
    assert(sem_post(&c.start) == 0);
    contend(0);
    assert(pthread_join(thread, NULL) == 0);
    const struct sched_param normal = {0};
    assert(syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &normal) == 0);
    assert(sem_destroy(&c.ready) == 0 && sem_destroy(&c.start) == 0);
}

static void check_priority(int expected) {
    struct sched_param param = {0};
    struct {
        uint32_t size, policy;
        uint64_t flags;
        int32_t nice;
        uint32_t priority;
        uint64_t runtime, deadline, period;
    } attr = {0};
    assert(syscall(SYS_sched_getparam, 0, &param) == 0);
    assert(syscall(SYS_sched_getattr, 0, &attr, sizeof(attr), 0) == 0);
    assert(param.sched_priority == expected && attr.priority == (uint32_t)expected);
}

static void *check_inherited(void *arg) {
    int policy = *(int *)arg;
    assert(syscall(SYS_sched_getscheduler, 0) == policy);
    check_priority(policy == SCHED_OTHER ? 0 : 42);
    return NULL;
}

static void check_inheritance(int policy, int reset) {
    // Keep the caller's policy unchanged, including sticky RESET_ON_FORK.
    pid_t parent = fork();
    assert(parent >= 0);
    if (!parent) {
        struct sched_param p = {.sched_priority = 42};
        assert(syscall(SYS_sched_setscheduler, 0, policy | reset, &p) == 0);
        int expected = reset ? SCHED_OTHER : policy;
        pthread_t thread;
        assert(pthread_create(&thread, NULL, check_inherited, &expected) == 0);
        assert(pthread_join(thread, NULL) == 0);
        pid_t child = fork();
        assert(child >= 0);
        if (!child) {
            check_inherited(&expected);
            _exit(0);
        }
        int status;
        assert(waitpid(child, &status, 0) == child && status == 0);
        assert(syscall(SYS_sched_getscheduler, 0) == (policy | reset));
        _exit(0);
    }
    int status;
    assert(waitpid(parent, &status, 0) == parent && status == 0);
}

static void check_priority_abi(int policy) {
    check_inheritance(policy, 0);
    check_inheritance(policy, SCHED_RESET_ON_FORK);
    struct sched_param p = {.sched_priority = 90};
    assert(syscall(SYS_sched_setscheduler, 0, policy, &p) == 0);
    check_priority(90);
    const int priorities[] = {1, 10, 49, 50, 51, 90, 99};
    for (size_t i = 0; i < sizeof(priorities) / sizeof(priorities[0]); i++) {
        p.sched_priority = priorities[i];
        assert(syscall(SYS_sched_setparam, 0, &p) == 0);
        check_priority(priorities[i]);
    }
    const int invalid[] = {-1, 0, 100};
    for (size_t i = 0; i < sizeof(invalid) / sizeof(invalid[0]); i++) {
        p.sched_priority = invalid[i];
        assert(syscall(SYS_sched_setparam, 0, &p) == -1 && errno == EINVAL);
        check_priority(99);
    }
    p.sched_priority = 0;
    assert(syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &p) == 0);
    check_priority(0);
}

struct ordered_peer {
    int priority;
    int tid;
    sem_t ready, start;
    atomic_int ran;
};

static void *run_once(void *arg) {
    struct ordered_peer *p = arg;
    p->tid = syscall(SYS_gettid);
    struct sched_param param = {.sched_priority = p->priority};
    assert(syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &param) == 0);
    assert(sem_post(&p->ready) == 0);
    assert(sem_wait(&p->start) == 0);
    atomic_store(&p->ran, 1);
    return NULL;
}

// Single vCPU: an equal-priority peer may run on yield, a lower one may not.
static void check_rt_order(int policy) {
    struct ordered_peer peers[] = {{.priority = 10}, {.priority = 60}, {.priority = 90}};
    pthread_t threads[3];
    for (int i = 0; i < 3; i++) {
        assert(sem_init(&peers[i].ready, 0, 0) == 0);
        assert(sem_init(&peers[i].start, 0, 0) == 0);
        assert(pthread_create(&threads[i], NULL, run_once, &peers[i]) == 0);
        assert(sem_wait(&peers[i].ready) == 0);
    }
    struct sched_param p = {.sched_priority = 60};
    assert(syscall(SYS_sched_setscheduler, 0, policy, &p) == 0);
    assert(sem_post(&peers[0].start) == 0);
    assert(sem_post(&peers[1].start) == 0);
    assert(sem_post(&peers[2].start) == 0);
    assert(atomic_load(&peers[2].ran));
    assert(!atomic_load(&peers[0].ran));
    if (policy == SCHED_FIFO)
        assert(!atomic_load(&peers[1].ran));
    assert(sched_yield() == 0);
    assert(atomic_load(&peers[1].ran));
    uint64_t end = now_ns(CLOCK_MONOTONIC) + 40000000;
    while (now_ns(CLOCK_MONOTONIC) < end)
        assert(!atomic_load(&peers[0].ran));
    p.sched_priority = 0;
    assert(syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &p) == 0);
    for (int i = 0; i < 3; i++) {
        assert(pthread_join(threads[i], NULL) == 0 && atomic_load(&peers[i].ran));
        assert(sem_destroy(&peers[i].ready) == 0 && sem_destroy(&peers[i].start) == 0);
    }
}

// The caller holds the only vCPU at FIFO 60 until the queued peer outranks it.
static void check_requeue(void) {
    struct ordered_peer peer = {.priority = 10};
    assert(sem_init(&peer.ready, 0, 0) == 0 && sem_init(&peer.start, 0, 0) == 0);
    pthread_t thread;
    assert(pthread_create(&thread, NULL, run_once, &peer) == 0);
    assert(sem_wait(&peer.ready) == 0);
    struct sched_param p = {.sched_priority = 60};
    assert(syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &p) == 0);
    assert(sem_post(&peer.start) == 0);
    p.sched_priority = 0;
    assert(syscall(SYS_sched_setscheduler, peer.tid, SCHED_OTHER, &p) == 0);
    p.sched_priority = 20;
    assert(syscall(SYS_sched_setscheduler, peer.tid, SCHED_RR, &p) == 0);
    assert(!atomic_load(&peer.ran));
    p.sched_priority = 90;
    assert(syscall(SYS_sched_setparam, peer.tid, &p) == 0);
    assert(atomic_load(&peer.ran));
    p.sched_priority = 0;
    assert(syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &p) == 0);
    assert(pthread_join(thread, NULL) == 0);
    assert(sem_destroy(&peer.ready) == 0 && sem_destroy(&peer.start) == 0);
}

static volatile sig_atomic_t fired;

static void on_alarm(int sig) {
    fired = sig;
}

static uint64_t check_timer(int which, int sig) {
    assert(signal(sig, on_alarm) != SIG_ERR);
    sigset_t mask;
    assert(sigemptyset(&mask) == 0 && sigaddset(&mask, sig) == 0);
    if (which == ITIMER_REAL)
        assert(sigprocmask(SIG_BLOCK, &mask, NULL) == 0);
    const struct itimerval alarm = {.it_value = {.tv_usec = 30000}};
    fired = 0;
    uint64_t start = now_ns(CLOCK_MONOTONIC);
    assert(setitimer(which, &alarm, NULL) == 0);
    if (which == ITIMER_REAL) {
        sigset_t empty;
        assert(sigemptyset(&empty) == 0);
        while (fired == 0)
            sigsuspend(&empty);
        assert(sigprocmask(SIG_UNBLOCK, &mask, NULL) == 0);
    } else {
        while (fired == 0)
            assert(now_ns(CLOCK_MONOTONIC) - start < 1000000000);
    }
    assert(fired == sig);
    return now_ns(CLOCK_MONOTONIC) - start;
}

int main(void) {
    check_priority_abi(SCHED_FIFO);
    check_priority_abi(SCHED_RR);
    check_rt_order(SCHED_FIFO);
    check_rt_order(SCHED_RR);
    check_requeue();
    check_contention(SCHED_OTHER, 0);
    check_contention(SCHED_RR, 1);
    // Let the workqueue drain before asking an idle pool to deliver the alarm.
    assert(nanosleep(&(struct timespec){.tv_nsec = 250000000}, NULL) == 0);
    uint64_t real_alarm = check_timer(ITIMER_REAL, SIGALRM);
    uint64_t virtual_alarm = check_timer(ITIMER_VIRTUAL, SIGVTALRM);
    printf("DEADLINE_SCHEDULER_OK real_alarm_ns=%" PRIu64
           " virtual_alarm_ns=%" PRIu64 "\n",
           real_alarm, virtual_alarm);
}
