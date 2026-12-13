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
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int lowest_free_fd(int source) {
    int fd = dup(source);
    assert(fd >= 0 && close(fd) == 0);
    return fd;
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
    check_pipe(stable, read_only);
    check_socketpair(stable, read_only);
    check_pidfd(stable, read_only);
    assert(fcntl(stable, F_GETFD) == FD_CLOEXEC && close(stable) == 0);
    assert(munmap(read_only, page_size) == 0);
    puts("FD_PUBLICATION_OK");
}
