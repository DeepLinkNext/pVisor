// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

struct writer {
    volatile uint64_t *word;
    atomic_bool ready;
    atomic_bool stop;
    uint64_t last;
};

static void *write_private_page(void *arg) {
    struct writer *writer = arg;
    uint64_t value = 1;
    *writer->word = value;
    atomic_store(&writer->ready, true);
    while (!atomic_load(&writer->stop))
        *writer->word = ++value;
    writer->last = value;
    return NULL;
}

static void pin_to(int cpu) {
    cpu_set_t set;
    CPU_ZERO(&set);
    CPU_SET(cpu, &set);
    assert(sched_setaffinity(0, sizeof(set), &set) == 0);
}

enum { DISCARD_PAGES = 96 };

struct discard_reader {
    volatile unsigned char *base;
    size_t stride;
    int cpu;
    atomic_bool ready, discarded;
};

static void *read_discarded(void *arg) {
    struct discard_reader *r = arg;
    pin_to(r->cpu);
    for (size_t i = 0; i < DISCARD_PAGES; i++)
        assert(r->base[i * r->stride] == i + 1);
    atomic_store(&r->ready, true);
    while (!atomic_load(&r->discarded))
        sched_yield();
    for (size_t i = 0; i < DISCARD_PAGES; i++)
        assert(r->base[i * r->stride] == 0);
    return NULL;
}

static void check_discard(int cpu, int *peers, size_t stride) {
    size_t len = DISCARD_PAGES * stride;
    unsigned char *base = mmap(NULL, len, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(base != MAP_FAILED);
    for (size_t i = 0; i < DISCARD_PAGES; i++) {
        base[i * stride] = i + 1;
        if (i % 2)
            assert(mprotect(base + i * stride, stride, PROT_READ) == 0);
    }
    struct discard_reader readers[2] = {0};
    pthread_t threads[2];
    for (int i = 0; i < 2; i++) {
        readers[i].base = base;
        readers[i].stride = stride;
        readers[i].cpu = peers[i];
        assert(pthread_create(&threads[i], NULL, read_discarded, &readers[i]) == 0);
    }
    pin_to(cpu);
    while (!atomic_load(&readers[0].ready) || !atomic_load(&readers[1].ready))
        sched_yield();
    assert(madvise(base, len, MADV_DONTNEED) == 0);
    for (int i = 0; i < 2; i++) {
        atomic_store(&readers[i].discarded, true);
        assert(pthread_join(threads[i], NULL) == 0);
    }
    base[0] = base[len - 2 * stride] = 17;
    assert(munmap(base + 3 * stride, stride) == 0);
    assert(madvise(base, len, MADV_DONTNEED) == -1 && errno == ENOMEM);
    assert(base[0] == 0 && base[len - 2 * stride] == 0);
    assert(munmap(base, len) == 0);
}

static void check_fork(int own_cpu, int first_peer, int second_peer, volatile uint64_t *page) {
    struct writer writers[] = {{.word = page}, {.word = page + 8}};
    pthread_t threads[2];
    pin_to(first_peer);
    assert(pthread_create(&threads[0], NULL, write_private_page, &writers[0]) == 0);
    pin_to(second_peer);
    assert(pthread_create(&threads[1], NULL, write_private_page, &writers[1]) == 0);
    pin_to(own_cpu);
    while (!atomic_load(&writers[0].ready) || !atomic_load(&writers[1].ready))
        sched_yield();

    int ready[2], resume[2];
    assert(pipe(ready) == 0 && pipe(resume) == 0);
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        uint64_t original[] = {page[0], page[8]};
        char token;
        if (write(ready[1], "!", 1) != 1 || read(resume[0], &token, 1) != 1)
            _exit(1);
        if (page[0] != original[0] || page[8] != original[1])
            _exit(2);
        page[0] = 0;
        _exit(0);
    }

    char token;
    assert(read(ready[0], &token, 1) == 1);
    for (int i = 0; i < 2; ++i)
        atomic_store(&writers[i].stop, true);
    for (int i = 0; i < 2; ++i) {
        assert(pthread_join(threads[i], NULL) == 0);
        assert(*writers[i].word == writers[i].last);
        *writers[i].word = UINT64_MAX;
    }
    assert(write(resume[1], "!", 1) == 1);
    int status;
    assert(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(page[0] == UINT64_MAX && page[8] == UINT64_MAX);
    assert(close(ready[0]) == 0 && close(ready[1]) == 0);
    assert(close(resume[0]) == 0 && close(resume[1]) == 0);
}

int main(void) {
    alarm(30);
    cpu_set_t available;
    assert(sched_getaffinity(0, sizeof(available), &available) == 0);
    int cpu = sched_getcpu(), peers[2], count = 0;
    assert(cpu >= 0);
    for (int i = 0; i < CPU_SETSIZE && count < 2; ++i)
        if (i != cpu && CPU_ISSET(i, &available))
            peers[count++] = i;
    assert(count == 2);
    size_t size = (size_t)sysconf(_SC_PAGESIZE);
    check_discard(cpu, peers, size);
    volatile uint64_t *page =
        mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(page != MAP_FAILED);
    for (int i = 0; i < 8; ++i)
        check_fork(cpu, peers[0], peers[1], page);
    assert(munmap((void *)page, size) == 0);
    puts("FORK_COW_OK");
}
