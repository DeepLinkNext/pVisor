// Linux x86_64 KVM fixture: hold the first marked root publication after exchange.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

// Fail only host spool appends, not writes to either materialized tree.
ssize_t pwrite64(int fd, const void *data, size_t len, off64_t offset) {
    const char *fault = getenv("TEST_WAL_APPEND_FAULT");
    if (fault && access(fault, F_OK) == 0) {
        char path[64], target[256];
        snprintf(path, sizeof(path), "/proc/self/fd/%d", fd);
        ssize_t n = readlink(path, target, sizeof(target) - 1);
        if (n > 0) {
            target[n] = 0;
            if (strstr(target, "memfd:pvisor-wal")) {
                errno = EIO;
                return -1;
            }
        }
    }
    return syscall(SYS_pwrite64, fd, data, len, offset);
}

int syncfs(int fd) {
    if (faccessat(fd, "upper/wal-barrier", F_OK, 0) == 0) {
        int marker = openat(fd, "entered", O_CREAT | O_EXCL | O_WRONLY, 0600);
        if (marker >= 0) {
            close(marker);
            for (int i = 0; i < 45000; ++i) {
                if (faccessat(fd, "release", F_OK, 0) == 0)
                    return syscall(SYS_syncfs, fd);
                if (faccessat(fd, "fail", F_OK, 0) == 0) {
                    errno = EIO;
                    return -1;
                }
                usleep(1000);
            }
            errno = ETIMEDOUT;
            return -1;
        }
    }
    return syscall(SYS_syncfs, fd);
}
