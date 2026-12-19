// Linux x86_64 KVM fixture: hold the first marked root publication after exchange.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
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

static int barrier(int fd, long call) {
    const char *stage = getenv("TEST_WAL_STAGE");
    struct stat dir, target;
    if (stage && fstat(fd, &dir) == 0 && S_ISDIR(dir.st_mode) &&
        stat(stage, &target) == 0 && dir.st_dev == target.st_dev &&
        dir.st_ino == target.st_ino && faccessat(fd, "upper/wal-barrier", F_OK, 0) == 0) {
        int marker = openat(fd, "entered", O_CREAT | O_EXCL | O_WRONLY, 0600);
        if (marker >= 0) {
            char kind = call == SYS_fsync ? 'D' : 'V';
            if (write(marker, &kind, 1) != 1) {
                close(marker);
                return -1;
            }
            close(marker);
            for (int i = 0; i < 45000; ++i) {
                if (faccessat(fd, "release", F_OK, 0) == 0)
                    return syscall(call, fd);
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
    return syscall(call, fd);
}

int fsync(int fd) {
    return barrier(fd, SYS_fsync);
}

int syncfs(int fd) {
    return barrier(fd, SYS_syncfs);
}
