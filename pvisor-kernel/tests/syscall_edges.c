// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <arpa/inet.h>
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static void check_file(void) {
    char name[] = "/tmp/edges-XXXXXX";
    int fd = mkstemp(name);
    assert(fd >= 0);
    int path = open(name, O_PATH);
    assert(path >= 0);
    assert(syscall(SYS_fchown, fd, -1, -1) == 0);
    assert(syscall(SYS_fchown, path, -1, -1) == -1 && errno == EBADF);
    assert(syscall(SYS_fchown, -1, -1, -1) == -1 && errno == EBADF);
    assert(syscall(SYS_fchownat, path, "", -1, -1, AT_EMPTY_PATH) == 0);
    assert(unlink(name) == 0);
    assert(syscall(SYS_fchownat, AT_FDCWD, name, -1, -1, 0) == -1 && errno == ENOENT);
    assert(syscall(SYS_umount2, name, 0x40000000) == -1 && errno == EINVAL);

    int count = 99;
    assert(ioctl(path, FIONREAD, &count) == -1 && errno == EBADF && count == 99);
    assert(write(fd, "abc", 3) == 3);
    assert(ioctl(fd, FIONREAD, &count) == 0 && count == 0);
    int copy = dup(fd);
    assert(copy >= 0 && lseek(copy, 1, SEEK_SET) == 1);
    assert(ioctl(fd, FIONREAD, &count) == 0 && count == 2);
    assert(lseek(fd, 0, SEEK_CUR) == 1);
    assert(ftruncate(fd, 0) == 0);
    assert(ioctl(copy, FIONREAD, &count) == 0 && count == -1);
    assert(ioctl(fd, FIONREAD, NULL) == -1 && errno == EFAULT);
    assert(fcntl(copy, F_SETFL, O_APPEND) == 0);
    assert(ftruncate(fd, 3) == 0 && ftruncate(fd, 3) == 0);
    assert(ftruncate(fd, 1) == 0 && lseek(copy, 0, SEEK_CUR) == 1);
    assert(write(copy, "z", 1) == 1);
    char data[3];
    assert(pread(fd, data, sizeof(data), 0) == 2 && data[0] == 0 && data[1] == 'z');
    assert(close(copy) == 0 && close(path) == 0 && close(fd) == 0);

    int p[2];
    assert(pipe(p) == 0 && write(p[1], "z", 1) == 1);
    assert(ioctl(p[0], FIONREAD, &count) == 0 && count == 1);
    assert(close(p[0]) == 0 && close(p[1]) == 0);
}

static void check_affinity(void) {
    uint64_t mask[2] = {UINT64_MAX, UINT64_MAX};
    const size_t invalid[] = {0, 1, 7, 9, 15};
    for (size_t i = 0; i < sizeof(invalid) / sizeof(invalid[0]); ++i) {
        assert(syscall(SYS_sched_getaffinity, 0, invalid[i], mask) == -1 && errno == EINVAL);
        assert(mask[0] == UINT64_MAX && mask[1] == UINT64_MAX);
    }
    assert(syscall(SYS_sched_getaffinity, 0, sizeof(mask), mask) == 8);
    assert(mask[0] != 0 && mask[1] == UINT64_MAX);
}

static void check_unix_queue(int type) {
    int pair[2], available = -1;
    assert(socketpair(AF_UNIX, type | SOCK_NONBLOCK, 0, pair) == 0);
    assert(ioctl(pair[1], FIONREAD, &available) == 0 && available == 0);
    assert(write(pair[0], "one", 3) == 3 && write(pair[0], "two!", 4) == 4);
    assert(ioctl(pair[1], FIONREAD, NULL) == -1 && errno == EFAULT);
    assert(ioctl(pair[1], FIONREAD, &available) == 0);
    assert(available == (type == SOCK_DGRAM ? 3 : 7));
    char byte;
    assert(read(pair[1], &byte, 1) == 1 && byte == 'o');
    assert(ioctl(pair[1], FIONREAD, &available) == 0);
    assert(available == (type == SOCK_STREAM ? 6 : 4));
    assert(close(pair[0]) == 0);
    assert(ioctl(pair[1], FIONREAD, &available) == 0);
    assert(available == (type == SOCK_STREAM ? 6 : 4));
    assert(close(pair[1]) == 0);
}

static void check_network(void) {
    check_unix_queue(SOCK_STREAM);
    check_unix_queue(SOCK_DGRAM);
    check_unix_queue(SOCK_SEQPACKET);
    int pair[2] = {-1, -1};
    assert(socket(-1, SOCK_STREAM, 0) == -1 && errno == EAFNOSUPPORT);
    assert(socket(AF_INET, SOCK_STREAM | 0x40000000, 0) == -1 && errno == EINVAL);
    assert(socketpair(AF_INET, SOCK_STREAM, 0, pair) == -1 && errno == EOPNOTSUPP);
    assert(socketpair(AF_UNIX, SOCK_STREAM | 0x40000000, 0, pair) == -1 && errno == EINVAL);
    for (int i = 0; i < 2; ++i)
        assert(fcntl(pair[i], F_GETFD) == -1 && errno == EBADF);
    assert(connect(-1, NULL, 0) == -1 && errno == EBADF);

    int server = socket(AF_INET, SOCK_STREAM, 0);
    assert(server >= 0 && listen(server, 4) == 0);
    struct sockaddr_in addr = {0};
    socklen_t len = sizeof(addr);
    assert(getsockname(server, (struct sockaddr *)&addr, &len) == 0);
    assert(addr.sin_addr.s_addr == htonl(INADDR_ANY) && addr.sin_port != 0);
    assert(listen(server, 4) == 0);
    int client = socket(AF_INET, SOCK_STREAM, 0);
    assert(client >= 0);
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    assert(connect(client, (struct sockaddr *)&addr, len) == 0);
    int peer = accept(server, NULL, NULL);
    char byte;
    assert(peer >= 0 && write(client, "x", 1) == 1);
    assert(read(peer, &byte, 1) == 1 && byte == 'x');
    assert(close(peer) == 0 && close(client) == 0 && close(server) == 0);
}

int main(void) {
    alarm(10);
    check_file();
    check_affinity();
    check_network();
    puts("SYSCALL_EDGES_OK");
    return 0;
}
