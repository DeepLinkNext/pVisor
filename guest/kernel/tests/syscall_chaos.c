// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/capability.h>
#include <linux/openat2.h>
#include <linux/sched.h>
#include <netinet/in.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/file.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/sem.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <sys/uio.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef __aarch64__
#error "This probe follows the Linux 6.12 arm64 syscall table"
#endif
#ifndef SYS_listmount
#define SYS_listmount 458
#endif

#define REQUIRE(ok) do { if (!(ok)) { perror(#ok); _exit(120); } } while (0)
#define CALL(name, ...) case SYS_##name: return syscall(nr, __VA_ARGS__)
#define PICK(normal, edge, invalid) (mode == 0 ? (normal) : mode == 1 ? (edge) : (invalid))

static volatile sig_atomic_t caught;

static void handler(int sig) {
    caught = sig;
}

static long positive(long value) {
    return value < 0 ? value : value > 0;
}

static long files(int nr, int mode, unsigned nonce, long *state) {
    int file = open("file", O_CREAT | O_EXCL | O_RDWR, 0600);
    REQUIRE(file >= 0 && write(file, "abcd", 4) == 4 && lseek(file, 0, SEEK_SET) == 0);
    REQUIRE(symlink("file", "link") == 0);
    if (nonce & 1) {
        int copy = dup(file);
        REQUIRE(copy >= 0 && close(file) == 0);
        file = copy;
    }
    REQUIRE(lseek(file, (nonce >> 1) % 6, SEEK_SET) >= 0);
    int fd = mode == 2 ? -1 : file;
    int dir = AT_FDCWD;
    const char *path = PICK("file", "link", "absent");
    const char *dest = PICK("new", "file", "absent/x");
    const char *attr = "user.chaos";
    char buf[512] = {0};
    struct stat st = {0};
    struct iovec vec = {buf, 3};
    size_t len = PICK(1 + nonce % 8, 0, 4);
    long offset = PICK(nonce % 4, 4, -1);
    int flags = PICK(0, AT_SYMLINK_NOFOLLOW, 0x40000000);
    long result;
    switch (nr) {
    CALL(setxattr, path, attr, "v", 1, 0);
    CALL(lsetxattr, path, attr, "v", 1, 0);
    CALL(fsetxattr, fd, attr, "v", 1, mode == 1 ? 2 : 0);
    CALL(getxattr, path, attr, buf, sizeof(buf));
    CALL(lgetxattr, path, attr, buf, sizeof(buf));
    CALL(fgetxattr, fd, attr, buf, len);
    CALL(listxattr, path, buf, sizeof(buf));
    CALL(llistxattr, path, buf, sizeof(buf));
    CALL(flistxattr, fd, buf, len);
    CALL(removexattr, path, attr);
    CALL(lremovexattr, path, attr);
    CALL(fremovexattr, fd, attr);
    CALL(dup, fd);
    CALL(dup3, fd, mode == 1 ? fd : 42, O_CLOEXEC);
    CALL(fcntl, fd, PICK(F_GETFD, F_DUPFD_CLOEXEC, F_GETFL), 16);
    case SYS_ioctl: {
        int available = 0;
        long rc = syscall(nr, fd, FIONREAD, &available);
        if (!rc) *state = available;
        return rc;
    }
    CALL(flock, fd, PICK(LOCK_EX, LOCK_SH, LOCK_UN) | LOCK_NB);
    CALL(mknodat, dir, dest, S_IFIFO | 0600, 0);
    CALL(mkdirat, dir, dest, 0700);
    CALL(unlinkat, dir, path, 0);
    CALL(symlinkat, "file", dir, dest);
    CALL(linkat, dir, path, dir, dest, 0);
    CALL(renameat, dir, "file", dir, dest);
    CALL(renameat2, dir, "file", dir, dest, PICK(0, 1, 3));
    CALL(statfs, path, buf);
    CALL(fstatfs, fd, buf);
    case SYS_truncate:
    case SYS_ftruncate:
    case SYS_fallocate:
        if (nr == SYS_truncate) result = syscall(nr, "file", offset);
        else if (nr == SYS_ftruncate) result = syscall(nr, file, offset);
        else result = syscall(nr, file, 0, 0, PICK(16, 0, -1));
        {
            int error = errno;
            REQUIRE(fstat(file, &st) == 0);
            *state = st.st_size;
            errno = error;
        }
        return result;
    CALL(faccessat, dir, path, R_OK);
    CALL(faccessat2, dir, path, R_OK, flags);
    CALL(chdir, PICK(".", "file", "absent"));
    case SYS_fchdir: {
        int d = open(".", O_DIRECTORY);
        REQUIRE(d >= 0);
        return syscall(nr, PICK(d, file, -1));
    }
    CALL(fchmod, fd, nonce & 0777);
    CALL(fchmodat, dir, path, 0640);
    CALL(fchmodat2, dir, path, 0640, flags);
    CALL(fchownat, dir, path, -1, -1, mode == 2 ? 0 : flags);
    CALL(fchown, fd, -1, -1);
    CALL(openat, dir, path, PICK(O_RDONLY, O_NOFOLLOW, O_DIRECTORY), 0);
    case SYS_openat2: {
        struct open_how how = {.flags = O_RDONLY, .resolve = PICK(RESOLVE_BENEATH,
                                RESOLVE_NO_SYMLINKS, RESOLVE_BENEATH)};
        return syscall(nr, dir, mode == 2 ? "../file" : path, &how, sizeof(how));
    }
    CALL(close, fd);
    case SYS_getdents64: {
        int d = open(".", O_DIRECTORY);
        REQUIRE(d >= 0);
        return syscall(nr, PICK(d, d, file), buf, mode == 1 ? 1 : sizeof(buf));
    }
    CALL(lseek, file, offset, SEEK_SET);
    case SYS_read:
    case SYS_pread64:
    case SYS_readlinkat:
    case SYS_readv:
    case SYS_preadv:
    case SYS_preadv2:
        if (nr == SYS_readlinkat) result = syscall(nr, dir, PICK("link", "file", "absent"), buf, 8);
        else if (nr == SYS_read || nr == SYS_pread64) result = syscall(nr, fd, buf, len, offset);
        else result = syscall(nr, fd, &vec, mode == 1 ? 0 : 1, offset, 0, 0);
        for (long i = 0; i < result; ++i) *state = *state * 257 + buf[i];
        return result;
    case SYS_write:
    case SYS_pwrite64:
    case SYS_writev:
    case SYS_pwritev:
    case SYS_pwritev2: {
        memset(buf, 'X', sizeof(buf));
        if (nr == SYS_write || nr == SYS_pwrite64) result = syscall(nr, fd, buf, len, offset);
        else result = syscall(nr, fd, &vec, mode == 1 ? 0 : 1, offset, 0, 0);
        int error = errno;
        ssize_t count = pread(file, buf, sizeof(buf), 0);
        REQUIRE(count >= 0);
        uint32_t hash = 0;
        for (ssize_t i = 0; i < count; ++i) hash = hash * 257 + buf[i];
        *state = hash;
        errno = error;
        return result;
    }
    case SYS_sendfile: {
        int p[2];
        REQUIRE(pipe2(p, O_NONBLOCK) == 0);
        return syscall(nr, p[1], fd, NULL, len);
    }
    case SYS_newfstatat:
    case SYS_fstat:
        result = nr == SYS_fstat ? syscall(nr, fd, &st) : syscall(nr, dir, path, &st, flags);
        if (!result) *state = st.st_mode;
        return result;
    CALL(statx, dir, path, flags, 0x7ff, buf);
    CALL(fsync, fd);
    CALL(fdatasync, fd);
    CALL(syncfs, fd);
    CALL(sync_file_range, fd, 0, len, 0);
    CALL(utimensat, dir, path, NULL, flags);
    CALL(fadvise64, file, 0, len, PICK(POSIX_FADV_NORMAL, POSIX_FADV_DONTNEED, 99));
    CALL(readahead, fd, 0, len);
    CALL(copy_file_range, fd, NULL, file, NULL, len, 0);
    default: _exit(121);
    }
}

static long sockets(int nr, int mode, unsigned nonce, long *state) {
    int pair[2], yes = 1;
    int type = PICK(SOCK_STREAM, SOCK_DGRAM, SOCK_STREAM) | SOCK_NONBLOCK;
    struct sockaddr_in addr = {.sin_family = AF_INET,
                               .sin_addr.s_addr = htonl(mode == 1 ? INADDR_ANY : INADDR_LOOPBACK)};
    socklen_t size = sizeof(addr);
    if (nr == SYS_socket) return syscall(nr, mode == 2 ? -1 : AF_INET, type, 0);
    if (nr == SYS_socketpair) return syscall(nr, mode == 2 ? AF_INET : AF_UNIX, type, 0, pair);
    if (nr == SYS_bind || nr == SYS_listen || nr == SYS_accept ||
        nr == SYS_accept4 || nr == SYS_connect) {
        int sock = socket(AF_INET, type, 0);
        REQUIRE(sock >= 0);
        int fd = mode == 2 ? -1 : sock;
        if (nr == SYS_listen) {
            if (mode == 0 && (nonce & 1) == 0)
                REQUIRE(bind(sock, (struct sockaddr *)&addr, size) == 0);
            long rc = syscall(nr, fd, nonce % 8);
            if (!rc) {
                REQUIRE(getsockname(sock, (struct sockaddr *)&addr, &size) == 0);
                *state = addr.sin_port != 0;
            }
            return rc;
        }
        if (nr == SYS_accept || nr == SYS_accept4) return syscall(nr, fd, NULL, NULL, SOCK_NONBLOCK);
        if (nr == SYS_connect && mode == 1) {
            addr.sin_port = htons(1024 + nonce % 1024);
            addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        }
        return syscall(nr, fd, &addr, nr == SYS_connect && mode != 1 ? 0 : size);
    }
    REQUIRE(socketpair(AF_UNIX, type, 0, pair) == 0);
    int fd = mode == 2 ? -1 : pair[0];
    char buf[16] = "abc";
    struct iovec vec = {buf, 1 + nonce % 3};
    struct mmsghdr msg = {.msg_hdr = {.msg_iov = &vec, .msg_iovlen = 1}};
    if (nr == SYS_recvfrom || nr == SYS_recvmsg || nr == SYS_recvmmsg) {
        REQUIRE(write(pair[1], "xyz", 3) == 3);
        long rc;
        if (nr == SYS_recvfrom) rc = syscall(nr, fd, buf, vec.iov_len, MSG_DONTWAIT, NULL, NULL);
        else if (nr == SYS_recvmsg) rc = syscall(nr, fd, &msg.msg_hdr, MSG_DONTWAIT);
        else rc = syscall(nr, fd, &msg, 1, MSG_DONTWAIT, NULL);
        if (rc > 0) *state = buf[0];
        return rc;
    }
    switch (nr) {
    CALL(getsockname, fd, &addr, &size);
    CALL(getpeername, fd, &addr, &size);
    CALL(sendto, fd, buf, vec.iov_len, MSG_DONTWAIT, NULL, 0);
    CALL(setsockopt, fd, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof(yes));
    case SYS_getsockopt:
        size = sizeof(yes);
        long rc = syscall(nr, fd, SOL_SOCKET, SO_TYPE, &yes, &size);
        if (!rc) *state = yes;
        return rc;
    CALL(shutdown, fd, nonce % 3);
    CALL(sendmsg, fd, &msg.msg_hdr, MSG_DONTWAIT);
    CALL(sendmmsg, fd, &msg, 1, MSG_DONTWAIT);
    default: _exit(121);
    }
}

static long memory(int nr, int mode, unsigned nonce, long *state) {
    size_t page = sysconf(_SC_PAGESIZE);
    int flags = MAP_PRIVATE | MAP_ANONYMOUS;
    size_t len = PICK(page, 0, page + 1);
    if (nr == SYS_mmap) {
        long rc = syscall(nr, NULL, len, PROT_READ, flags, -1, mode == 2 ? 1 : 0);
        return positive(rc);
    }
    unsigned char *base = mmap(NULL, 2 * page, PROT_READ | PROT_WRITE, flags, -1, 0);
    REQUIRE(base != MAP_FAILED);
    base[(nonce & 1) * page] = 1;
    void *addr = base + (mode == 2);
    unsigned char vec[2] = {0};
    switch (nr) {
    CALL(munmap, addr, len);
    case SYS_mremap:
        return positive(syscall(nr, addr, 2 * page, len, MREMAP_MAYMOVE, NULL));
    CALL(mprotect, addr, len, PROT_READ);
    CALL(msync, addr, len, MS_SYNC);
    CALL(mlock, addr, len);
    CALL(mlock2, addr, len, 0);
    CALL(munlock, addr, len);
    case SYS_mincore: {
        long rc = syscall(nr, addr, mode == 1 ? 0 : 2 * page, vec);
        *state = (vec[0] & 1) | ((vec[1] & 1) << 1);
        return rc;
    }
    case SYS_madvise: {
        long rc = syscall(nr, addr, len, MADV_DONTNEED);
        *state = base[0] | (base[page] << 1);
        return rc;
    }
    default: _exit(121);
    }
}

static long probe(int nr, int mode, unsigned nonce, long *state) {
    if ((nr >= SYS_setxattr && nr <= SYS_fremovexattr) ||
        (nr >= SYS_dup && nr <= SYS_fcntl) || nr == SYS_ioctl ||
        (nr >= SYS_flock && nr <= SYS_renameat) ||
        (nr >= SYS_statfs && nr <= SYS_close && nr != SYS_chroot) ||
        (nr >= SYS_getdents64 && nr <= SYS_sendfile) ||
        (nr >= SYS_readlinkat && nr <= SYS_sync_file_range && nr != SYS_sync) ||
        nr == SYS_utimensat || nr == SYS_readahead || nr == SYS_fadvise64 ||
        nr == SYS_syncfs || nr == SYS_renameat2 || nr == SYS_copy_file_range ||
        nr == SYS_preadv2 || nr == SYS_pwritev2 || nr == SYS_statx ||
        nr == SYS_openat2 || nr == SYS_faccessat2 || nr == SYS_fchmodat2)
        return files(nr, mode, nonce, state);
    if ((nr >= SYS_socket && nr <= SYS_recvmsg) || nr == SYS_accept4 ||
        nr == SYS_recvmmsg || nr == SYS_sendmmsg)
        return sockets(nr, mode, nonce, state);
    if (nr == SYS_mmap || nr == SYS_munmap || nr == SYS_mremap || nr == SYS_mlock2 ||
        (nr >= SYS_mprotect && nr <= SYS_munlock) || nr == SYS_mincore || nr == SYS_madvise)
        return memory(nr, mode, nonce, state);

    uint64_t buf[128] = {0};
    int fds[2], child = getpid();
    int who = PICK(0, child, -1);
    int bad = mode == 2;
    int flags = PICK(0, O_CLOEXEC | O_NONBLOCK, 0x40000000);
    int clock = PICK(CLOCK_MONOTONIC, CLOCK_REALTIME, 999);
    int policy = PICK(SCHED_OTHER, SCHED_FIFO, 999);
    int resource = PICK(RLIMIT_NOFILE, RLIMIT_CORE, 999);
    int which = PICK(0, 1, 99);
    int sig = bad ? 999 : 0;
    int uid = PICK(getuid(), -1U, 65534U);
    size_t masklen = PICK(8, 0, 16);
    uint64_t mask = 0;
    struct timespec ts = {.tv_nsec = PICK(nonce, 0, 1000000000)};
    struct timespec zero = {0};
    struct itimerspec timer = {0};
    struct rlimit limit = {0};
    struct epoll_event event = {.events = EPOLLIN};
    struct clone_args args = {.exit_signal = SIGCHLD};

    switch (nr) {
    CALL(getcwd, buf, PICK(sizeof(buf), 1, 0));
    CALL(eventfd2, nonce, flags);
    CALL(epoll_create1, PICK(0, O_CLOEXEC, O_NONBLOCK));
    case SYS_epoll_ctl:
    case SYS_epoll_pwait:
    case SYS_epoll_pwait2: {
        int ep = epoll_create1(0);
        REQUIRE(ep >= 0 && pipe2(fds, O_NONBLOCK) == 0);
        if (nr == SYS_epoll_ctl)
            return syscall(nr, ep, PICK(EPOLL_CTL_ADD, EPOLL_CTL_DEL, 99), fds[0], &event);
        REQUIRE(epoll_ctl(ep, EPOLL_CTL_ADD, fds[0], &event) == 0);
        if (mode == 0) REQUIRE(write(fds[1], "x", 1) == 1);
        return syscall(nr, ep, &event, bad ? 0 : 1,
                       nr == SYS_epoll_pwait ? NULL : &zero, NULL, 8);
    }
    CALL(inotify_init1, flags);
    case SYS_inotify_add_watch:
    case SYS_inotify_rm_watch: {
        int watch = inotify_init1(IN_NONBLOCK);
        REQUIRE(watch >= 0);
        if (nr == SYS_inotify_add_watch)
            return syscall(nr, watch, bad ? "missing" : ".", mode == 1 ? 0 : IN_CREATE);
        int wd = PICK(inotify_add_watch(watch, ".", IN_CREATE), 0, -1);
        REQUIRE(mode || wd >= 0);
        return syscall(nr, watch, wd);
    }
    CALL(ioprio_set, which + 1, 0, 0);
    CALL(ioprio_get, which + 1, 0);
    CALL(umount2, "missing", flags);
    CALL(mount, "none", "missing", "tmpfs", 0, NULL);
    CALL(pivot_root, "missing", "missing");
    CALL(chroot, "missing");
    CALL(pipe2, fds, flags);
    CALL(pselect6, bad ? -1 : 0, NULL, NULL, NULL, &zero, NULL);
    CALL(ppoll, NULL, bad ? 1 : 0, &zero, NULL, 8);
    CALL(signalfd4, -1, &mask, masklen, O_NONBLOCK);
    case SYS_sync: return syscall(nr);
    CALL(timerfd_create, clock, O_NONBLOCK);
    case SYS_timerfd_settime:
    case SYS_timerfd_gettime: {
        int fd = timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK);
        REQUIRE(fd >= 0);
        if (nr == SYS_timerfd_gettime) return syscall(nr, bad ? -1 : fd, &timer);
        return syscall(nr, fd, flags, &timer, NULL);
    }
    case SYS_capget:
    case SYS_capset: {
        struct __user_cap_header_struct header = {
            .version = mode == 1 ? 0 : _LINUX_CAPABILITY_VERSION_3,
            .pid = bad ? -1 : 0,
        };
        struct __user_cap_data_struct data[2] = {0};
        return syscall(nr, &header, data);
    }
    CALL(personality, 0xffffffffUL);
    CALL(exit, 37);
    CALL(exit_group, 37);
    case SYS_waitid:
    case SYS_wait4: {
        pid_t pid = -1;
        if (!mode) {
            pid = fork();
            REQUIRE(pid >= 0);
            if (!pid) _exit(42);
        }
        if (nr == SYS_waitid) {
            siginfo_t info = {0};
            long rc = syscall(nr, P_ALL, 0, &info, PICK(WEXITED, WNOHANG, -1), NULL);
            if (!rc) *state = info.si_status;
            return rc;
        }
        int status = 0;
        long rc = syscall(nr, pid, &status, PICK(0, WEXITED, -1), NULL);
        if (rc > 0) *state = status;
        return positive(rc);
    }
    case SYS_set_tid_address: return positive(syscall(nr, mode ? NULL : buf));
    CALL(unshare, PICK(0, CLONE_FILES, 0x80));
    CALL(futex, buf, 1, nonce % 4, NULL, NULL, 0);
    CALL(set_robust_list, buf, PICK(24, 0, 25));
    CALL(get_robust_list, who, buf, buf + 1);
    CALL(nanosleep, &ts, NULL);
    CALL(getitimer, which, buf);
    CALL(setitimer, which, buf, NULL);
    CALL(timer_create, clock, NULL, buf);
    case SYS_timer_gettime:
    case SYS_timer_settime:
    case SYS_timer_delete:
    case SYS_timer_getoverrun: {
        int id = -1;
        if (!mode) REQUIRE(syscall(SYS_timer_create, clock, NULL, &id) == 0);
        if (nr == SYS_timer_settime) return syscall(nr, id, flags, &timer, NULL);
        return syscall(nr, id, &timer);
    }
    case SYS_clock_gettime: {
        long rc = syscall(nr, clock, &ts);
        if (!rc) *state = ts.tv_sec >= 0 && ts.tv_nsec >= 0 && ts.tv_nsec < 1000000000;
        return rc;
    }
    CALL(clock_getres, clock, &ts);
    CALL(clock_nanosleep, clock, 0, &ts, NULL);
    CALL(ptrace, -1, 0, NULL, NULL);
    CALL(sched_setparam, who, buf);
    CALL(sched_setscheduler, who, SCHED_OTHER, buf);
    CALL(sched_getscheduler, who);
    CALL(sched_getparam, who, buf);
    case SYS_sched_setaffinity:
        buf[0] = mode == 1 ? 0 : 1;
        return syscall(nr, who, sizeof(buf), buf);
    case SYS_sched_getaffinity: {
        long rc = syscall(nr, who, mode == 1 ? 1 : sizeof(buf), buf);
        *state = buf[0];
        return rc;
    }
    case SYS_sched_yield: return syscall(nr);
    CALL(sched_get_priority_max, policy);
    CALL(sched_get_priority_min, policy);
    CALL(sched_rr_get_interval, who, &ts);
    CALL(kill, child, sig);
    CALL(tkill, child, sig);
    CALL(tgkill, child, child, sig);
    CALL(sigaltstack, NULL, buf);
    case SYS_rt_sigsuspend:
        if (!mode) {
            sigset_t blocked;
            sigemptyset(&blocked);
            sigaddset(&blocked, SIGUSR1);
            REQUIRE(signal(SIGUSR1, handler) != SIG_ERR);
            REQUIRE(sigprocmask(SIG_BLOCK, &blocked, NULL) == 0 && raise(SIGUSR1) == 0);
        }
        {
            long rc = syscall(nr, &mask, masklen);
            *state = caught;
            return rc;
        }
    CALL(rt_sigaction, SIGUSR1, NULL, buf, masklen);
    CALL(rt_sigprocmask, SIG_BLOCK, &mask, NULL, masklen);
    CALL(rt_sigpending, buf, masklen);
    CALL(rt_sigtimedwait, &mask, buf, &zero, masklen);
    case SYS_rt_sigreturn:
        REQUIRE(signal(SIGUSR1, handler) != SIG_ERR && raise(SIGUSR1) == 0);
        return caught;
    CALL(setpriority, which, 0, nonce % 10);
    CALL(getpriority, which, 0);
    CALL(reboot, 0, 0, 0, NULL);
    CALL(setregid, uid, -1);
    CALL(setgid, uid);
    CALL(setreuid, uid, -1);
    CALL(setuid, uid);
    CALL(setresuid, uid, -1, -1);
    CALL(getresuid, buf, buf + 1, buf + 2);
    CALL(setresgid, uid, -1, -1);
    CALL(getresgid, buf, buf + 1, buf + 2);
    CALL(setfsuid, uid);
    CALL(setfsgid, uid);
    case SYS_times: return positive(syscall(nr, buf));
    CALL(setpgid, who, 0);
    case SYS_getpgid:
    case SYS_getsid: return positive(syscall(nr, who));
    case SYS_setsid: return positive(syscall(nr));
    case SYS_getgroups: {
        long rc = syscall(nr, PICK(16, 0, -1), buf);
        if (mode == 0 && rc > 0) *state = buf[0];
        return rc;
    }
    CALL(setgroups, PICK(1, 0, -1), buf);
    CALL(uname, buf);
    CALL(sethostname, buf, 65);
    CALL(setdomainname, buf, 65);
    CALL(getrlimit, resource, &limit);
    CALL(setrlimit, resource, &limit);
    CALL(prlimit64, 0, resource, NULL, &limit);
    CALL(getrusage, PICK(0, -1, 99), buf);
    CALL(umask, nonce & 0777);
    CALL(prctl, PICK(3, 15, -1), buf, 0, 0, 0);
    CALL(getcpu, buf, buf + 1, NULL);
    CALL(gettimeofday, buf, NULL);
    case SYS_getpid:
    case SYS_getppid:
    case SYS_gettid: return positive(syscall(nr));
    case SYS_getuid:
    case SYS_geteuid:
    case SYS_getgid:
    case SYS_getegid: return syscall(nr);
    CALL(sysinfo, buf);
    case SYS_semget:
    case SYS_semctl:
    case SYS_semtimedop:
    case SYS_semop: {
        int id = -1;
        if (!mode || nr == SYS_semget) {
            id = syscall(SYS_semget, IPC_PRIVATE, mode ? 0 : 1, 0600);
            if (nr != SYS_semget) REQUIRE(id >= 0);
        }
        struct sembuf op = {.sem_op = 1, .sem_flg = IPC_NOWAIT};
        long rc;
        if (nr == SYS_semget) rc = id < 0 ? -1 : 0;
        else if (nr == SYS_semctl) rc = syscall(nr, id, 0, GETVAL, 0);
        else rc = syscall(nr, id, &op, 1, &zero);
        int error = errno;
        if (id >= 0) REQUIRE(syscall(SYS_semctl, id, 0, IPC_RMID, 0) == 0);
        errno = error;
        return rc;
    }
    case SYS_brk: return positive(syscall(nr, NULL));
    case SYS_clone:
    case SYS_clone3: {
        args.flags = PICK(0, CLONE_DETACHED, CLONE_THREAD);
        long pid = nr == SYS_clone ? syscall(nr, args.flags | SIGCHLD, NULL, NULL, NULL, NULL)
                                   : syscall(nr, &args, bad ? 0 : sizeof(args));
        if (!pid) _exit(42);
        if (pid < 0) return pid;
        int status;
        REQUIRE(waitpid(pid, &status, 0) == pid);
        *state = status;
        return 1;
    }
    case SYS_execve:
    case SYS_execveat: {
        char *argv[] = {"probe", "--executed", NULL};
        const char *path = mode ? "missing" : "/probe";
        if (nr == SYS_execve) return syscall(nr, path, argv, NULL);
        return syscall(nr, AT_FDCWD, path, argv, NULL, flags);
    }
    CALL(setns, -1, flags);
    CALL(sched_setattr, who, buf, 0);
    CALL(sched_getattr, who, buf, mode == 1 ? 0 : sizeof(buf), 0);
    CALL(getrandom, buf, mode == 1 ? 0 : nonce % 32 + 1, bad ? 0x40000000 : 1);
    CALL(memfd_create, "probe", PICK(0, 1, 0x80));
    CALL(rseq, NULL, 0, flags, 0);
    case SYS_pidfd_send_signal: {
        int pidfd = mode ? -1 : syscall(SYS_pidfd_open, child, 0);
        REQUIRE(mode || pidfd >= 0);
        return syscall(nr, pidfd, 0, NULL, flags);
    }
    CALL(move_mount, AT_FDCWD, "missing", AT_FDCWD, "absent", flags);
    CALL(fsopen, PICK("tmpfs", "missing", "tmpfs"), flags);
    CALL(fsconfig, -1, 0, NULL, NULL, 0);
    CALL(fsmount, -1, flags, 0);
    CALL(pidfd_open, child, flags);
    CALL(close_range, PICK(32, 32, 40), 32, flags);
    CALL(pidfd_getfd, -1, 0, flags);
    CALL(listmount, buf, buf + 8, 1, flags);
    CALL(io_setup, 0, buf);
    CALL(io_destroy, 0);
    CALL(io_submit, 0, 0, NULL);
    CALL(io_cancel, 0, NULL, NULL);
    CALL(io_getevents, 0, 0, 0, NULL, &zero);
    CALL(lookup_dcookie, 0, buf, sizeof(buf));
    CALL(nfsservctl, -1, NULL, NULL);
    case SYS_vhangup: return syscall(nr);
    CALL(quotactl, 0, "missing", 0, NULL);
    CALL(vmsplice, -1, NULL, 0, 0);
    CALL(splice, -1, NULL, -1, NULL, 0, 0);
    CALL(tee, -1, -1, 0, 0);
    CALL(acct, "missing");
    CALL(kexec_load, 0, 0, NULL, -1UL);
    CALL(init_module, NULL, 0, NULL);
    CALL(delete_module, "", -1);
    CALL(clock_settime, CLOCK_MONOTONIC, &zero);
    CALL(syslog, 10, NULL, 0);
    case SYS_restart_syscall: return syscall(nr);
    CALL(rt_sigqueueinfo, child, 0, buf);
    CALL(settimeofday, NULL, NULL);
    CALL(adjtimex, buf);
    CALL(mq_open, "missing", O_RDONLY, 0, NULL);
    CALL(mq_unlink, "missing");
    CALL(mq_timedsend, -1, buf, 0, 0, &zero);
    CALL(mq_timedreceive, -1, buf, 0, NULL, &zero);
    CALL(mq_notify, -1, NULL);
    CALL(mq_getsetattr, -1, NULL, buf);
    CALL(msgget, 12345, 0);
    CALL(msgctl, -1, 0, NULL);
    CALL(msgrcv, -1, buf, 0, 0, 0);
    CALL(msgsnd, -1, buf, 0, 0);
    CALL(shmget, 12345, 0, 0);
    CALL(shmctl, -1, 0, NULL);
    CALL(shmat, -1, NULL, 0);
    CALL(shmdt, NULL);
    CALL(add_key, "", "", NULL, 0, 0);
    CALL(request_key, "", "", NULL, 0);
    CALL(keyctl, -1, 0, 0, 0, 0);
    CALL(swapon, "missing", 0);
    CALL(swapoff, "missing");
    CALL(mlockall, 0);
    case SYS_munlockall: return syscall(nr);
    CALL(remap_file_pages, NULL, 0, 0, 0, 0);
    CALL(mbind, NULL, 0, 0, NULL, 0, 0);
    CALL(get_mempolicy, buf, NULL, 0, NULL, 0);
    CALL(set_mempolicy, -1, NULL, 0);
    CALL(migrate_pages, 0, 0, NULL, NULL);
    CALL(move_pages, 0, 0, NULL, NULL, NULL, 0);
    CALL(rt_tgsigqueueinfo, child, child, 0, buf);
    CALL(perf_event_open, NULL, 0, -1, -1, 0);
    CALL(fanotify_init, -1, 0);
    CALL(fanotify_mark, -1, 0, 0, AT_FDCWD, "missing");
    CALL(name_to_handle_at, AT_FDCWD, "missing", buf, buf + 8, 0);
    CALL(open_by_handle_at, -1, buf, 0);
    CALL(clock_adjtime, CLOCK_MONOTONIC, buf);
    CALL(process_vm_readv, child, NULL, 0, NULL, 0, 0);
    CALL(process_vm_writev, child, NULL, 0, NULL, 0, 0);
    CALL(kcmp, child, child, -1, 0, 0);
    CALL(finit_module, -1, NULL, 0);
    CALL(seccomp, -1, 0, NULL);
    CALL(bpf, -1, NULL, 0);
    CALL(userfaultfd, -1);
    CALL(membarrier, 0, 0, 0);
    CALL(pkey_mprotect, NULL, 0, PROT_NONE, -1);
    CALL(pkey_alloc, -1, 0);
    CALL(pkey_free, -1);
    CALL(io_pgetevents, 0, 0, 0, NULL, &zero, NULL);
    CALL(kexec_file_load, -1, -1, 0, NULL, -1);
    CALL(io_uring_setup, 0, buf);
    CALL(io_uring_enter, -1, 0, 0, 0, NULL, 0);
    CALL(io_uring_register, -1, 0, NULL, 0);
    CALL(open_tree, AT_FDCWD, "missing", 0);
    CALL(fspick, AT_FDCWD, "missing", 0);
    CALL(process_madvise, -1, NULL, 0, 0, 0);
    CALL(mount_setattr, AT_FDCWD, "missing", 0, NULL, 0);
    CALL(landlock_create_ruleset, NULL, 0, 1);
    CALL(landlock_add_rule, -1, 0, NULL, 0);
    CALL(landlock_restrict_self, -1, 0);
    CALL(process_mrelease, -1, 0);
    CALL(futex_waitv, NULL, 0, 0, &zero, CLOCK_MONOTONIC);
    CALL(set_mempolicy_home_node, NULL, 0, 0, 0);
    CALL(cachestat, -1, NULL, NULL, 0);
    // These arm64 numbers are absent from older musl headers.
    case 443: return syscall(nr, -1, 0, 0, NULL);
    case 447: return syscall(nr, -1);
    case 453: return syscall(nr, NULL, 0, 0);
    case 454: return syscall(nr, buf, 1, 1, 0);
    case 455: return syscall(nr, buf, 1, 1, 0, &zero, CLOCK_MONOTONIC);
    case 456: return syscall(nr, NULL, 0, 0, 0);
    case 457: return syscall(nr, buf, buf + 8, 0, 0);
    case 459:
    case 460: return syscall(nr, 0, NULL, 0, 0);
    case 461: return syscall(nr, NULL, buf, 0);
    case 462: return syscall(nr, NULL, 0, -1);
    default: _exit(121);
    }
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "--executed")) return 37;
    struct utsname uts;
    REQUIRE(uname(&uts) == 0);
    setbuf(stdout, NULL);
    printf("%s %s\n", uts.machine, uts.release);
    for (int i = 1; i < argc; ++i) {
        char *end;
        long nr = strtol(argv[i], &end, 10);
        REQUIRE(*end == ':' && nr >= 0 && nr <= 462);
        long mode = strtol(end + 1, &end, 10);
        REQUIRE(*end == ':' && mode >= 0 && mode <= 2);
        unsigned long nonce = strtoul(end + 1, &end, 10);
        REQUIRE(!*end && nonce <= 65535);
        pid_t pid = fork();
        REQUIRE(pid >= 0);
        if (!pid) {
            char dir[48];
            snprintf(dir, sizeof(dir), "/tmp/case-%ld", nr);
            REQUIRE(mkdir(dir, 0700) == 0 && chdir(dir) == 0);
            alarm(3);
            long state = 0;
            long rc = probe(nr, mode, nonce, &state);
            if (rc == -1) rc = -errno;
            printf("%s %ld/%ld\n", argv[i], rc, state);
            _exit(0);
        }
        int status;
        REQUIRE(waitpid(pid, &status, 0) == pid);
        if ((nr == SYS_exit || nr == SYS_exit_group || nr == SYS_execve || nr == SYS_execveat)
            && WIFEXITED(status) && WEXITSTATUS(status) == 37) {
            printf("%s %d/0\n", argv[i], WEXITSTATUS(status));
        } else if (status != 0) {
            fprintf(stderr, "%s child status=%d\n", argv[i], status);
            return 1;
        }
    }
    return 0;
}
