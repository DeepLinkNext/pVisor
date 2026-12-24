// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static void check_copy(int fd, size_t page) {
    unsigned char *src = malloc(page + 16), *dst = malloc(page + 16);
    assert(src && dst);
    for (size_t i = 0; i < page + 16; ++i)
        src[i] = (unsigned char)(1 + i % 127);

    const size_t sizes[] = {0, 1, 7, 8, 9, 63, 64, page - 1, page, page + 1};
    for (size_t s = 0; s < 8; ++s) {
        for (size_t d = 0; d < 8; ++d) {
            for (size_t i = 0; i < sizeof(sizes) / sizeof(*sizes); ++i) {
                size_t n = sizes[i];
                memset(dst, 0xa6, page + 16);
                assert(pwrite(fd, src + s, n, 0) == (ssize_t)n);
                assert(pread(fd, dst + d, n, 0) == (ssize_t)n);
                assert(memcmp(src + s, dst + d, n) == 0);
                assert(dst[d + n] == 0xa6 && (!d || dst[d - 1] == 0xa6));
            }
        }
    }

    unsigned char *area = mmap(NULL, 2 * page, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(area != MAP_FAILED && mprotect(area + page, page, PROT_NONE) == 0);
    const size_t prefixes[] = {0, 1, 7, 8, 9, 31, 64};
    for (size_t i = 0; i < sizeof(prefixes) / sizeof(*prefixes); ++i) {
        size_t n = prefixes[i];
        unsigned char *end = area + page - n;
        assert(pwrite(fd, src, 128, 0) == 128);
        memset(area, 0xa6, page);
        ssize_t got = pread(fd, end, n + 16, 0);
        assert(n ? got == (ssize_t)n : got == -1 && errno == EFAULT);
        assert(memcmp(end, src, n) == 0 && end[-1] == 0xa6);
        memset(end, 0xe1, n);
        ssize_t put = pwrite(fd, end, n + 16, 0);
        assert(n ? put == (ssize_t)n : put == -1 && errno == EFAULT);
        assert(pread(fd, dst, 128, 0) == 128);
        for (size_t j = 0; j < n; ++j) assert(dst[j] == 0xe1);
        assert(memcmp(dst + n, src + n, 128 - n) == 0);
    }
    struct stat st;
    memset(area, 'X', page);
    for (int initial = 0; initial <= 10; initial += 10) {
        assert(ftruncate(fd, initial) == 0);
        assert(fallocate(fd, FALLOC_FL_KEEP_SIZE, page, page) == 0);
        assert(pwrite(fd, area, 2 * page, 0) == (ssize_t)page);
        assert(fstat(fd, &st) == 0 && st.st_size == (off_t)page);
        assert(st.st_blocks == (blkcnt_t)(2 * page / 512));
        assert(pread(fd, dst, page, 0) == (ssize_t)page && !memcmp(area, dst, page));
        assert(ftruncate(fd, 0) == 0);
        assert(fstat(fd, &st) == 0 && st.st_size == 0 && st.st_blocks == 0);
        assert(ftruncate(fd, page) == 0);
        assert(pread(fd, dst, page, 0) == (ssize_t)page);
        for (size_t j = 0; j < page; ++j) assert(dst[j] == 0);
        assert(pwrite(fd, area + page, page, 0) == -1 && errno == EFAULT);
        assert(fstat(fd, &st) == 0 && st.st_blocks == 0);
        assert(lseek(fd, 0, SEEK_DATA) == -1 && errno == ENXIO);
    }
    assert(munmap(area, 2 * page) == 0);
    free(dst);
    free(src);
}

static void check_cursor(void) {
    const char *names[] = {".", "..", "a", "c"};
    assert(mkdir("dir", 0700) == 0);
    int fd = open("dir", O_RDONLY | O_DIRECTORY);
    assert(fd >= 0);
    for (const char *p = "abc"; *p; ++p) {
        char name[] = {*p, 0};
        int child = openat(fd, name, O_CREAT | O_EXCL | O_WRONLY, 0600);
        assert(child >= 0 && close(child) == 0);
    }
    assert(unlinkat(fd, "b", 0) == 0);
    for (int pass = 0; pass < 2; ++pass) {
        assert(lseek(fd, 0, SEEK_SET) == 0);
        unsigned char record[24];
        for (size_t i = 0; i < sizeof(names) / sizeof(*names); ++i) {
            assert(syscall(SYS_getdents64, fd, record, 16) == -1 && errno == EINVAL);
            assert(syscall(SYS_getdents64, fd, record, sizeof(record)) == 24);
            assert(memcmp(record + 19, names[i], strlen(names[i]) + 1) == 0);
        }
        assert(syscall(SYS_getdents64, fd, record, sizeof(record)) == 0);
        assert(syscall(SYS_getdents64, fd, record, sizeof(record)) == 0);
    }
    assert(close(fd) == 0);
}

static void check_batch_faults(size_t page) {
    assert(mkdir("batch", 0700) == 0);
    int fd = open("batch", O_RDONLY | O_DIRECTORY);
    assert(fd >= 0);
    size_t ends[96], count = 0, size = 0;
    unsigned char stream[4096], tail[4096];
    for (int i = 0; i < 96; ++i) {
        char name[32];
        snprintf(name, sizeof(name), i % 2 ? "long-name-%02d" : "f%02d", i);
        int child = openat(fd, name, O_CREAT | O_EXCL | O_WRONLY, 0600);
        assert(child >= 0 && close(child) == 0);
    }
    assert(unlinkat(fd, "f02", 0) == 0 && unlinkat(fd, "long-name-37", 0) == 0);
    assert(lseek(fd, 2, SEEK_SET) == 2);
    ssize_t len = syscall(SYS_getdents64, fd, stream, sizeof(stream));
    assert(len > 0);
    for (int i = 0; i < 96; ++i) {
        if (i == 2 || i == 37) continue;
        char name[32];
        snprintf(name, sizeof(name), i % 2 ? "long-name-%02d" : "f%02d", i);
        uint64_t cookie;
        uint16_t reclen;
        memcpy(&cookie, stream + size + 8, sizeof(cookie));
        memcpy(&reclen, stream + size + 16, sizeof(reclen));
        assert(cookie == (uint64_t)i + 2 && reclen == ((19 + strlen(name) + 1 + 7) & ~7u));
        assert(size + reclen <= (size_t)len && stream[size + 18] == DT_REG);
        assert(memcmp(stream + size + 19, name, strlen(name) + 1) == 0);
        ends[count++] = size += reclen;
    }
    assert(size == (size_t)len && size < page);
    unsigned char *area = mmap(NULL, 2 * page, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(area != MAP_FAILED && mprotect(area + page, page, PROT_NONE) == 0);
    int alias = dup(fd);
    assert(alias >= 0);
    const size_t limits[] = {0, 1, ends[0] - 1, ends[0], ends[1] + 1,
                             ends[31] - 1, ends[31], ends[31] + 1, ends[64] + 7, size - 1};
    for (size_t i = 0; i < sizeof(limits) / sizeof(*limits); ++i) {
        size_t limit = limits[i], accepted = 0;
        for (size_t j = 0; j < count && ends[j] <= limit; ++j) accepted = ends[j];
        assert(lseek(fd, 2, SEEK_SET) == 2);
        ssize_t short_read = syscall(SYS_getdents64, fd, tail, limit);
        if (accepted) {
            assert(short_read == (ssize_t)accepted && memcmp(tail, stream, accepted) == 0);
        } else {
            assert(short_read == -1 && errno == EINVAL);
        }
        assert(syscall(SYS_getdents64, alias, tail, sizeof(tail)) == (ssize_t)(size - accepted));
        assert(memcmp(tail, stream + accepted, size - accepted) == 0);
        assert(lseek(fd, 2, SEEK_SET) == 2);
        unsigned char *dst = area + page - limit;
        ssize_t n = syscall(SYS_getdents64, fd, dst, size);
        if (accepted) {
            assert(n == (ssize_t)accepted && memcmp(dst, stream, accepted) == 0);
        } else {
            assert(n == -1 && errno == EFAULT);
        }
        assert(syscall(SYS_getdents64, alias, tail, sizeof(tail)) == (ssize_t)(size - accepted));
        assert(memcmp(tail, stream + accepted, size - accepted) == 0);
        assert(syscall(SYS_getdents64, fd, tail, sizeof(tail)) == 0);
    }
    assert(close(alias) == 0 && close(fd) == 0 && munmap(area, 2 * page) == 0);
}

static void check_path_copy(size_t page) {
    char *area = mmap(NULL, 3 * page, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(area != MAP_FAILED && page >= PATH_MAX);
    char *guard = area + 2 * page;
    assert(mprotect(guard, page, PROT_NONE) == 0);
    const size_t sizes[] = {1, 7, 127, 128, 129, 255};
    for (size_t i = 0; i < sizeof(sizes) / sizeof(*sizes); ++i) {
        size_t n = sizes[i];
        char *name = guard - n - 1;
        memset(name, 'p', n);
        name[n] = '\0';
        int fd = open(name, O_CREAT | O_EXCL | O_WRONLY, 0600);
        assert(fd >= 0 && close(fd) == 0);
        char *cross = area + page - 1;
        memcpy(cross, name, n + 1);
        assert(access(cross, F_OK) == 0 && unlink(name) == 0);
        assert(access(cross, F_OK) == -1 && errno == ENOENT);
        name[n] = 'p';
        assert(access(name, F_OK) == -1 && errno == EFAULT);
    }
    char *limit = guard - PATH_MAX;
    memset(limit, '/', PATH_MAX);
    assert(access(limit, F_OK) == -1 && errno == ENAMETOOLONG);
    limit[PATH_MAX - 1] = '\0';
    assert(access(limit, F_OK) == 0);
    assert(munmap(area, 3 * page) == 0);
}

static void check_cached_names(void) {
    assert(mkdir("pack", 0700) == 0 && mkdir("other", 0700) == 0);
    int dir = open("pack", O_DIRECTORY | O_RDONLY);
    assert(dir >= 0);
    const char *names[] = {"pack-id.keep", "pack-id.promisor", "pack-id.mtimes"};
    struct stat st;
    for (size_t i = 0; i < 3; ++i) {
        assert(faccessat(dir, names[i], F_OK, 0) == -1 && errno == ENOENT);
        assert(fstatat(dir, names[i], &st, 0) == -1 && errno == ENOENT);
    }
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        int fd = openat(dir, names[0], O_CREAT | O_EXCL | O_RDWR, 0600);
        _exit(fd >= 0 && write(fd, "x", 1) == 1 && close(fd) == 0 ? 0 : 1);
    }
    int status;
    assert(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(fstatat(dir, names[0], &st, 0) == 0 && st.st_size == 1);
    ino_t ino = st.st_ino;
    assert(renameat(dir, names[0], dir, names[1]) == 0);
    assert(faccessat(dir, names[0], F_OK, 0) == -1 && errno == ENOENT);
    assert(fstatat(dir, names[1], &st, 0) == 0 && st.st_ino == ino);
    assert(linkat(dir, names[1], dir, names[2], 0) == 0);
    assert(unlinkat(dir, names[1], 0) == 0);
    assert(faccessat(dir, names[1], F_OK, 0) == -1 && errno == ENOENT);
    assert(access("other/pack-id.mtimes", F_OK) == -1 && errno == ENOENT);
    assert(renameat(dir, names[2], AT_FDCWD, "other/pack-id.mtimes") == 0);
    assert(faccessat(dir, names[2], F_OK, 0) == -1 && errno == ENOENT);
    assert(stat("other/pack-id.mtimes", &st) == 0 && st.st_ino == ino);
    assert(close(dir) == 0);
}

int main(int argc, char **argv) {
    alarm(15);
    assert(mkdir("/ram", 0700) == 0 || errno == EEXIST);
    assert(mount("tmpfs", "/ram", "tmpfs", 0, NULL) == 0 && chdir("/ram") == 0);
    int fd = open("file", O_RDWR | O_CREAT | O_EXCL, 0600);
    assert(fd >= 0);
    long page = sysconf(_SC_PAGESIZE);
    assert(page >= 128);
    check_copy(fd, (size_t)page);
    assert(close(fd) == 0);
    if (argc == 2 && !strcmp(argv[1], "--copy-only")) {
        puts("TMPFS_COPY_OK");
        return 0;
    }
    check_cursor();
    check_batch_faults((size_t)page);
    check_path_copy((size_t)page);
    check_cached_names();
    puts("TMPFS_COPY_CURSOR_OK");
}
