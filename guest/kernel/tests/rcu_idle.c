// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

static long free_kib(void) {
    FILE *meminfo = fopen("/proc/meminfo", "r");
    assert(meminfo != NULL);
    char line[128];
    long kib = -1;
    while (fgets(line, sizeof(line), meminfo) && sscanf(line, "MemFree: %ld", &kib) != 1) {
    }
    assert(fclose(meminfo) == 0 && kib > 0);
    return kib;
}

static void *check_reclaim(void *unused) {
    (void)unused;
    const long page_size = sysconf(_SC_PAGESIZE);
    assert(page_size > 0);
    enum { KIB = 1024, ALLOC_KIB = 16 * KIB, SLACK_KIB = 2 * KIB };
    for (int round = 0; round < 4; ++round) {
        long before = free_kib();
        volatile char *pages =
            mmap(NULL, ALLOC_KIB * KIB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        assert(pages != MAP_FAILED);
        for (size_t i = 0; i < ALLOC_KIB * KIB; i += page_size)
            pages[i] = 1;
        assert(free_kib() <= before - ALLOC_KIB + SLACK_KIB);
        assert(munmap((void *)pages, ALLOC_KIB * KIB) == 0);

        long after = free_kib();
        for (int i = 0; i < 100 && after < before - SLACK_KIB; ++i) {
            usleep(20000);
            after = free_kib();
        }
        if (after < before - SLACK_KIB)
            fprintf(stderr, "round %d: MemFree before=%ld, after=%ld KiB\n", round, before, after);
        assert(after >= before - SLACK_KIB);
    }
    return NULL;
}

static void check_discard(void) {
    const size_t page = sysconf(_SC_PAGESIZE);
    const size_t length = 16 * 1024 * 1024;
    const long before = free_kib();
    volatile char *pages = mmap(NULL, length, PROT_READ | PROT_WRITE,
                                MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(pages != MAP_FAILED);
    for (size_t off = 0; off < length; off += page)
        pages[off] = 42;
    assert(free_kib() <= before - 14 * 1024);
    // No sleep or yield between small discards and the reclamation check.
    for (size_t off = 0; off < length; off += 16 * page)
        assert(madvise((void *)(pages + off), 16 * page, MADV_DONTNEED) == 0);
    // The balloon can hold one 2 MiB block until the host acknowledges it.
    assert(free_kib() >= before - 4 * 1024);
    for (size_t off = 0; off < length; off += page)
        assert(pages[off] == 0);
    assert(munmap((void *)pages, length) == 0);
}

int main(int argc, char **argv) {
    cpu_set_t affinity;
    assert(sched_getaffinity(0, sizeof(affinity), &affinity) == 0);
    if (argc == 2 && !strcmp(argv[1], "discard")) {
        assert(CPU_COUNT(&affinity) == 1);
        check_discard();
        puts("RCU_DISCARD_OK");
        return 0;
    }
    assert(argc == 1 && CPU_COUNT(&affinity) >= 2);
    int cpu = sched_getcpu();
    assert(cpu >= 0);
    CPU_ZERO(&affinity);
    CPU_SET(cpu, &affinity);
    assert(sched_setaffinity(0, sizeof(affinity), &affinity) == 0);
    pthread_t thread;
    assert(pthread_create(&thread, NULL, check_reclaim, NULL) == 0);
    assert(pthread_join(thread, NULL) == 0);
    puts("RCU_IDLE_OK");
}
