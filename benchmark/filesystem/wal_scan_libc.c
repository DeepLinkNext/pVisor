// Link only into the single-threaded x86_64 Linux diagnostic probe.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

enum phase { DIRECTORY, OPEN, STAT, READ, CLOSE, PHASES };
static uint64_t calls[PHASES], duration[PHASES];
static int active, nested;

static uint64_t now(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts)) abort();
    return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

void scan_profile_begin(void) { active = 1; }

void scan_profile_end(void) {
    active = 0;
    const char *names[] = {"directory", "open", "stat", "read", "close"};
    for (int i = 0; i < PHASES; i++)
        printf("PHASE %s %" PRIu64 " %" PRIu64 "\n", names[i], calls[i], duration[i]);
    fflush(stdout);
}

// Charge nested libc calls to the outer operation (e.g. a directory open).
#define MEASURE(phase, type, expr) do { \
    if (!active || nested) return (expr); \
    nested = 1; \
    uint64_t start = now(); \
    type result = (expr); \
    int saved_errno = errno; \
    duration[phase] += now() - start; \
    calls[phase]++; \
    nested = 0; \
    errno = saved_errno; \
    return result; \
} while (0)

#define WRAP(phase, type, name, params, args) \
    extern type __real_##name params; \
    type __wrap_##name params { MEASURE(phase, type, __real_##name args); }

WRAP(DIRECTORY, DIR *, opendir, (const char *path), (path))
WRAP(DIRECTORY, struct dirent *, readdir, (DIR *dir), (dir))
WRAP(DIRECTORY, int, closedir, (DIR *dir), (dir))
WRAP(STAT, int, fstat, (int fd, struct stat *st), (fd, st))
WRAP(READ, ssize_t, read, (int fd, void *buf, size_t n), (fd, buf, n))
WRAP(CLOSE, int, close, (int fd), (fd))

extern int __real_open(const char *, int, ...);
int __wrap_open(const char *path, int flags, ...) {
    mode_t mode = 0;
    if ((flags & O_CREAT) || ((flags & O_TMPFILE) == O_TMPFILE)) {
        va_list args;
        va_start(args, flags);
        mode = va_arg(args, mode_t);
        va_end(args);
    }
    MEASURE(OPEN, int, __real_open(path, flags, mode));
}
