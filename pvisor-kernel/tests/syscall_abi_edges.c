// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static void check_clone(void *args, size_t size, int error) {
    long pid = syscall(SYS_clone3, args, size);
    if (pid == 0)
        _exit(42);
    if (error) {
        assert(pid == -1 && errno == error);
        assert(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
        return;
    }
    int status;
    assert(pid > 0 && waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 42);
}

static void clone_sizes(void) {
    size_t page = sysconf(_SC_PAGESIZE);
    char *base = mmap(NULL, page * 2, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(base != MAP_FAILED && mprotect(base + page, page, PROT_NONE) == 0);
    const size_t sizes[] = {64, 72, 80, 88, 96};
    for (size_t i = 0; i < sizeof(sizes) / sizeof(sizes[0]); ++i) {
        // Any read past the declared structure crosses the guard page.
        char *args = base + page - sizes[i];
        memset(args, 0, sizes[i]);
        ((uint64_t *)args)[4] = SIGCHLD;
        check_clone(args, sizes[i], 0);
    }
    check_clone(base, 63, EINVAL);
    check_clone(base, page + 1, E2BIG);
    check_clone(base + page - 64, 80, EFAULT);
    base[88] = 1;
    check_clone(base, 89, E2BIG);
    assert(munmap(base, 2 * page) == 0);
}

static ssize_t append(int fd, off_t offset) {
    struct iovec v[] = {{"X", 1}, {"Y", 1}};
    return syscall(SYS_pwritev2, fd, v, 2, offset, 0, 0x10 /* RWF_APPEND */);
}

static void file_positions(char *path) {
    int fd = mkstemp(path);
    assert(fd >= 0 && unlink(path) == 0);
    int other = dup(fd);
    assert(other >= 0);
    assert(lseek(fd, 0, SEEK_HOLE) == -1 && errno == ENXIO);
    assert(write(fd, "abcd", 4) == 4 && lseek(fd, 2, SEEK_SET) == 2);
    assert(append(fd, 0) == 2);
    assert(lseek(other, 0, SEEK_CUR) == 2);
    assert(append(other, -1) == 2);
    assert(lseek(fd, 0, SEEK_CUR) == 8);
    assert(!(fcntl(fd, F_GETFL) & O_APPEND));
    assert(pwrite(fd, "Z", 1, 0) == 1);
    char data[8];
    assert(pread(other, data, 8, 0) == 8 && !memcmp(data, "ZbcdXYXY", 8));
    // Make the extent visible to the Linux virtio-fs writeback server.
    assert(fsync(fd) == 0);
    assert(lseek(fd, 3, SEEK_DATA) == 3);
    assert(lseek(fd, 8, SEEK_DATA) == -1 && errno == ENXIO);
    assert(lseek(other, 9, SEEK_HOLE) == -1 && errno == ENXIO);
    assert(lseek(other, 0, SEEK_CUR) == 3);
    assert(lseek(fd, 3, SEEK_HOLE) == 8);
    assert(fcntl(fd, F_GETPIPE_SZ) == -1 && errno == EBADF);
    assert(close(other) == 0 && close(fd) == 0);
}

static void concurrent_append(char *path) {
    int fd = mkstemp(path);
    assert(fd >= 0);
    int second = open(path, O_WRONLY | O_APPEND);
    assert(second >= 0 && unlink(path) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        for (int i = 0; i < 64; ++i)
            assert(write(second, "ab", 2) == 2);
        _exit(0);
    }
    for (int i = 0; i < 64; ++i)
        assert(append(fd, 0) == 2);
    int status;
    assert(waitpid(child, &status, 0) == child && status == 0);
    char data[257];
    assert(read(fd, data, sizeof(data)) == 256);
    int xy = 0;
    for (int i = 0; i < 256; i += 2) {
        if (!memcmp(data + i, "XY", 2))
            ++xy;
        else
            assert(!memcmp(data + i, "ab", 2));
    }
    assert(xy == 64);
    assert(close(second) == 0 && close(fd) == 0);
}

static void sparse_tmpfs(void) {
    off_t page = sysconf(_SC_PAGESIZE);
    char path[] = "/dev/shm/sparse-XXXXXX";
    int fd = mkstemp(path);
    assert(fd >= 0 && unlink(path) == 0);
    assert(ftruncate(fd, page * 5) == 0);
    assert(lseek(fd, 1, SEEK_DATA) == -1 && errno == ENXIO);
    assert(pwrite(fd, "a", 1, page) == 1);
    assert(pwrite(fd, "b", 1, page * 2) == 1);
    assert(lseek(fd, 1, SEEK_DATA) == page);
    assert(lseek(fd, page + 1, SEEK_HOLE) == page * 3);
    assert(lseek(fd, page * 3 + 1, SEEK_HOLE) == page * 3 + 1);
    assert(lseek(fd, page * 3, SEEK_DATA) == -1 && errno == ENXIO);
    assert(close(fd) == 0);
}

static void pipe_capacity(void) {
    int p[2];
    assert(pipe2(p, O_NONBLOCK) == 0);
    int size = fcntl(p[0], F_GETPIPE_SZ);
    assert(size > 0 && size == fcntl(p[1], F_GETPIPE_SZ));
    assert(append(p[1], 0) == -1 && errno == ESPIPE);
    char buf[4096] = {0};
    for (int left = size; left > 0; left -= 4096)
        assert(write(p[1], buf, 4096) == 4096);
    assert(write(p[1], buf, 1) == -1 && errno == EAGAIN);
    assert(fcntl(p[0], F_GETPIPE_SZ) == size);
    assert(close(p[0]) == 0 && close(p[1]) == 0);
}

int main(void) {
    alarm(15);
    clone_sizes();
    char root[] = "/tmp/abi-XXXXXX", shm[] = "/dev/shm/abi-XXXXXX";
    file_positions(root);
    file_positions(shm);
    char root_race[] = "/tmp/append-XXXXXX", shm_race[] = "/dev/shm/append-XXXXXX";
    concurrent_append(root_race);
    concurrent_append(shm_race);
    sparse_tmpfs();
    pipe_capacity();
    puts("SYSCALL_ABI_EDGES_OK");
    return 0;
}
