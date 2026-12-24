// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static void batch(void) {
    int pair[2];
    assert(socketpair(AF_UNIX, SOCK_DGRAM, 0, pair) == 0);
    char data[3][8] = {0};
    struct iovec iov[3];
    struct mmsghdr msgs[3] = {0};
    for (int i = 0; i < 3; ++i) {
        iov[i] = (struct iovec){data[i], sizeof(data[i])};
        msgs[i].msg_hdr.msg_iov = &iov[i];
        msgs[i].msg_hdr.msg_iovlen = 1;
        msgs[i].msg_len = 99;
    }
    struct timespec timeout = {.tv_nsec = -1};
    assert(syscall(SYS_recvmmsg, -1, msgs, 1, MSG_DONTWAIT, &timeout) == -1 && errno == EINVAL);
    assert(syscall(SYS_recvmmsg, -1, msgs, 0, 0, NULL) == -1 && errno == EBADF);
    assert(syscall(SYS_recvmmsg, pair[1], NULL, 0, 0, NULL) == 0);
    assert(syscall(SYS_recvmmsg, pair[1], msgs, 2, MSG_DONTWAIT, NULL) == -1 && errno == EAGAIN);
    assert(write(pair[0], "a", 1) == 1 && write(pair[0], "b\0c", 3) == 3);
    timeout = (struct timespec){.tv_sec = 1};
    assert(syscall(SYS_recvmmsg, pair[1], msgs, 3, MSG_WAITFORONE, &timeout) == 2);
    assert(timeout.tv_sec == 0 && timeout.tv_nsec > 0);
    assert(msgs[0].msg_len == 1 && data[0][0] == 'a');
    assert(msgs[1].msg_len == 3 && memcmp(data[1], "b\0c", 3) == 0);
    assert(msgs[2].msg_len == 99);
    assert(write(pair[0], "abc", 3) == 3 && write(pair[0], "d", 1) == 1);
    iov[0].iov_len = 2;
    timeout = (struct timespec){0};
    assert(syscall(SYS_recvmmsg, pair[1], msgs, 2, MSG_DONTWAIT, &timeout) == 1);
    assert(msgs[0].msg_len == 2 && (msgs[0].msg_hdr.msg_flags & MSG_TRUNC));
    assert(syscall(SYS_recvmmsg, pair[1], msgs, 1, MSG_DONTWAIT, NULL) == 1);
    assert(msgs[0].msg_len == 1 && data[0][0] == 'd');
    close(pair[0]);
    close(pair[1]);
}

static long copy(int src, off_t *from, int dst, off_t *to, size_t count, unsigned flags) {
    return syscall(SYS_copy_file_range, src, from, dst, to, count, flags);
}

static void cross_fs(void) {
    char a[] = "/tmp/in-XXXXXX", b[] = "/dev/shm/out-XXXXXX";
    int src = mkstemp(a), dst = mkstemp(b);
    assert(src >= 0 && dst >= 0);
    assert(write(src, "x", 1) == 1 && lseek(src, 0, SEEK_SET) == 0);
    assert(copy(src, NULL, dst, NULL, 1, 0) == -1 && errno == EXDEV);
    assert(lseek(src, 0, SEEK_CUR) == 0 && lseek(dst, 0, SEEK_END) == 0);
    close(src);
    close(dst);
    assert(unlink(a) == 0 && unlink(b) == 0);
}

static void files(const char *dir) {
    char a[64], b[64], alias[64];
    snprintf(a, sizeof(a), "%s/in-XXXXXX", dir);
    snprintf(b, sizeof(b), "%s/out-XXXXXX", dir);
    snprintf(alias, sizeof(alias), "%s/alias", dir);
    int src = mkstemp(a), dst = mkstemp(b);
    assert(src >= 0 && dst >= 0);
    char input[9001], output[9001];
    for (size_t i = 0; i < sizeof(input); ++i) input[i] = (char)(i * 13);
    assert(write(src, input, sizeof(input)) == sizeof(input));
    assert(lseek(src, 3, SEEK_SET) == 3);
    assert(syscall(SYS_readahead, src, 0, sizeof(input)) == 0);
    assert(syscall(SYS_sync_file_range, src, 1, 0, 7) == 0);
    assert(syscall(SYS_sync_file_range, src, 0, -1LL, 0) == -1 && errno == EINVAL);
    assert(syscall(SYS_sync_file_range, src, 0, 1, 8) == -1 && errno == EINVAL);
    assert(lseek(src, 0, SEEK_CUR) == 3);
    off_t from = 1, to = 2;
    assert(copy(src, &from, dst, &to, 8200, 0) == 8200);
    assert(from == 8201 && to == 8202);
    assert(lseek(src, 0, SEEK_CUR) == 3 && lseek(dst, 0, SEEK_CUR) == 0);
    assert(pread(dst, output, 8200, 2) == 8200 && memcmp(input + 1, output, 8200) == 0);
    assert(copy(src, NULL, dst, NULL, sizeof(input), 0) == 8998);
    assert(lseek(src, 0, SEEK_CUR) == 9001 && lseek(dst, 0, SEEK_CUR) == 8998);
    assert(copy(src, NULL, dst, NULL, 1, 0) == 0);
    assert(pread(dst, output, sizeof(output), 0) == 8998 && memcmp(output, input + 3, 8998) == 0);
    assert(link(a, alias) == 0);
    int linkfd = open(alias, O_RDWR);
    assert(linkfd >= 0);
    from = 0;
    to = 2;
    assert(copy(src, &from, linkfd, &to, 4, 0) == -1 && errno == EINVAL);
    assert(from == 0 && to == 2);
    to = 8;
    assert(copy(src, &from, linkfd, &to, 3, 0) == 3);
    assert(pread(src, output, 3, 8) == 3 && memcmp(output, input, 3) == 0);
    assert(copy(src, &from, dst, &to, 1, 1) == -1 && errno == EINVAL);
    assert(fcntl(dst, F_SETFL, O_APPEND) == 0);
    assert(copy(src, &from, dst, &to, 1, 0) == -1 && errno == EBADF);
    assert(from == 3 && to == 11);
    close(linkfd);
    close(src);
    close(dst);
    assert(unlink(alias) == 0 && unlink(a) == 0 && unlink(b) == 0);
}

int main(void) {
    alarm(12);
    batch();
    int pipefd[2];
    assert(pipe(pipefd) == 0);
    assert(syscall(SYS_readahead, pipefd[0], 0, 1) == -1 && errno == EINVAL);
    assert(syscall(SYS_readahead, pipefd[1], 0, 1) == -1 && errno == EBADF);
    assert(syscall(SYS_sync_file_range, pipefd[0], 0, 0, 0) == -1 && errno == ESPIPE);
    close(pipefd[0]);
    close(pipefd[1]);
    files("/dev/shm");
    files("/tmp");
    cross_fs();
    puts("IO_EDGES_OK");
    return 0;
}
