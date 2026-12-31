// SPDX-License-Identifier: MPL-2.0
// Run in an otherwise idle native guest; counts cover the entire VM.
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

enum { SAMPLES = 4096 };

static unsigned long count(const char *name)
{
    FILE *file = fopen("/proc/rngk_syscalls", "r");
    assert(file);
    char key[80];
    unsigned long value;
    while (fscanf(file, "%79s %lu", key, &value) == 2) {
        if (strcmp(key, name) == 0) {
            assert(fclose(file) == 0);
            return value;
        }
    }
    assert(0 && "missing syscall counter");
}

static long long nanos(struct timespec time)
{
    assert(time.tv_nsec >= 0 && time.tv_nsec < 1000000000);
    return time.tv_sec * 1000000000LL + time.tv_nsec;
}

static void check_clock(clockid_t id, const char *name)
{
    struct timespec first, last, t;
    assert(syscall(SYS_clock_gettime, id, &first) == 0);
    unsigned long before = count("SYS_CLOCK_GETTIME");
    for (int i = 0; i < SAMPLES; ++i)
        assert(clock_gettime(id, &t) == 0);
    unsigned long calls = count("SYS_CLOCK_GETTIME") - before;
    assert(syscall(SYS_clock_gettime, id, &last) == 0);
    printf("%s calls=%d syscalls=%lu\n", name, SAMPLES, calls);
    assert(fflush(stdout) == 0);
    assert(nanos(first) <= nanos(t) && nanos(t) <= nanos(last));
    if (id == CLOCK_THREAD_CPUTIME_ID)
        assert(calls == SAMPLES);
    else
        assert(calls == 0);
}

int main(int argc, char **argv)
{
    if (argc == 2 && !strcmp(argv[1], "off")) {
        assert(access("/proc/rngk_syscalls", F_OK) == -1 && errno == ENOENT);
        puts("PROFILE_OFF_OK");
        return 0;
    }
    unsigned long before = count("SYS_GETPID");
    for (int i = 0; i < SAMPLES; ++i)
        assert(syscall(SYS_getpid) > 0);
    assert(count("SYS_GETPID") - before == SAMPLES);
    check_clock(CLOCK_REALTIME, "realtime");
    check_clock(CLOCK_MONOTONIC, "monotonic");
    check_clock(CLOCK_BOOTTIME, "boottime");
    check_clock(CLOCK_THREAD_CPUTIME_ID, "thread_cpu");
    check_clock(CLOCK_MONOTONIC_RAW, "raw");
    puts("SYSCALL_PROFILE_OK");
}
