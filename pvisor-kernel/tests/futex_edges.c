// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <linux/futex.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { WAITV = 449, WAKE = 454, WAIT = 455, REQUEUE = 456 };
enum { WORD = 2, PRIVATE = WORD | FUTEX_PRIVATE_FLAG };
struct entry {
    uint64_t value;
    uint32_t *addr;
    uint32_t flags, reserved;
};

struct scenario {
    uint32_t words[3];
    int vector;
};

static struct timespec limit(void) {
    struct timespec t;
    assert(clock_gettime(CLOCK_MONOTONIC, &t) == 0);
    t.tv_sec += 2;
    return t;
}

static void *waiter(void *arg) {
    struct scenario *s = arg;
    struct timespec end = limit();
    if (s->vector) {
        struct entry v[] = {{0, s->words, PRIVATE, 0}, {0, s->words + 1, PRIVATE, 0}};
        assert(syscall(WAITV, v, 2, 0, &end, CLOCK_MONOTONIC) == 1);
    } else {
        assert(syscall(WAIT, s->words, 0, 4, PRIVATE, &end, CLOCK_MONOTONIC) == 0);
    }
    return NULL;
}

static void requeue(int vector) {
    struct scenario s = {.vector = vector};
    uint32_t *source = s.words + vector;
    struct entry pair[] = {{1, source, PRIVATE, 0}, {0, s.words + 2, PRIVATE, 0}};
    pthread_t thread;
    assert(pthread_create(&thread, NULL, waiter, &s) == 0);
    assert(syscall(REQUEUE, pair, 0, 0, 1) == -1 && errno == EAGAIN);
    pair[0].value = 0;
    struct timespec end = limit();
    for (;;) {
        long n = syscall(REQUEUE, pair, 0, 0, 1);
        if (n == 1) break;
        struct timespec now;
        assert(n == 0 && clock_gettime(CLOCK_MONOTONIC, &now) == 0 && now.tv_sec <= end.tv_sec);
        sched_yield();
    }
    assert(syscall(WAKE, source, 4, 1, PRIVATE) == 0);
    assert(syscall(WAKE, s.words + 2, 4, 0, PRIVATE) == 0);
    if (vector) {
        assert(syscall(SYS_futex, s.words + 2, FUTEX_WAKE_PRIVATE, 1, 0, 0, 0) == 1);
    } else {
        assert(syscall(WAKE, s.words + 2, 1, 1, PRIVATE) == 0);
        assert(syscall(WAKE, s.words + 2, 4, 1, PRIVATE) == 1);
    }
    assert(pthread_join(thread, NULL) == 0);
    assert(syscall(WAKE, s.words, 1, 1, PRIVATE) == 0);
}

static void shared(void) {
    uint32_t *p = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    assert(p != MAP_FAILED);
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        struct timespec end = limit();
        assert(syscall(WAIT, p, 0, 1, WORD, &end, CLOCK_MONOTONIC) == 0);
        _exit(0);
    }
    for (int i = 0; ; ++i) {
        long n = syscall(WAKE, p, 1, 1, WORD);
        if (n == 1) break;
        assert(i < 1000 && n == 0);
        usleep(1000);
    }
    int status;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(munmap(p, 4096) == 0);
}

int main(void) {
    alarm(15);
    uint32_t words[2] = {0, 1};
    struct timespec expired = {0};
    struct entry v[] = {{0, words, PRIVATE, 0}, {0, words + 1, PRIVATE, 0}};
    assert(syscall(WAITV, v, 2, 0, NULL, 0) == -1 && errno == EAGAIN);
    assert(syscall(WAKE, words, 1, 1, PRIVATE) == 0);
    assert(syscall(WAITV, v, 129, 0, NULL, 0) == -1 && errno == EINVAL);
    v[1].value = 1;
    assert(syscall(WAITV, v, 2, 0, &expired, CLOCK_REALTIME) == -1 && errno == ETIMEDOUT);
    assert(syscall(WAKE, words + 1, 1, 1, PRIVATE) == 0);
    v[1].reserved = 1;
    assert(syscall(WAITV, v, 2, 0, NULL, 0) == -1 && errno == EINVAL);
    assert(syscall(REQUEUE, v, 0, 1, 1) == -1 && errno == EINVAL);
    assert(syscall(WAKE, words, 1ULL << 32, 1, PRIVATE) == -1 && errno == EINVAL);
    assert(syscall(WAIT, words, 1, 1, PRIVATE, NULL, 99) == -1 && errno == EAGAIN);
    assert(syscall(WAIT, words, 0, 1, PRIVATE, &expired, CLOCK_MONOTONIC) == -1 && errno == ETIMEDOUT);
    assert(syscall(WAIT, words, 0, 1, PRIVATE, &expired, 99) == -1 && errno == EINVAL);
    assert(syscall(SYS_futex, words, FUTEX_CMP_REQUEUE_PRIVATE, 0, 1, words + 1, 1) == -1 && errno == EAGAIN);
    for (int i = 0; i < 8; ++i) requeue(i % 2);
    shared();
    puts("FUTEX_EDGES_OK");
    return 0;
}
