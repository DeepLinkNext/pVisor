// SPDX-License-Identifier: MPL-2.0
// x86-64 only. Run in an idle guest with PVISOR_RNGK_SYSCALL_PROFILE=1.
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static unsigned long count(const char *key)
{
    FILE *f = fopen("/proc/rngk_syscalls", "r");
    assert(f);
    char name[80];
    unsigned long n;
    while (fscanf(f, "%79s %lu", name, &n) == 2) {
        if (!strcmp(name, key)) {
            assert(fclose(f) == 0);
            return n;
        }
    }
    assert(0 && "missing profile row");
}

static long raw(long nr)
{
    unsigned long arg = 0, sentinel = 0x123456789abcdef0UL, before, after, red;
    register unsigned long saved_r8 __asm__("r8") = 0xfedcba9876543210UL;
    __asm__ volatile(
        "mov %%rdx, -128(%%rsp)\n\t"
        "mov $0x7fffffff, %%ecx\n\t"
        "add $1, %%ecx\n\t"
        "pushfq; pop %1\n\t"
        "syscall\n\t"
        "pushfq; pop %2\n\t"
        "mov -128(%%rsp), %3"
        : "+a"(nr), "=&r"(before), "=&r"(after), "=&r"(red), "+D"(arg), "+d"(sentinel),
          "+r"(saved_r8)
        :
        : "rcx", "r11", "cc", "memory");
    assert(before == after && !arg && sentinel == 0x123456789abcdef0UL && red == sentinel);
    assert(saved_r8 == 0xfedcba9876543210UL);
    return nr;
}

static void check_credentials(void)
{
    uid_t uid, euid, suid;
    gid_t gid, egid, sgid;
    assert(getresuid(&uid, &euid, &suid) == 0);
    assert(getresgid(&gid, &egid, &sgid) == 0);
    assert(raw(SYS_getuid) == uid && raw(SYS_geteuid) == euid);
    assert(raw(SYS_getgid) == gid && raw(SYS_getegid) == egid);
}

static void change_credentials(void)
{
    check_credentials();
    assert(syscall(SYS_setresgid, 70001, 70002, -1) == 0);
    assert(syscall(SYS_setresuid, 80001, 80002, -1) == 0);
    check_credentials();
    assert(raw(SYS_getuid) == 80001 && raw(SYS_geteuid) == 80002);
    assert(raw(SYS_getgid) == 70001 && raw(SYS_getegid) == 70002);
}

static int shared_vm_child(void *arg)
{
    long pid = raw(SYS_getpid);
    assert(pid != *(long *)arg && pid == raw(SYS_gettid));
    change_credentials();
    return 0;
}

static void *thread_probe(void *arg)
{
    long pid = *(long *)arg;
    long tid = syscall(SYS_gettid);
    assert(tid != pid);
    change_credentials();
    for (int i = 0; i < 8192; ++i) {
        assert(raw(SYS_getpid) == pid && raw(SYS_gettid) == tid);
        assert(raw(SYS_geteuid) == 80002);
        assert(raw(SYS_time) >= 0);
    }
    return NULL;
}

static void measure(void)
{
    const int iterations = 131072;
    const char *names[] = {"time", "SYS_time", "SYS_getpid", "SYS_gettid",
                           "SYS_getuid", "SYS_geteuid", "SYS_getgid", "SYS_getegid",
                           "SYS_getppid", "pid_tid_mix"};
    const long numbers[] = {-1, SYS_time, SYS_getpid, SYS_gettid,
                            SYS_getuid, SYS_geteuid, SYS_getgid, SYS_getegid,
                            SYS_getppid, SYS_getpid};
    for (size_t i = 0; i < sizeof(numbers) / sizeof(numbers[0]); ++i) {
        struct timespec a, b;
        long sum = 0;
        long expected = i > 1 ? syscall(numbers[i]) : 0;
        assert(clock_gettime(CLOCK_MONOTONIC, &a) == 0);
        if (i == sizeof(numbers) / sizeof(numbers[0]) - 1) {
            assert(expected == syscall(SYS_gettid));
            for (int j = 0; j < iterations; ++j)
                sum += syscall(j & 1 ? SYS_getpid : SYS_gettid);
        } else {
            for (int j = 0; j < iterations; ++j)
                sum += i == 0 ? time(NULL) : syscall(numbers[i], NULL);
        }
        assert(clock_gettime(CLOCK_MONOTONIC, &b) == 0);
        // A VM without an RTC can still be in second zero.
        assert(i > 1 ? sum == expected * iterations : sum >= 0);
        printf("%s %.2f ns\n", names[i],
               ((b.tv_sec - a.tv_sec) * 1e9 + b.tv_nsec - a.tv_nsec) / iterations);
    }
}

static void check_gateway(int enabled)
{
    long pid = syscall(SYS_gettid);
    const char *keys[] = {"REDIRECT_GETPID", "REDIRECT_GETTID", "REDIRECT_GETUID",
                          "REDIRECT_GETEUID", "REDIRECT_GETGID", "REDIRECT_GETEGID",
                          "REDIRECT_TIME"};
    const long numbers[] = {SYS_getpid, SYS_gettid, SYS_getuid, SYS_geteuid,
                            SYS_getgid, SYS_getegid, SYS_time};
    for (size_t i = 0; i < sizeof(numbers) / sizeof(numbers[0]); ++i) {
        unsigned long before = count(keys[i]), hits = count("GATEWAY_HITS");
        for (int j = 0; j < 4096; ++j) {
            long result = raw(numbers[i]);
            assert(numbers[i] == SYS_time ? result >= 0 : result == (i < 2 ? pid : 0));
        }
        unsigned long fast = count("GATEWAY_HITS") - hits;
        assert(count(keys[i]) - before == (enabled ? 4096UL : 0));
        assert(enabled ? (fast > 0 && fast < 4096) : fast == 0);
    }
    unsigned long before = count("GATEWAY_HITS");
    for (int i = 0; i < 4096; ++i)
        assert(raw(i & 1 ? SYS_getpid : SYS_gettid) == pid);
    unsigned long mixed = count("GATEWAY_HITS") - before;
    assert(enabled ? (mixed > 0 && mixed < 4096) : mixed == 0);
    long parent = syscall(SYS_getppid);
    assert(raw(SYS_getpid) == pid);
    assert(raw(SYS_getppid) == parent);
    time_t out = -1;
    assert(raw(SYS_time) >= 0);
    long stamp = syscall(SYS_time, &out);
    assert(stamp >= 0 && stamp == out);
    assert(syscall(SYS_time, (void *)1) == -1 && errno == EFAULT);
    assert(raw(SYS_getpid) == pid);
    assert(syscall((1L << 32) | SYS_getpid) == -1 && errno == ENOSYS);
}

int main(int argc, char **argv)
{
    assert(argc == 2);
    if (!strcmp(argv[1], "gateway") || !strcmp(argv[1], "no-gateway")) {
        check_gateway(!strcmp(argv[1], "gateway"));
        puts("GATEWAY_OK");
        return 0;
    }
    if (!strcmp(argv[1], "bench")) {
        measure();
        return 0;
    }
    int enabled = !strcmp(argv[1], "on");
    if (!strcmp(argv[1], "exec")) {
        unsigned long before = count("REDIRECT_GETPID");
        assert(raw(SYS_getpid) == syscall(SYS_gettid));
        assert(count("REDIRECT_GETPID") == before + 1);
        void *page = (char *)getauxval(AT_SYSINFO_EHDR) - 4096;
        assert(mmap(page, 4096, PROT_READ | PROT_WRITE,
                    MAP_FIXED | MAP_PRIVATE | MAP_ANONYMOUS, -1, 0) == page);
        memset(page, 0xff, 4096);
        assert(raw(SYS_getpid) == syscall(SYS_gettid));
        check_credentials();
        assert(count("REDIRECT_GETPID") == before + 1);
        return 0;
    }
    assert(enabled || !strcmp(argv[1], "off"));
    if (!enabled)
        assert(count("GATEWAY_HITS") == 0);
    long pid = syscall(SYS_gettid);
    assert(pid > 0 && getpid() == pid);
    const char *keys[] = {"REDIRECT_GETTID", "REDIRECT_GETUID", "REDIRECT_GETEUID",
                          "REDIRECT_GETGID", "REDIRECT_GETEGID"};
    unsigned long initial[5];
    for (int i = 0; i < 5; ++i)
        initial[i] = count(keys[i]);
    unsigned long p = count("REDIRECT_GETPID"), t = count("REDIRECT_TIME");
    unsigned long calls = count("SYS_TIME");
    time_t first, last;
    long value = syscall(SYS_time, &first);
    assert(value >= 0 && value == first);
    for (int i = 0; i < 4096; ++i) {
        assert(raw(SYS_getpid) == pid);
        assert(raw(SYS_gettid) == pid);
        assert(raw(SYS_getuid) == 0 && raw(SYS_geteuid) == 0);
        assert(raw(SYS_getgid) == 0 && raw(SYS_getegid) == 0);
        long now = raw(SYS_time);
        assert(now >= first && now <= time(NULL));
    }
    value = syscall(SYS_time, &last);
    assert(value == last && last >= first);
    assert(syscall(SYS_time, (void *)1) == -1 && errno == EFAULT);
    assert(count("SYS_TIME") - calls == 4099);
    assert(count("REDIRECT_GETPID") - p == (enabled ? 4096UL : 0));
    assert(count("REDIRECT_TIME") - t == (enabled ? 4096UL : 0));
    for (int i = 0; i < 5; ++i)
        assert(count(keys[i]) - initial[i] == (enabled ? 4096UL : 0));
    void *base = (void *)getauxval(AT_SYSINFO_EHDR);
    assert(base);
    if (enabled) {
        void *page = (char *)base - 4096;
        assert(mprotect(page, 4096, PROT_READ | PROT_WRITE) == -1 && errno == EACCES);
        assert(mprotect(page, 4096, PROT_READ | PROT_EXEC) == -1 && errno == EACCES);
    }
    assert(sleep(1) == 0);
    long now = raw(SYS_time);
    value = syscall(SYS_time, &last);
    assert(value == last && now >= first + 1 && now <= last);
    pthread_t thread;
    unsigned long thread_hits = count("REDIRECT_GETEUID");
    assert(pthread_create(&thread, NULL, thread_probe, &pid) == 0);
    for (int i = 0; i < 8192; ++i)
        assert(raw(SYS_getpid) == pid);
    assert(pthread_join(thread, NULL) == 0);
    if (enabled)
        assert(count("REDIRECT_GETEUID") >= thread_hits + 8192);
    assert(raw(SYS_geteuid) == 0 && raw(SYS_getegid) == 0);
    static unsigned char stack[65536] __attribute__((aligned(16)));
    pid_t shared = clone(shared_vm_child, stack + sizeof(stack), CLONE_VM | SIGCHLD, &pid);
    int status;
    assert(shared > 0 && waitpid(shared, &status, 0) == shared);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(raw(SYS_getpid) == pid && raw(SYS_getuid) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        long id = raw(SYS_getpid);
        assert(id != pid && id == syscall(SYS_gettid));
        unsigned long redirects = count("REDIRECT_GETPID");
        if (enabled) {
            const volatile uint32_t *page = (const volatile uint32_t *)((char *)base - 4096);
            assert(page[0] == id && page[1] == id);
        }
        assert(mprotect(base, 4096, PROT_READ) == 0);
        assert(raw(SYS_getpid) == id && count("REDIRECT_GETPID") == redirects);
        assert(munmap(base, 4096) == 0);
        assert(raw(SYS_getpid) == id && raw(SYS_time) >= first);
        assert(count("REDIRECT_GETPID") == redirects);
        if (enabled) {
            execl(argv[0], argv[0], "exec", (char *)NULL);
            _exit(1);
        }
        _exit(0);
    }
    assert(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(raw(SYS_getpid) == pid);
    if (enabled) {
        const volatile uint32_t *page = (const volatile uint32_t *)((char *)base - 4096);
        assert(page[0] == pid && page[1] == pid);
        // Exhaust immutable slots in a separate VMAR. Never reuse an offset
        // that may belong to an interrupted user continuation.
        child = fork();
        assert(child >= 0);
        if (!child) {
            for (int i = 0; i < 180; ++i) {
                assert(syscall(SYS_setresgid, -1, 70000 + i, -1) == 0);
                assert(raw(SYS_getegid) == 70000 + i);
            }
            unsigned long before = count("REDIRECT_GETEGID");
            assert(raw(SYS_getegid) == 70179 && count("REDIRECT_GETEGID") == before);
            _exit(0);
        }
        assert(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
        assert(raw(SYS_getegid) == 0);
        assert(munmap((void *)page, 4096) == 0);
        unsigned long before = count("REDIRECT_GETPID");
        assert(raw(SYS_getpid) == pid && count("REDIRECT_GETPID") == before);
        check_credentials();
    }
    puts("VDSO_REDIRECT_OK");
}
