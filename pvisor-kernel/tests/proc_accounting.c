// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/times.h>
#include <time.h>
#include <unistd.h>

static void read_proc(const char *path, char *buf, size_t size) {
    int fd = open(path, O_RDONLY);
    assert(fd >= 0);
    ssize_t n = read(fd, buf, size - 1);
    assert(n > 0 && close(fd) == 0);
    buf[n] = '\0';
}

static unsigned long idle_ticks(void) {
    char buf[128];
    unsigned long sec, centis;
    read_proc("/proc/uptime", buf, sizeof(buf));
    assert(sscanf(buf, "%*s %lu.%lu", &sec, &centis) == 2);
    return sec * 100 + centis;
}

static void system_times(void) {
    char buf[4096];
    unsigned long idle;
    unsigned long before = idle_ticks();
    read_proc("/proc/stat", buf, sizeof(buf));
    assert(sscanf(buf, "cpu %*s %*s %*s %lu", &idle) == 1);
    assert(before <= idle && idle <= idle_ticks());
}

static void task_stats(const char *path) {
    char buf[4096];
    struct tms before, after;
    assert(times(&before) != (clock_t)-1);
    read_proc(path, buf, sizeof(buf));
    assert(times(&after) != (clock_t)-1);
    char *end = strrchr(buf, ')');
    assert(end);
    char *field = strtok(end + 1, " ");
    unsigned long values[24] = {0};
    for (int i = 3; i <= 23; ++i) {
        assert(field);
        if (i >= 14)
            values[i] = strtoul(field, NULL, 10);
        field = strtok(NULL, " ");
    }
    assert((unsigned long)before.tms_utime <= values[14] &&
           values[14] <= (unsigned long)after.tms_utime);
    assert((unsigned long)before.tms_stime <= values[15] &&
           values[15] <= (unsigned long)after.tms_stime);
    assert(values[21] == 0);
    read_proc("/proc/uptime", buf, sizeof(buf));
    unsigned long sec, centis;
    assert(sscanf(buf, "%lu.%lu", &sec, &centis) == 2);
    assert(values[22] <= sec * 100 + centis + 1);
    read_proc("/proc/self/status", buf, sizeof(buf));
    char *vm = strstr(buf, "VmSize:");
    unsigned long kb;
    assert(vm && sscanf(vm, "VmSize: %lu kB", &kb) == 1);
    assert(kb * 1024 == values[23]);
}

int main(void) {
    alarm(15);
    assert(getauxval(AT_CLKTCK) == 100 && sysconf(_SC_CLK_TCK) == 100);
    struct timespec cpu;
    do {
        assert(clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &cpu) == 0);
    } while (cpu.tv_sec == 0 && cpu.tv_nsec < 100000000);
    system_times();
    task_stats("/proc/self/stat");
    task_stats("/proc/thread-self/stat");
    puts("PROC_ACCOUNTING_OK");
    return 0;
}
