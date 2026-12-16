// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

struct check {
    int ready;
    int cpu;
    cpu_set_t expected;
};

static void *check_child(void *arg) {
    const struct check *c = arg;
    char ready;
    assert(read(c->ready, &ready, 1) == 1 && ready == '!');
    cpu_set_t actual;
    CPU_ZERO(&actual);
    assert(sched_getaffinity(0, sizeof(actual), &actual) == 0);
    assert(CPU_EQUAL(&actual, &c->expected));
    assert(sched_getcpu() == c->cpu);
    return NULL;
}

static void check_inheritance(int thread, int cpu, const cpu_set_t *original) {
    int pipefd[2];
    assert(pipe(pipefd) == 0);
    struct check c = {.ready = pipefd[0], .cpu = cpu};
    CPU_ZERO(&c.expected);
    CPU_SET(cpu, &c.expected);
    assert(sched_setaffinity(0, sizeof(c.expected), &c.expected) == 0);
    assert(sched_getcpu() == cpu);

    pthread_t tid;
    pid_t pid = -1;
    if (thread) {
        assert(pthread_create(&tid, NULL, check_child, &c) == 0);
    } else {
        pid = fork();
        assert(pid >= 0);
        if (pid == 0) {
            check_child(&c);
            _exit(0);
        }
    }

    assert(sched_setaffinity(0, sizeof(*original), original) == 0);
    assert(write(pipefd[1], "!", 1) == 1);
    if (thread) {
        assert(pthread_join(tid, NULL) == 0);
    } else {
        int status;
        assert(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    }
    assert(close(pipefd[0]) == 0 && close(pipefd[1]) == 0);
}

struct remote {
    atomic_int tid;
    atomic_int request;
    atomic_int observed;
    atomic_int round, completed;
    int own, peer;
    int gate;
};

static void bind_round(struct remote *r, int round) {
    cpu_set_t mask;
    CPU_ZERO(&mask);
    CPU_SET(round % 2 ? r->peer : r->own, &mask);
    assert(sched_setaffinity(atomic_load(&r->tid), sizeof(mask), &mask) == 0);
}

static void *concurrent_setter(void *arg) {
    struct remote *r = arg;
    for (int round = 1; round <= 32; round++) {
        while (atomic_load(&r->round) < round)
            sched_yield();
        bind_round(r, round);
        atomic_store(&r->completed, round);
    }
    return NULL;
}

static void *worker(void *arg) {
    struct remote *r = arg;
    atomic_store(&r->tid, syscall(SYS_gettid));
    char token;
    assert(read(r->gate, &token, 1) == 1);
    for (;;) {
        int request = atomic_load(&r->request);
        if (request < 0)
            return NULL;
        if (request > 0 && atomic_load(&r->observed) != request) {
            assert(sched_getcpu() + 1 == request);
            atomic_store(&r->observed, request);
        }
    }
}

struct balance {
    int gate;
    atomic_int tid, cpu;
};

static void *report_wake_cpu(void *arg) {
    struct balance *b = arg;
    atomic_store(&b->tid, syscall(SYS_gettid));
    char token;
    while (read(b->gate, &token, 1) == 1)
        atomic_store(&b->cpu, sched_getcpu());
    return NULL;
}

// Start both threads on one CPU. Once the peer blocks, allow either CPU
// and keep the original busy until the peer reports where it woke.
static void check_balance(int own, int peer) {
    int gate[2];
    assert(pipe(gate) == 0);
    struct balance b = {.gate = gate[0], .cpu = -1};
    pthread_t thread;
    assert(pthread_create(&thread, NULL, report_wake_cpu, &b) == 0);
    while (!atomic_load(&b.tid))
        assert(sched_yield() == 0);
    cpu_set_t allowed;
    CPU_ZERO(&allowed);
    CPU_SET(own, &allowed);
    CPU_SET(peer, &allowed);
    assert(sched_setaffinity(atomic_load(&b.tid), sizeof(allowed), &allowed) == 0);
    for (int i = 0; i < 32; ++i) {
        atomic_store(&b.cpu, -1);
        assert(write(gate[1], "!", 1) == 1);
        while (atomic_load(&b.cpu) < 0) {}
        if (atomic_load(&b.cpu) == peer)
            break;
    }
    assert(atomic_load(&b.cpu) == peer);
    assert(close(gate[1]) == 0);
    assert(pthread_join(thread, NULL) == 0 && close(gate[0]) == 0);
}

static void check_remote(int own, int peer) {
    cpu_set_t mask;
    CPU_ZERO(&mask);
    CPU_SET(own, &mask);
    assert(sched_setaffinity(0, sizeof(mask), &mask) == 0);
    int gate[2];
    assert(pipe(gate) == 0);
    struct remote r = {.gate = gate[0], .own = own, .peer = peer};
    pthread_t thread, setter;
    assert(pthread_create(&thread, NULL, worker, &r) == 0);
    while (!atomic_load(&r.tid))
        assert(sched_yield() == 0);
    assert(pthread_create(&setter, NULL, concurrent_setter, &r) == 0);
    for (int round = 1; round <= 32; ++round) {
        int cpu = round % 2 ? peer : own;
        atomic_store(&r.round, round);
        bind_round(&r, round);
        while (atomic_load(&r.completed) != round)
            sched_yield();
        atomic_store(&r.request, cpu + 1);
        if (round == 1)
            assert(write(gate[1], "!", 1) == 1);
        while (atomic_load(&r.observed) != cpu + 1)
            assert(sched_yield() == 0);
    }
    atomic_store(&r.request, -1);
    assert(pthread_join(setter, NULL) == 0);
    assert(pthread_join(thread, NULL) == 0);
    assert(close(gate[0]) == 0 && close(gate[1]) == 0);
    CPU_ZERO(&mask);
    assert(sched_setaffinity(0, sizeof(mask), &mask) == -1 && errno == EINVAL);
    assert(sched_getcpu() == own);
}

int main(void) {
    alarm(15);
    cpu_set_t original;
    CPU_ZERO(&original);
    assert(sched_getaffinity(0, sizeof(original), &original) == 0);
    int current = sched_getcpu();
    assert(current >= 0 && CPU_ISSET(current, &original));
    int peer = 0;
    while (peer < CPU_SETSIZE && (peer == current || !CPU_ISSET(peer, &original)))
        ++peer;
    assert(peer < CPU_SETSIZE);
    check_inheritance(0, peer, &original);
    check_inheritance(1, peer, &original);
    check_remote(current, peer);
    check_balance(current, peer);
    assert(sched_setaffinity(0, sizeof(original), &original) == 0);
    puts("AFFINITY_INHERITANCE_OK");
}
