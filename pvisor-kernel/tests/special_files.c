// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/signalfd.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static void link_size(const char *name, off_t size) {
    struct stat st;
    assert(lstat(name, &st) == 0 && S_ISLNK(st.st_mode) && st.st_size == size);
}

static void target(const char *name, const char *expected) {
    char buf[128];
    ssize_t n = readlink(name, buf, sizeof(buf));
    assert(n == (ssize_t)strlen(expected) && !memcmp(buf, expected, n));
}

static void numeric(const char *dir, long id) {
    char path[128];
    struct stat st;
    snprintf(path, sizeof(path), "%s/%ld", dir, id);
    assert(lstat(path, &st) == 0);
    const char *prefix[] = {"0", "+"};
    for (int i = 0; i < 2; i++) {
        snprintf(path, sizeof(path), "%s/%s%ld", dir, prefix[i], id);
        assert(lstat(path, &st) == -1 && errno == ENOENT);
    }
}

static void proc_paths(void) {
    int saved = open(".", O_RDONLY | O_DIRECTORY);
    assert(saved >= 0);
    numeric("/proc", getpid());
    numeric("/proc/self/task", syscall(SYS_gettid));
    numeric("/proc/self/fd", saved);
    numeric("/proc/self/fdinfo", saved);
    char path[64];
    snprintf(path, sizeof(path), "/proc/self/fd/%d", saved);
    link_size(path, 64);
    link_size("/proc/self", 0);
    link_size("/proc/self/exe", 0);
    link_size("/proc/self/cwd", 0);
    link_size("/proc/self/root", 0);
    assert(chdir("/") == 0);
    target("/proc/self/cwd", "/");
    assert(chdir("/proc/self/root/proc") == 0);
    target("/proc/self/cwd", "/proc");
    target("/proc/thread-self/cwd", "/proc");
    assert(chdir("/proc/self/cwd") == 0);
    assert(fchdir(saved) == 0 && close(saved) == 0);
    link_size("/proc/mounts", 11);
    target("/proc/mounts", "self/mounts");
    link_size("/proc/net", 8);
    target("/proc/net", "self/net");
    struct stat a, b;
    assert(stat("/proc/net/tcp", &a) == 0 && stat("/proc/self/net/tcp", &b) == 0);
    assert(a.st_dev == b.st_dev && a.st_ino == b.st_ino);
}

static void uuid(const char *path, int stable) {
    char first[38], second[38];
    int fd = open(path, O_RDONLY);
    assert(fd >= 0 && read(fd, first, sizeof(first)) == 37 && first[36] == '\n');
    assert(read(fd, second, sizeof(second)) == 0);
    assert(lseek(fd, 0, SEEK_SET) == 0);
    assert(read(fd, second, sizeof(second)) == 37 && second[36] == '\n');
    assert((memcmp(first, second, 36) == 0) == stable);
    assert(close(fd) == 0);
}

static void sysfs(long page) {
    int fd = open("/sys/class/mem/null/dev", O_RDONLY);
    struct stat st;
    assert(fd >= 0 && fstat(fd, &st) == 0);
    assert(st.st_size == page && st.st_blksize == page && st.st_blocks == 0);
    assert(lseek(fd, 0, SEEK_END) == page);
    char buf[8];
    assert(pread(fd, buf, sizeof(buf), 0) == 4 && !memcmp(buf, "1:3\n", 4));
    assert(close(fd) == 0);
}

static void device(const char *path, int zero, int random, long page) {
    int fd = open(path, O_RDONLY);
    assert(fd >= 0);
    short all = POLLIN | POLLRDNORM | POLLOUT | POLLWRNORM;
    struct pollfd p = {.fd = fd, .events = all};
    assert(poll(&p, 1, 0) == 1);
    assert(p.revents == (random ? POLLIN | POLLRDNORM : all));
    if (!zero) {
        assert(mmap(NULL, page, PROT_READ, MAP_PRIVATE, fd, 0) == MAP_FAILED);
        assert(errno == ENODEV);
    } else {
        assert(mmap(NULL, page, PROT_WRITE, MAP_SHARED, fd, 0) == MAP_FAILED);
        assert(errno == EACCES);
    }
    assert(close(fd) == 0);
}

static void zero_maps(long page) {
    int fd = open("/dev/zero", O_RDWR);
    assert(fd >= 0);
    int rw = PROT_READ | PROT_WRITE;
    unsigned char *priv = mmap(NULL, page, rw, MAP_PRIVATE, fd, 0);
    unsigned char *shared = mmap(NULL, 2 * page, rw, MAP_SHARED, fd, page);
    unsigned char *other = mmap(NULL, 2 * page, rw, MAP_SHARED, fd, page);
    assert(priv != MAP_FAILED && shared != MAP_FAILED && other != MAP_FAILED);
    assert(close(fd) == 0);
    assert(priv[0] == 0 && shared[0] == 0);
    priv[0] = 1;
    shared[0] = 2;
    pid_t pid = fork();
    assert(pid >= 0);
    if (!pid) {
        assert(priv[0] == 1 && shared[0] == 2);
        priv[0] = 3;
        shared[0] = 4;
        _exit(0);
    }
    int status;
    assert(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(priv[0] == 1 && shared[0] == 4 && other[0] == 0);
    pid = fork();
    assert(pid >= 0);
    if (!pid)
        _exit(((volatile unsigned char *)shared)[page]);
    assert(waitpid(pid, &status, 0) == pid && WIFSIGNALED(status) && WTERMSIG(status) == SIGBUS);
    assert(munmap(priv, page) == 0 && munmap(shared, 2 * page) == 0 && munmap(other, 2 * page) == 0);
}

static void signal_mask_update(int flags) {
    sigset_t mask, saved;
    assert(sigemptyset(&mask) == 0 && sigaddset(&mask, SIGUSR1) == 0);
    int fd = signalfd(-1, &mask, flags);
    assert(fd >= 0);
    int alias = dup(fd);
    assert(alias >= 0);
    assert(sigaddset(&mask, SIGUSR2) == 0);
    assert(sigprocmask(SIG_BLOCK, &mask, &saved) == 0);
    int update_flags = flags ^ (SFD_NONBLOCK | SFD_CLOEXEC);
    assert(signalfd(alias, &mask, update_flags) == alias);
    assert((fcntl(fd, F_GETFL) & O_NONBLOCK) == (flags & SFD_NONBLOCK));
    assert(fcntl(fd, F_GETFD) == ((flags & SFD_CLOEXEC) ? FD_CLOEXEC : 0));
    assert(fcntl(alias, F_GETFD) == 0);
    assert(raise(SIGUSR2) == 0);
    struct signalfd_siginfo info;
    assert(read(fd, &info, sizeof(info)) == (ssize_t)sizeof(info));
    assert(info.ssi_signo == SIGUSR2);
    assert(close(alias) == 0 && close(fd) == 0);
    assert(sigprocmask(SIG_SETMASK, &saved, NULL) == 0);
}

int main(void) {
    alarm(20);
    signal_mask_update(0);
    signal_mask_update(SFD_NONBLOCK | SFD_CLOEXEC);
    long page = sysconf(_SC_PAGESIZE);
    assert(page > 0);
    proc_paths();
    uuid("/proc/sys/kernel/random/uuid", 0);
    uuid("/proc/sys/kernel/random/boot_id", 1);
    sysfs(page);
    device("/dev/null", 0, 0, page);
    device("/dev/full", 0, 0, page);
    device("/dev/zero", 1, 0, page);
    device("/dev/random", 0, 1, page);
    device("/dev/urandom", 0, 0, page);
    zero_maps(page);
    puts("SPECIAL_FILES_OK");
    return 0;
}
