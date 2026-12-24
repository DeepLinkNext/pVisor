// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/openat2.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static int beneath(int dir, const char *name, unsigned long flags, int error) {
    struct open_how how = {
        .flags = flags,
        .mode = (flags & O_CREAT) ? 0600 : 0,
        .resolve = RESOLVE_BENEATH,
    };
    int fd = syscall(SYS_openat2, dir, name, &how, sizeof(how));
    if (error ? (fd != -1 || errno != error) : fd < 0) {
        fprintf(stderr, "%s: fd=%d errno=%d expected=%d\n", name, fd, errno, error);
        abort();
    }
    return fd;
}

int main(void) {
    char tmp[] = "/tmp/beneath-XXXXXX";
    assert(mkdtemp(tmp) && chdir(tmp) == 0);
    assert(mkdir("root", 0700) == 0 && mkdir("root/sub", 0700) == 0);
    assert(symlink("sub", "root/inside") == 0);
    assert(symlink("../sub", "root/sub/back") == 0);
    assert(symlink("../..", "root/sub/out") == 0);
    assert(symlink("/tmp", "root/absolute") == 0);
    const int tar_flags = O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;
    int root = beneath(AT_FDCWD, "root/", tar_flags, 0);
    assert(fcntl(root, F_GETFD) & FD_CLOEXEC);
    int sub = beneath(root, "sub/", tar_flags, 0);
    int fd = beneath(sub, "data", O_WRONLY | O_CREAT | O_EXCL, 0);
    assert(write(fd, "x", 1) == 1 && close(fd) == 0);
    fd = beneath(root, "inside/../sub/back/data", O_RDONLY, 0);
    char c;
    assert(read(fd, &c, 1) == 1 && c == 'x' && close(fd) == 0);
    beneath(root, "missing/", tar_flags, ENOENT);
    beneath(root, "sub/data/", tar_flags, ENOTDIR);
    beneath(sub, "../sub", O_PATH, EXDEV);
    beneath(root, "sub/../../root", O_PATH, EXDEV);
    beneath(root, "/tmp", O_PATH, EXDEV);
    beneath(root, "absolute", O_PATH, EXDEV);
    beneath(root, "sub/out/escaped", O_WRONLY | O_CREAT, EXDEV);
    assert(access("escaped", F_OK) == -1 && errno == ENOENT);
    beneath(sub, "../sub/data", O_WRONLY | O_TRUNC, EXDEV);
    struct stat st;
    assert(stat("root/sub/data", &st) == 0 && st.st_size == 1);
    fd = beneath(root, "absolute", O_PATH | O_NOFOLLOW, 0);
    assert(fstat(fd, &st) == 0 && S_ISLNK(st.st_mode) && close(fd) == 0);
    struct open_how strict = {.flags = O_RDONLY, .resolve = RESOLVE_NO_SYMLINKS};
    fd = syscall(SYS_openat2, root, "sub/data", &strict, sizeof(strict));
    assert(fd >= 0 && close(fd) == 0);
    assert(syscall(SYS_openat2, root, "inside", &strict, sizeof(strict)) == -1 && errno == ELOOP);
    strict.resolve |= RESOLVE_BENEATH;
    strict.flags = O_WRONLY | O_TRUNC;
    assert(syscall(SYS_openat2, root, "inside/data", &strict, sizeof(strict)) == -1);
    assert(errno == ELOOP && stat("root/sub/data", &st) == 0 && st.st_size == 1);
    strict.flags = O_PATH | O_NOFOLLOW;
    fd = syscall(SYS_openat2, root, "inside", &strict, sizeof(strict));
    assert(fd >= 0 && fstat(fd, &st) == 0 && S_ISLNK(st.st_mode) && close(fd) == 0);
    assert(syscall(SYS_openat2, root, "inside/", &strict, sizeof(strict)) == -1 && errno == ELOOP);
    assert(syscall(SYS_openat2, root, "../root", &strict, sizeof(strict)) == -1 && errno == EXDEV);
#ifdef SYS_fchmodat2
    assert(syscall(SYS_fchmodat2, root, "inside", 0777, AT_SYMLINK_NOFOLLOW) == -1);
    assert(errno == EOPNOTSUPP);
    assert(fstat(sub, &st) == 0 && (st.st_mode & 0777) == 0700);
#endif
    int proc = open("/proc/self/fd", O_PATH | O_DIRECTORY);
    assert(proc >= 0);
    char number[32];
    snprintf(number, sizeof(number), "%d", root);
    beneath(proc, number, O_PATH, EXDEV);
    strict.flags = O_PATH;
    assert(syscall(SYS_openat2, proc, number, &strict, sizeof(strict)) == -1 && errno == ELOOP);
    assert(close(proc) == 0);

    struct {
        struct open_how how;
        unsigned long long extra;
    } request = {.how.flags = O_PATH, .how.resolve = RESOLVE_BENEATH};
    assert(syscall(SYS_openat2, root, ".", &request, 23) == -1 && errno == EINVAL);
    assert(syscall(SYS_openat2, root, ".", NULL, 24) == -1 && errno == EFAULT);
    fd = syscall(SYS_openat2, root, ".", &request, sizeof(request));
    assert(fd >= 0 && close(fd) == 0);
    request.extra = 1;
    assert(syscall(SYS_openat2, root, ".", &request, sizeof(request)) == -1 && errno == E2BIG);
    request.how.resolve |= 1ULL << 63;
    assert(syscall(SYS_openat2, root, ".", &request, 24) == -1 && errno == EINVAL);
    request.how.resolve = 0;
    request.how.mode = 0600;
    assert(syscall(SYS_openat2, root, ".", &request, 24) == -1 && errno == EINVAL);
    request.how.mode = 0;
    fd = syscall(SYS_openat2, sub, "../sub/data", &request, 24);
    assert(fd >= 0 && close(fd) == 0);
    beneath(root, ".", O_PATH | O_RDWR, EINVAL);
    beneath(root, ".", 1UL << 40, EINVAL);
    assert(close(sub) == 0 && close(root) == 0);
    assert(unlink("root/sub/data") == 0 && unlink("root/sub/back") == 0);
    assert(unlink("root/sub/out") == 0 && unlink("root/absolute") == 0);
    assert(unlink("root/inside") == 0 && rmdir("root/sub") == 0);
    assert(rmdir("root") == 0 && chdir("/") == 0 && rmdir(tmp) == 0);
    puts("OPENAT2_BENEATH_OK");
    return 0;
}
