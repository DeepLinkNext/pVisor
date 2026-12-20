// SPDX-License-Identifier: MPL-2.0

#undef NDEBUG
#include <assert.h>
#include <inttypes.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

static const uint64_t MS = 1000000;

static uint64_t now(clockid_t clock) {
    struct timespec ts;
    assert(clock_gettime(clock, &ts) == 0);
    return (uint64_t)ts.tv_sec * 1000000000 + (uint64_t)ts.tv_nsec;
}

static uint64_t timeval_ns(struct timeval tv) {
    return (uint64_t)tv.tv_sec * 1000000000 + (uint64_t)tv.tv_usec * 1000;
}

static volatile sig_atomic_t received;
static void handle_signal(int signo) {
    received = signo;
}

static void burn_until_signal(int signo, int syscall_mix) {
    uint64_t end = now(CLOCK_MONOTONIC) + 5000 * MS;
    volatile uint32_t x = 1;
    long pid = getpid();
    while (!received) {
        if (syscall_mix) {
            for (int i = 0; i < 512; i++)
                assert(syscall(SYS_getpid) == pid);
        } else {
            for (int i = 0; i < 4096; i++)
                x = x * 1664525u + 1013904223u;
        }
        assert(now(CLOCK_MONOTONIC) < end);
    }
    assert(received == signo);
}

static void check_process_timer(int which, int signo, int contended) {
    assert(signal(signo, handle_signal) != SIG_ERR);
    received = 0;
    struct rusage before, after;
    uint64_t outer_start = now(CLOCK_PROCESS_CPUTIME_ID);
    assert(getrusage(RUSAGE_SELF, &before) == 0);
    uint64_t start = now(CLOCK_MONOTONIC);
    uint64_t cpu_start = now(CLOCK_PROCESS_CPUTIME_ID);
    const struct itimerval timer = {.it_value = {.tv_usec = 120000}};
    assert(setitimer(which, &timer, NULL) == 0);
    burn_until_signal(signo, which == ITIMER_PROF);
    uint64_t cpu = now(CLOCK_PROCESS_CPUTIME_ID) - cpu_start;
    uint64_t wall = now(CLOCK_MONOTONIC) - start;
    assert(getrusage(RUSAGE_SELF, &after) == 0);
    uint64_t outer_cpu = now(CLOCK_PROCESS_CPUTIME_ID) - outer_start;
    assert(timeval_ns(after.ru_utime) >= timeval_ns(before.ru_utime));
    assert(timeval_ns(after.ru_stime) >= timeval_ns(before.ru_stime));
    uint64_t user = timeval_ns(after.ru_utime) - timeval_ns(before.ru_utime);
    uint64_t system = timeval_ns(after.ru_stime) - timeval_ns(before.ru_stime);
    printf("CPU_TIMER %d wall_ns=%" PRIu64 " cpu_ns=%" PRIu64 " user_ns=%" PRIu64
           " system_ns=%" PRIu64 " outer_cpu_ns=%" PRIu64 "\n",
           which, wall, cpu, user, system, outer_cpu);
    assert(fflush(stdout) == 0);
    assert(cpu >= 120 * MS && cpu < 160 * MS);
    // The rusage window brackets the inner CPU interval; each field has µs precision.
    assert(cpu <= user + system + 2000 && user + system <= outer_cpu + 2000);
    if (which == ITIMER_VIRTUAL)
        assert(user >= 120 * MS && user < 160 * MS);
    else
        assert(system > 0 && user > 0);
    if (contended)
        assert(wall > cpu + 30 * MS);
}

static void check_unarmed_accounting(void) {
    struct rusage before, after;
    long pid = getpid();
    uint64_t outer = now(CLOCK_PROCESS_CPUTIME_ID);
    assert(getrusage(RUSAGE_SELF, &before) == 0);
    uint64_t start = now(CLOCK_PROCESS_CPUTIME_ID);
    for (int i = 0; i < 131072; ++i)
        assert(syscall(SYS_getpid) == pid);
    uint64_t cpu = now(CLOCK_PROCESS_CPUTIME_ID) - start;
    assert(getrusage(RUSAGE_SELF, &after) == 0);
    outer = now(CLOCK_PROCESS_CPUTIME_ID) - outer;
    uint64_t user = timeval_ns(after.ru_utime) - timeval_ns(before.ru_utime);
    uint64_t system = timeval_ns(after.ru_stime) - timeval_ns(before.ru_stime);
    assert(cpu > 0 && user > 0 && system > 0);
    assert(cpu <= user + system + 2000 && user + system <= outer + 2000);
}

#ifdef __x86_64__
static void check_entry_registers(void) {
    // RDTSC overwrites both halves of RDX:RAX on the common entry path.
    const uint64_t sentinel = UINT64_C(0xfedcba9876543210);
    uint64_t ax = SYS_getpid, dx = sentinel;
    __asm__ volatile("syscall" : "+a"(ax), "+d"(dx) : : "rcx", "r11", "cc", "memory");
    assert(ax == (uint64_t)getpid() && dx == sentinel);

    received = 0;
    const struct itimerval timer = {.it_value = {.tv_usec = 5000}};
    assert(setitimer(ITIMER_VIRTUAL, &timer, NULL) == 0);
    ax = ~sentinel;
    uint64_t spins = 1000000000;
    __asm__ volatile("1: cmpl $0, %3; jne 2f; dec %2; jnz 1b; 2:"
                     : "+a"(ax), "+d"(dx), "+&r"(spins)
                     : "m"(received)
                     : "cc", "memory");
    assert(received == SIGVTALRM && ax == ~sentinel && dx == sentinel);
}
#endif

static void check_timer_overlap(void) {
    const struct itimerval prof = {.it_value = {.tv_usec = 30000}};
    const struct itimerval virt = {.it_value = {.tv_usec = 200000}};
    const struct itimerval off = {0};
    received = 0;
    assert(setitimer(ITIMER_VIRTUAL, &virt, NULL) == 0);
    uint64_t start = now(CLOCK_PROCESS_CPUTIME_ID);
    assert(setitimer(ITIMER_PROF, &prof, NULL) == 0);
    assert(setitimer(ITIMER_VIRTUAL, &off, NULL) == 0);
    burn_until_signal(SIGPROF, 1);
    uint64_t elapsed = now(CLOCK_PROCESS_CPUTIME_ID) - start;
    assert(elapsed >= 30 * MS && elapsed < 65 * MS);
}

static void check_virtual_recheck(void) {
    const struct itimerval prof = {.it_value = {.tv_usec = 500000}};
    const struct itimerval virt = {.it_value = {.tv_usec = 20000}};
    const struct itimerval off = {0};
    struct rusage before, after;
    received = 0;
    assert(setitimer(ITIMER_PROF, &prof, NULL) == 0);
    assert(getrusage(RUSAGE_SELF, &before) == 0);
    assert(setitimer(ITIMER_VIRTUAL, &virt, NULL) == 0);
    // The first wall estimate must not count kernel time or a blocked interval.
    assert(nanosleep(&(struct timespec){.tv_nsec = 40 * MS}, NULL) == 0);
    assert(!received);
    burn_until_signal(SIGVTALRM, 1);
    assert(getrusage(RUSAGE_SELF, &after) == 0);
    assert(setitimer(ITIMER_PROF, &off, NULL) == 0);
    uint64_t user = timeval_ns(after.ru_utime) - timeval_ns(before.ru_utime);
    uint64_t system = timeval_ns(after.ru_stime) - timeval_ns(before.ru_stime);
    assert(user >= 20 * MS && user < 60 * MS && system > 0);
}

static void check_thread_timer(void) {
    const int signo = SIGUSR1;
    assert(signal(signo, handle_signal) != SIG_ERR);
    received = 0;
    int id;
    struct sigevent event = {.sigev_notify = SIGEV_SIGNAL, .sigev_signo = signo};
    int clock = CLOCK_THREAD_CPUTIME_ID;
    // glibc remaps CLOCK_THREAD_CPUTIME_ID to a dynamic clock ID. Exercise
    // the native kernel's supported fixed-ID ABI directly.
    assert(syscall(SYS_timer_create, clock, &event, &id) == 0);
    uint64_t start = now(clock);
    const struct itimerspec timer = {.it_value = {.tv_nsec = 30 * MS}};
    assert(syscall(SYS_timer_settime, id, 0, &timer, NULL) == 0);
    burn_until_signal(signo, 0);
    uint64_t elapsed = now(clock) - start;
    assert(elapsed >= 30 * MS && elapsed < 65 * MS);
    assert(syscall(SYS_timer_delete, id) == 0);
}

static uint64_t proc_cpu_ticks(void) {
    FILE *stat = fopen("/proc/self/stat", "r");
    char line[2048];
    assert(stat && fgets(line, sizeof(line), stat) && fclose(stat) == 0);
    char *end = strrchr(line, ')');
    assert(end);
    char *field = strtok(end + 1, " ");
    for (int index = 3; index < 14; ++index) {
        assert(field);
        field = strtok(NULL, " ");
    }
    assert(field);
    uint64_t user = strtoull(field, NULL, 10);
    field = strtok(NULL, " ");
    assert(field);
    return user + strtoull(field, NULL, 10);
}

static uint64_t cgroup_cpu_usec(void) {
    FILE *stat = fopen("/sys/fs/cgroup/cpu.stat", "r");
    uint64_t usage, user, system;
    assert(stat && fscanf(stat, "usage_usec %" SCNu64 " user_usec %" SCNu64
                          " system_usec %" SCNu64, &usage, &user, &system) == 3);
    assert(fclose(stat) == 0);
    assert(usage == user + system);
    return usage;
}

static void measure_bursts(void) {
    struct rusage before, after;
    uint64_t ticks = proc_cpu_ticks(), usage = cgroup_cpu_usec();
    assert(getrusage(RUSAGE_SELF, &before) == 0);
    uint64_t cpu_start = now(CLOCK_PROCESS_CPUTIME_ID);
    uint64_t deadline = now(CLOCK_MONOTONIC), busy = 0;
    for (int i = 0; i < 250; ++i) {
        deadline += 2 * MS;
        struct timespec wake = {.tv_sec = deadline / 1000000000,
                                .tv_nsec = deadline % 1000000000};
        assert(clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &wake, NULL) == 0);
        uint64_t start = now(CLOCK_MONOTONIC), stop;
        do {
            stop = now(CLOCK_MONOTONIC);
        } while (stop - start < MS / 2);
        busy += stop - start;
    }
    uint64_t cpu = now(CLOCK_PROCESS_CPUTIME_ID) - cpu_start;
    assert(getrusage(RUSAGE_SELF, &after) == 0);
    uint64_t rusage = timeval_ns(after.ru_utime) + timeval_ns(after.ru_stime)
                      - timeval_ns(before.ru_utime) - timeval_ns(before.ru_stime);
    ticks = proc_cpu_ticks() - ticks;
    usage = cgroup_cpu_usec() - usage;
    printf("CPU_BURST busy_wall_ns=%" PRIu64 " process_ns=%" PRIu64 " rusage_ns=%" PRIu64
           " proc_ticks=%" PRIu64 " root_cgroup_usec=%" PRIu64 "\n",
           busy, cpu, rusage, ticks, usage);
    assert(fflush(stdout) == 0);
    assert(cpu >= 100 * MS && cpu <= busy + 60 * MS);
    assert(rusage >= 100 * MS && ticks > 0 && usage >= 100000);
}

int main(int argc, char **argv) {
    assert(argc == 2);
    if (strcmp(argv[1], "burst") == 0) {
        measure_bursts();
        return 0;
    }
    int contended = strcmp(argv[1], "contended") == 0;
    assert(contended || strcmp(argv[1], "ordinary") == 0);
    uint64_t start = now(CLOCK_THREAD_CPUTIME_ID);
    assert(nanosleep(&(struct timespec){.tv_nsec = 100 * MS}, NULL) == 0);
    assert(now(CLOCK_THREAD_CPUTIME_ID) - start < 10 * MS);
    check_unarmed_accounting();
    check_process_timer(ITIMER_VIRTUAL, SIGVTALRM, contended);
    check_process_timer(ITIMER_PROF, SIGPROF, contended);
#ifdef __x86_64__
    check_entry_registers();
#endif
    check_timer_overlap();
    check_virtual_recheck();
    check_thread_timer();
    check_unarmed_accounting();
    puts("CPU_RUNTIME_OK");
}
