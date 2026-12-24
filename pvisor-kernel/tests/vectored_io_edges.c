// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <unistd.h>

enum { NOWAIT = 8, APPEND = 16, NOAPPEND = 32 };
static struct iovec parts[] = {{"ab", 2}, {"CD", 2}};

static void records(int domain, int type) {
    int p[2];
    if (domain == AF_UNIX) {
        assert(socketpair(domain, type | SOCK_NONBLOCK, 0, p) == 0);
    } else {
        struct sockaddr_in addr = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
        socklen_t len = sizeof(addr);
        p[0] = socket(domain, type, 0);
        p[1] = socket(domain, type | SOCK_NONBLOCK, 0);
        assert(p[0] >= 0 && p[1] >= 0);
        assert(bind(p[1], (void *)&addr, len) == 0);
        assert(getsockname(p[1], (void *)&addr, &len) == 0);
        assert(connect(p[0], (void *)&addr, len) == 0);
    }
    char buf[8] = {0};
    struct pollfd ready = {p[1], POLLIN, 0};
    assert(writev(p[0], parts, 2) == 4);
    assert(poll(&ready, 1, 1000) == 1);
    assert(recv(p[1], buf, sizeof(buf), 0) == 4 && !memcmp(buf, "abCD", 4));
    assert(recv(p[1], buf, sizeof(buf), 0) == -1 && errno == EAGAIN);
    struct iovec dest[] = {{buf, 2}, {buf + 2, 2}};
    assert(send(p[0], "1234", 4, 0) == 4);
    assert(poll(&ready, 1, 1000) == 1);
    assert(readv(p[1], dest, 2) == 4 && !memcmp(buf, "1234", 4));
    assert(send(p[0], "12", 2, 0) == 2 && send(p[0], "34", 2, 0) == 2);
    assert(poll(&ready, 1, 1000) == 1);
    assert(readv(p[1], dest, 2) == 2 && !memcmp(buf, "12", 2));
    assert(poll(&ready, 1, 1000) == 1);
    assert(readv(p[1], dest, 2) == 2 && !memcmp(buf, "34", 2));
    assert(close(p[0]) == 0 && close(p[1]) == 0);
}

static void pipes(void) {
    int p[2], n;
    assert(pipe2(p, O_NONBLOCK) == 0);
    int other = dup(p[1]);
    assert(other >= 0 && fcntl(other, F_SETPIPE_SZ, 4097) == 8192);
    assert(fcntl(p[0], F_GETPIPE_SZ) == 8192);
    char page[4096] = {0}, got[4096];
    for (int i = 1; i <= 3; i++) {
        memset(page, i, sizeof(page));
        assert(write(p[1], page, sizeof(page)) == sizeof(page));
        if (i == 1)
            assert(read(p[0], got, sizeof(got)) == sizeof(got));
    }
    assert(fcntl(p[0], F_SETPIPE_SZ, 4096) == -1 && errno == EBUSY);
    assert(fcntl(other, F_GETPIPE_SZ) == 8192);
    assert(fcntl(other, F_SETPIPE_SZ, 16384) == 16384);
    for (int i = 2; i <= 3; i++) {
        memset(page, i, sizeof(page));
        assert(read(p[0], got, sizeof(got)) == sizeof(got));
        assert(!memcmp(page, got, sizeof(page)));
    }
    assert(fcntl(other, F_SETPIPE_SZ, 0) == 4096);
    assert(write(p[1], page, 4094) == 4094);
    assert(writev(other, parts, 2) == -1 && errno == EAGAIN);
    assert(ioctl(p[0], FIONREAD, &n) == 0 && n == 4094);
    assert(read(p[0], got, sizeof(got)) == 4094);
    assert(writev(other, parts, 2) == 4);
    assert(read(p[0], got, sizeof(got)) == 4 && !memcmp(got, "abCD", 4));
    assert(close(other) == 0 && close(p[1]) == 0 && close(p[0]) == 0);
}

static void counters(void) {
    int fd = eventfd(7, EFD_NONBLOCK);
    uint64_t value = 0;
    struct iovec out[] = {{&value, 4}, {(char *)&value + 4, 4}};
    assert(fd >= 0 && readv(fd, out, 1) == -1 && errno == EINVAL);
    assert(readv(fd, out, 2) == 8 && value == 7);
    assert(read(fd, &value, 8) == -1 && errno == EAGAIN);
    assert(close(fd) == 0);
}

static void flags_and_links(const char *dir) {
    assert(chdir(dir) == 0);
    int fd = open("file", O_CREAT | O_EXCL | O_RDWR | O_APPEND, 0600);
    assert(fd >= 0 && write(fd, "123456", 6) == 6);
    int ro = open("file", O_RDONLY);
    assert(ro >= 0 && writev(ro, parts, 0) == -1 && errno == EBADF);
    assert(syscall(SYS_pwritev2, ro, parts, 0, -1L, 0, APPEND) == -1 && errno == EBADF);
    assert(syscall(SYS_pwritev2, -1, parts, 2, 0, 0, 0x8000) == -1 && errno == EBADF);
    assert(syscall(SYS_pwritev2, fd, parts, 0, 0, 0, NOWAIT) == 0);
    assert(syscall(SYS_pwritev2, fd, parts, 2, 0, 0, NOWAIT) == -1 && errno == EOPNOTSUPP);
    assert(syscall(SYS_pwritev2, fd, parts, 2, 0, 0, APPEND | NOAPPEND) == -1 && errno == EINVAL);
    char data[12] = {0};
    struct iovec out = {data, sizeof(data)};
    assert(syscall(SYS_preadv2, fd, &out, 1, 0, 0, NOWAIT) == -1 && errno == EOPNOTSUPP);
    assert(syscall(SYS_preadv2, fd, &out, 1, 0, 0, APPEND) == 6 && !memcmp(data, "123456", 6));
    assert(syscall(SYS_pwritev2, fd, parts, 2, 1, 0, NOAPPEND) == 4);
    assert(lseek(fd, 0, SEEK_CUR) == 6 && (fcntl(fd, F_GETFL) & O_APPEND));
    assert(write(fd, "!", 1) == 1);
    assert(pread(ro, data, sizeof(data), 0) == 7 && !memcmp(data, "1abCD6!", 7));
    assert(mkdir("sub", 0700) == 0 && link("file", "other") == 0 && link("file", "sub/link") == 0);
    assert(syscall(SYS_renameat2, AT_FDCWD, "file", AT_FDCWD, "other", 1) == -1 && errno == EEXIST);
    assert(syscall(SYS_renameat2, AT_FDCWD, "file", AT_FDCWD, "sub/link", 1) == -1 && errno == EEXIST);
    struct stat st;
    assert(rename("file", "other") == 0 && stat("file", &st) == 0 && st.st_nlink == 3);
    assert(close(ro) == 0 && close(fd) == 0);
}

static void holes(void) {
    int fd = memfd_create("holes", 0);
    char page[4096];
    memset(page, 'x', sizeof(page));
    assert(fd >= 0);
    for (int i = 0; i < 3; i++)
        assert(write(fd, page, sizeof(page)) == sizeof(page));
    char *map = mmap(NULL, 12288, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    assert(map != MAP_FAILED && map[4096] == 'x');
    assert(fallocate(fd, FALLOC_FL_KEEP_SIZE | FALLOC_FL_PUNCH_HOLE, 4095, 4098) == 0);
    assert(lseek(fd, 0, SEEK_HOLE) == 4096 && lseek(fd, 4096, SEEK_DATA) == 8192);
    assert(map[4094] == 'x' && !map[4095] && !map[4096] && !map[8192] && map[8193] == 'x');
    assert(munmap(map, 12288) == 0 && close(fd) == 0);
}

static void staged_extents(void) {
    int fd = open("/tmp/extents", O_RDWR | O_CREAT | O_EXCL, 0600);
    assert(fd >= 0 && ftruncate(fd, 16384) == 0);
    assert(pwrite(fd, "A", 1, 4097) == 1 && pwrite(fd, "B", 1, 8195) == 1);
    assert(fsync(fd) == 0);
    assert(lseek(fd, 7, SEEK_HOLE) == 7 && lseek(fd, 7, SEEK_DATA) == 4096);
    assert(lseek(fd, 4096, SEEK_HOLE) == 12288 && lseek(fd, 4099, SEEK_DATA) == 4099);
    assert(ftruncate(fd, 4096) == 0 && ftruncate(fd, 16384) == 0 && fsync(fd) == 0);
    assert(lseek(fd, 0, SEEK_DATA) == -1 && errno == ENXIO);
    assert(close(fd) == 0);
}

static volatile sig_atomic_t signals;
static void on_limit(int sig) {
    if (sig == SIGXFSZ)
        signals++;
}

static void limits(const char *dir) {
    assert(chdir(dir) == 0);
    int fd = open("limit", O_RDWR | O_CREAT | O_EXCL, 0600);
    assert(fd >= 0 && write(fd, "123", 3) == 3);
    assert(signal(SIGXFSZ, on_limit) != SIG_ERR);
    struct rlimit old, lim;
    assert(getrlimit(RLIMIT_FSIZE, &old) == 0);
    lim = old;
    lim.rlim_cur = 5;
    signals = 0;
    assert(setrlimit(RLIMIT_FSIZE, &lim) == 0);
    assert(syscall(SYS_pwritev2, fd, parts, 2, 0, 0, APPEND) == 2 && signals == 0);
    assert(lseek(fd, 0, SEEK_CUR) == 3);
    assert(write(fd, "abcd", 4) == 2 && signals == 0);
    assert(writev(fd, parts, 2) == -1 && errno == EFBIG && signals == 1);
    assert(pwrite(fd, "z", 1, 5) == -1 && errno == EFBIG && signals == 2);
    assert(ftruncate(fd, 6) == -1 && errno == EFBIG && signals == 3);
    assert(write(fd, "", 0) == 0 && signals == 3);
    assert(ftruncate(fd, 4) == 0 && lseek(fd, 4, SEEK_SET) == 4);
    assert(writev(fd, parts, 2) == 1 && signals == 3);
    char buf[8];
    assert(pread(fd, buf, sizeof(buf), 0) == 5 && !memcmp(buf, "123aa", 5));
    assert(setrlimit(RLIMIT_FSIZE, &old) == 0 && close(fd) == 0);
}

int main(int argc, char **argv) {
    alarm(20);
    records(AF_UNIX, SOCK_DGRAM);
    records(AF_UNIX, SOCK_SEQPACKET);
    records(AF_INET, SOCK_DGRAM);
    pipes();
    counters();
    flags_and_links("/tmp");
    flags_and_links("/dev/shm");
    holes();
    if (argc == 2 && !strcmp(argv[1], "--staged"))
        staged_extents();
    limits("/tmp");
    limits("/dev/shm");
    puts("VECTORED_IO_EDGES_OK");
    return 0;
}
