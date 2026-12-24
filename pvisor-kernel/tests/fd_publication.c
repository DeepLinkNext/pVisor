// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int lowest_free_fd(int source) {
    int fd = dup(source);
    assert(fd >= 0 && close(fd) == 0);
    return fd;
}

static void check_sparse_dup(int stable) {
    struct rlimit limit;
    assert(getrlimit(RLIMIT_NOFILE, &limit) == 0 && limit.rlim_cur >= 512);
    struct rlimit small = {.rlim_cur = 512, .rlim_max = limit.rlim_max};
    assert(setrlimit(RLIMIT_NOFILE, &small) == 0);
    int low = lowest_free_fd(stable);
    int high = 511;
    assert(fcntl(stable, F_DUPFD, high + 1) == -1 && errno == EINVAL);
    assert(fcntl(stable, F_DUPFD_CLOEXEC, high) == high);
    assert(fcntl(stable, F_DUPFD, high) == -1 && errno == EMFILE);
    assert(dup2(stable, high) == high);
    assert(fcntl(high, F_GETFD) == 0);
    assert(dup(stable) == low);
    assert(close(low) == 0 && close(high) == 0);
    assert(lowest_free_fd(stable) == low);
    assert(setrlimit(RLIMIT_NOFILE, &limit) == 0);
}

static void check_nofile(int stable) {
    char path[] = "/tmp/fd-limit-XXXXXX";
    int file = mkstemp(path);
    assert(file >= 0 && write(file, "x", 1) == 1);
    struct rlimit saved;
    assert(getrlimit(RLIMIT_NOFILE, &saved) == 0);
    int next = lowest_free_fd(stable);
    struct rlimit small = {.rlim_cur = next + 1, .rlim_max = saved.rlim_max};
    assert(setrlimit(RLIMIT_NOFILE, &small) == 0);
    int pair[2] = {-1, -1};
    assert(pipe2(pair, 0) == -1 && errno == EMFILE);
    assert(socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == -1 && errno == EMFILE);
    assert(pair[0] == -1 && pair[1] == -1);
    assert(open("/dev/null", O_RDONLY) == next);
    assert(eventfd(0, 0) == -1 && errno == EMFILE);
    assert(socket(AF_UNIX, SOCK_STREAM, 0) == -1 && errno == EMFILE);
    assert(open(path, O_WRONLY | O_TRUNC) == -1 && errno == EMFILE);
    char byte;
    assert(pread(file, &byte, 1, 0) == 1 && byte == 'x');
    assert(unlink(path) == 0);
    assert(open(path, O_WRONLY | O_CREAT, 0600) == -1 && errno == EMFILE);
    assert(access(path, F_OK) == -1 && errno == ENOENT);
    small.rlim_cur = next;
    assert(setrlimit(RLIMIT_NOFILE, &small) == 0);
    assert(fcntl(next, F_GETFD) == 0 && close(next) == 0);
    assert(dup(stable) == -1 && errno == EMFILE);
    assert(setrlimit(RLIMIT_NOFILE, &saved) == 0);
    assert(lowest_free_fd(stable) == next && close(file) == 0);
}

static void check_rights(int stable, int count, int slots, int flags) {
    int pair[2];
    assert(socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == 0);
    int files[253];
    assert(count <= 253 && slots <= count);
    for (int i = 0; i < count; ++i) files[i] = stable;
    size_t bytes = count * sizeof(int);
    union {
        struct cmsghdr align;
        char bytes[CMSG_SPACE(sizeof(files))];
    } control = {0};
    char byte = 'a';
    struct iovec iov = {.iov_base = &byte, .iov_len = 1};
    struct msghdr msg = {.msg_iov = &iov, .msg_iovlen = 1,
                         .msg_control = control.bytes, .msg_controllen = CMSG_SPACE(bytes)};
    struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
    c->cmsg_level = SOL_SOCKET;
    c->cmsg_type = SCM_RIGHTS;
    c->cmsg_len = CMSG_LEN(bytes);
    memcpy(CMSG_DATA(c), files, bytes);
    assert(sendmsg(pair[0], &msg, 0) == 1);
    struct rlimit saved;
    assert(getrlimit(RLIMIT_NOFILE, &saved) == 0);
    int next = lowest_free_fd(stable);
    struct rlimit small = {.rlim_cur = next + slots, .rlim_max = saved.rlim_max};
    if (slots < count)
        assert(setrlimit(RLIMIT_NOFILE, &small) == 0);
    byte = 0;
    memset(&control, 0, sizeof(control));
    assert(recvmsg(pair[1], &msg, flags) == 1 && byte == 'a');
    assert(setrlimit(RLIMIT_NOFILE, &saved) == 0);
    assert(!!(msg.msg_flags & MSG_CTRUNC) == (slots < count));
    c = CMSG_FIRSTHDR(&msg);
    if (slots == 0) {
        assert(!c && msg.msg_controllen == 0);
    } else {
        assert(c && c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS);
        assert(c->cmsg_len == CMSG_LEN(slots * sizeof(int)));
        memcpy(files, CMSG_DATA(c), slots * sizeof(int));
        for (int i = 0; i < slots; ++i) {
            assert(fcntl(files[i], F_GETFD) == (flags ? FD_CLOEXEC : 0));
            assert(close(files[i]) == 0);
        }
    }
    assert(lowest_free_fd(stable) == next);
    assert(close(pair[0]) == 0 && close(pair[1]) == 0);
}

static void check_pipe(int stable, int *read_only) {
    int expected = lowest_free_fd(stable);
    assert(syscall(SYS_pipe2, read_only, O_CLOEXEC) == -1 && errno == EFAULT);
    assert(read_only[0] == -1 && read_only[1] == -1);

    int ends[2];
    assert(pipe2(ends, O_CLOEXEC) == 0 && ends[0] == expected);
    assert(fcntl(ends[0], F_GETFD) == FD_CLOEXEC && fcntl(ends[1], F_GETFD) == FD_CLOEXEC);
    char byte;
    assert(write(ends[1], "!", 1) == 1 && read(ends[0], &byte, 1) == 1 && byte == '!');
    assert(close(ends[0]) == 0 && close(ends[1]) == 0);
}

static void check_pidfd(int stable, int *read_only) {
    int expected = lowest_free_fd(stable);
    struct clone_args args = {
        .flags = CLONE_PIDFD,
        .pidfd = (uintptr_t)read_only,
        .exit_signal = SIGCHLD,
    };
    long pid = syscall(SYS_clone3, &args, sizeof(args));
    if (pid == 0)
        _exit(1);
    assert(pid == -1 && errno == EFAULT && *read_only == -1);
    assert(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);

    int pidfd = -1;
    args.pidfd = (uintptr_t)&pidfd;
    pid = syscall(SYS_clone3, &args, sizeof(args));
    if (pid == 0)
        _exit(0);
    assert(pid > 0 && pidfd == expected && fcntl(pidfd, F_GETFD) == FD_CLOEXEC);
    int status;
    assert(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(close(pidfd) == 0);
}

static void check_socketpair(int stable, int *read_only) {
    int expected = lowest_free_fd(stable);
    int type = SOCK_STREAM | SOCK_CLOEXEC;
    assert(syscall(SYS_socketpair, AF_UNIX, type, 0, read_only) == -1 && errno == EFAULT);
    assert(read_only[0] == -1 && read_only[1] == -1);

    int ends[2];
    assert(socketpair(AF_UNIX, type, 0, ends) == 0 && ends[0] == expected);
    assert(fcntl(ends[0], F_GETFD) == FD_CLOEXEC && fcntl(ends[1], F_GETFD) == FD_CLOEXEC);
    char byte;
    assert(write(ends[0], "!", 1) == 1 && read(ends[1], &byte, 1) == 1 && byte == '!');
    assert(close(ends[0]) == 0 && close(ends[1]) == 0);
}

int main(void) {
    long page_size = sysconf(_SC_PAGESIZE);
    assert(page_size > 0);
    int *read_only =
        mmap(NULL, page_size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(read_only != MAP_FAILED);
    read_only[0] = read_only[1] = -1;
    assert(mprotect(read_only, page_size, PROT_READ) == 0);
    int stable = open("/dev/null", O_RDONLY | O_CLOEXEC);
    assert(stable >= 0);
    check_sparse_dup(stable);
    check_nofile(stable);
    check_rights(stable, 2, 0, 0);
    check_rights(stable, 2, 1, MSG_CMSG_CLOEXEC);
    check_rights(stable, 2, 2, 0);
    check_rights(stable, 2, 2, MSG_CMSG_CLOEXEC);
    check_rights(stable, 253, 127, MSG_CMSG_CLOEXEC);
    check_rights(stable, 253, 253, 0);
    check_pipe(stable, read_only);
    check_socketpair(stable, read_only);
    check_pidfd(stable, read_only);
    assert(fcntl(stable, F_GETFD) == FD_CLOEXEC && close(stable) == 0);
    assert(munmap(read_only, page_size) == 0);
    puts("FD_PUBLICATION_OK");
}
