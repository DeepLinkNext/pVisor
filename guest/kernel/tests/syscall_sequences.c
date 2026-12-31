// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <linux/sched.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

static long result(long rc) {
    return rc == -1 ? -errno : rc;
}

static void record(const char *op, long rc) {
    printf("%s %ld -\n", op, result(rc));
}

static void bytes(const char *op, long rc, const unsigned char *data, size_t capacity) {
    printf("%s %ld ", op, result(rc));
    if (rc <= 0) putchar('-');
    else {
        assert((size_t)rc <= capacity);
        for (long i = 0; i < rc; ++i) printf("%02x", data[i]);
    }
    putchar('\n');
}

static int fixture(void) {
    int fd = open("data", O_RDWR | O_CREAT | O_EXCL, 0600);
    assert(fd >= 0 && write(fd, "abcdef", 6) == 6);
    return fd;
}

static void file_steps(const char *ops, unsigned seed) {
    int fd = fixture(), copy = dup(fd), other = open("data", O_RDONLY);
    assert(copy >= 0 && other >= 0);
    for (size_t i = 0; ops[i]; i++) {
        unsigned char buf[256] = {0};
        size_t n = 1 + (seed + i) % 4;
        off_t pos = (seed + i * 7) % 12;
        long rc;
        switch (ops[i]) {
        case 'a': rc = fcntl(copy, F_SETFL, O_APPEND); break;
        case 'c': rc = fcntl(copy, F_SETFL, 0); break;
        case 'd': rc = fcntl(copy, F_SETFD, FD_CLOEXEC); break;
        case 's': rc = lseek(copy, pos, SEEK_SET); break;
        case 'w': rc = write(fd, "WXYZ", n); break;
        case 'p': rc = pwrite(copy, "PQRS", n, pos); break;
        case 't': rc = ftruncate(fd, pos); break;
        case 'r': rc = read(copy, buf, n); break;
        case 'b': rc = write(other, "!", 1); break;
        case 'l': rc = link("data", "alias"); break;
        case 'm': rc = rename("data", "moved"); break;
        case 'u': rc = unlink("moved"); break;
        case 'x': rc = unlink("alias"); break;
        default: abort();
        }
        rc = result(rc);
        struct stat st;
        assert(fstat(fd, &st) == 0);
        long a = lseek(fd, 0, SEEK_CUR), b = lseek(copy, 0, SEEK_CUR);
        long independent = lseek(other, 0, SEEK_CUR);
        int status = fcntl(fd, F_GETFL), flags = fcntl(copy, F_GETFD);
        int original = fcntl(fd, F_GETFD);
        assert(status >= 0 && flags >= 0 && original >= 0);
        unsigned char data[256] = {0};
        long len = result(pread(other, data, sizeof(data), 0));
        assert(len <= (long)sizeof(data));
        printf("%c %ld off=%ld,%ld,%ld;append=%d;cloexec=%d,%d;links=%lu;size=%ld;read=",
               ops[i], rc, a, b, independent, !!(status & O_APPEND), original, flags,
               (unsigned long)st.st_nlink, (long)st.st_size);
        if (ops[i] == 'r')
            for (long j = 0; j < rc; j++) printf("%02x", buf[j]);
        printf(";pread=%ld:", len);
        for (long j = 0; j < len; j++) printf("%02x", data[j]);
        putchar('\n');
    }
}

static void attributes(void) {
    int fd = fixture();
    const char *key = "user.probe";
    unsigned char buf[128] = {0};
    record("getxattr.missing", getxattr("data", key, buf, sizeof(buf)));
    record("setxattr.create", setxattr("data", key, "aa", 2, XATTR_CREATE));
    record("lsetxattr.duplicate", lsetxattr("data", key, "b", 1, XATTR_CREATE));
    record("fgetxattr.size", fgetxattr(fd, key, NULL, 0));
    bytes("lgetxattr.small", lgetxattr("data", key, buf, 1), buf, 1);
    bytes("getxattr.read", getxattr("data", key, buf, sizeof(buf)), buf, sizeof(buf));
    record("fsetxattr.replace", fsetxattr(fd, key, "a\0c", 3, XATTR_REPLACE));
    bytes("listxattr", listxattr("data", (char *)buf, sizeof(buf)), buf, sizeof(buf));
    bytes("llistxattr", llistxattr("data", (char *)buf, sizeof(buf)), buf, sizeof(buf));
    bytes("flistxattr", flistxattr(fd, (char *)buf, sizeof(buf)), buf, sizeof(buf));
    record("rename", rename("data", "other"));
    bytes("lgetxattr.renamed", lgetxattr("other", key, buf, sizeof(buf)), buf, sizeof(buf));
    record("lremovexattr", lremovexattr("other", key));
    record("fremovexattr.missing", fremovexattr(fd, key));
    record("fsetxattr.empty", fsetxattr(fd, key, "", 0, 0));
    record("removexattr", removexattr("other", key));
    record("flistxattr.empty", flistxattr(fd, NULL, 0));
}

static void timestamps(void) {
    int fd = fixture();
    assert(symlink("data", "link") == 0);
    struct timespec t[2] = {{12345, 0}, {23456, 0}};
    record("utimensat.target", utimensat(AT_FDCWD, "data", t, 0));
    t[1].tv_sec = 34567;
    record("utimensat.link", utimensat(AT_FDCWD, "link", t, AT_SYMLINK_NOFOLLOW));
    struct stat st;
    assert(lstat("link", &st) == 0);
    record("lstat.link_changed", st.st_mtime == 34567);
    assert(fstat(fd, &st) == 0);
    record("fstat.target_unchanged", st.st_mtime == 23456);
    t[0].tv_nsec = UTIME_OMIT;
    record("utimensat.follow", utimensat(AT_FDCWD, "link", t, 0));
    assert(fstat(fd, &st) == 0);
    record("fstat.omit_atime", st.st_atime == 12345 && st.st_mtime == 34567);
}

static void groups(void) {
    gid_t input[] = {17, 8, 17}, output[4] = {0};
    record("getgroups.initial", getgroups(0, NULL));
    record("setgroups.duplicate", syscall(SYS_setgroups, 3, input));
    record("getgroups.size", getgroups(0, NULL));
    record("getgroups.short", getgroups(2, output));
    long rc = result(getgroups(4, output));
    printf("getgroups.values %ld %u,%u,%u\n", rc, output[0], output[1], output[2]);
    record("setgroups.clear", syscall(SYS_setgroups, 0, NULL));
    record("getgroups.cleared", getgroups(0, NULL));
}

static void dumpable(void) {
    record("prctl.initial", prctl(PR_GET_DUMPABLE));
    record("prctl.off", prctl(PR_SET_DUMPABLE, 0L));
    record("prctl.read_off", prctl(PR_GET_DUMPABLE));
    record("prctl.on", prctl(PR_SET_DUMPABLE, 1L));
    record("prctl.read_on", prctl(PR_GET_DUMPABLE));
    record("prctl.invalid", prctl(PR_SET_DUMPABLE, 3L));
    record("prctl.after_error", prctl(PR_GET_DUMPABLE));
}

static void priority(void) {
    record("ioprio_set.thread", syscall(SYS_ioprio_set, 1, 0, (2 << 13) | 5));
    record("ioprio_get.thread", syscall(SYS_ioprio_get, 1, 0));
    assert(setpgid(0, 0) == 0);
    record("ioprio_get.group", syscall(SYS_ioprio_get, 2, 0));
    record("ioprio_set.group", syscall(SYS_ioprio_set, 2, 0, (2 << 13) | 4));
    record("ioprio_get.after_group", syscall(SYS_ioprio_get, 1, 0));
    record("ioprio_get.user", syscall(SYS_ioprio_get, 3, 0));
}

static void process(void) {
    record("ptrace.invalid", syscall(SYS_ptrace, -1, 0, NULL, NULL));
    record("unshare.files", syscall(SYS_unshare, CLONE_FILES));
    record("unshare.time", syscall(SYS_unshare, CLONE_NEWTIME));
}

static void queued(const char *op, int fd) {
    int available = -1;
    long rc = result(ioctl(fd, FIONREAD, &available));
    printf("%s %ld %d\n", op, rc, available);
}

static void messages(int type, unsigned seed) {
    int fd[2];
    assert(socketpair(AF_UNIX, type | SOCK_NONBLOCK, 0, fd) == 0);
    unsigned char buf[32] = {0};
    size_t n = 1 + seed % 4;
    record("send", send(fd[0], "abcdef", 6, 0));
    bytes("recv.peek", recv(fd[1], buf, n, MSG_PEEK), buf, n);
    queued("ioctl.after_peek", fd[1]);
    bytes("recv.short", recv(fd[1], buf, n, 0), buf, n);
    queued("ioctl.after_short", fd[1]);
    bytes("recv.rest", recv(fd[1], buf, sizeof(buf), 0), buf, sizeof(buf));
    record("send.next", send(fd[0], "second", 6, 0));
    record("recv.trunc", recv(fd[1], buf, n, MSG_TRUNC));
    bytes("recv.after_trunc", recv(fd[1], buf, sizeof(buf), 0), buf, sizeof(buf));
    record("send.first", send(fd[0], "one", 3, 0));
    record("send.second", send(fd[0], "two!", 4, 0));
    queued("ioctl.two_messages", fd[1]);
    bytes("recv.first", recv(fd[1], buf, 3, 0), buf, 3);
    queued("ioctl.one_message", fd[1]);
    bytes("recv.second", recv(fd[1], buf, sizeof(buf), 0), buf, sizeof(buf));
    record("shutdown.write", shutdown(fd[0], SHUT_WR));
    record("send.closed", send(fd[0], "x", 1, MSG_NOSIGNAL));
    bytes("recv.closed", recv(fd[1], buf, sizeof(buf), 0), buf, sizeof(buf));
}

static void listener(void) {
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    assert(fd >= 0);
    queued("ioctl.unbound", fd);
    struct sockaddr_un addr = {.sun_family = AF_UNIX, .sun_path = "sock"};
    assert(bind(fd, (struct sockaddr *)&addr, sizeof(addr)) == 0);
    queued("ioctl.bound", fd);
    assert(listen(fd, 1) == 0);
    queued("ioctl.listener", fd);
}

static void pipe_steps(void) {
    int fd[2];
    assert(pipe2(fd, O_NONBLOCK | O_CLOEXEC) == 0);
    int copy = dup(fd[1]);
    assert(copy >= 0);
    unsigned char buf[8] = {0};
    struct pollfd p = {.fd = fd[0], .events = POLLIN};
    bytes("read.empty", read(fd[0], buf, sizeof(buf)), buf, sizeof(buf));
    record("write", write(copy, "abc", 3));
    record("close.first", close(fd[1]));
    long rc = result(poll(&p, 1, 0));
    printf("poll.ready %ld %d\n", rc, p.revents);
    bytes("read.one", read(fd[0], buf, 1), buf, 1);
    queued("ioctl.remaining", fd[0]);
    record("close.last", close(copy));
    rc = result(poll(&p, 1, 0));
    printf("poll.hangup %ld %d\n", rc, p.revents);
    bytes("read.remaining", read(fd[0], buf, sizeof(buf)), buf, sizeof(buf));
    bytes("read.eof", read(fd[0], buf, sizeof(buf)), buf, sizeof(buf));
}

static void mapping(void) {
    int fd = fixture();
    size_t size = sysconf(_SC_PAGESIZE);
    assert(ftruncate(fd, size) == 0);
    int modes[] = {MAP_SHARED, MAP_PRIVATE};
    for (int i = 0; i < 2; i++) {
        unsigned char *ptr = mmap(NULL, size, PROT_READ | PROT_WRITE, modes[i], fd, 0);
        record(i ? "mmap.private" : "mmap.shared", ptr == MAP_FAILED ? -1 : 0);
        if (ptr == MAP_FAILED) continue;
        bytes("mapped.before", 6, ptr, 6);
        ptr[0] = i ? 'P' : 'S';
        record("msync", msync(ptr, size, MS_SYNC));
        unsigned char buf[6] = {0};
        bytes("pread", pread(fd, buf, 6, 0), buf, 6);
        record("pwrite", pwrite(fd, i ? "p" : "s", 1, 1));
        bytes("mapped.after", 6, ptr, 6);
        record("munmap", munmap(ptr, size));
    }
}

static void readiness(void) {
    int ep = epoll_create1(EPOLL_CLOEXEC);
    int fd = eventfd(0, EFD_NONBLOCK | EFD_SEMAPHORE);
    assert(ep >= 0 && fd >= 0);
    struct epoll_event ev = {.events = EPOLLIN | EPOLLONESHOT, .data.u64 = 17}, out;
    record("epoll.add", epoll_ctl(ep, EPOLL_CTL_ADD, fd, &ev));
    record("epoll.empty", epoll_wait(ep, &out, 1, 0));
    record("eventfd.write", eventfd_write(fd, 2));
    long rc = result(epoll_wait(ep, &out, 1, 0));
    printf("epoll.ready %ld %d\n", rc, rc == 1 && out.events == EPOLLIN && out.data.u64 == 17);
    record("epoll.oneshot", epoll_wait(ep, &out, 1, 0));
    eventfd_t value = 0;
    rc = result(eventfd_read(fd, &value));
    printf("eventfd.read %ld %lu\n", rc, (unsigned long)value);
    record("epoll.rearm", epoll_ctl(ep, EPOLL_CTL_MOD, fd, &ev));
    record("epoll.again", epoll_wait(ep, &out, 1, 0));
    record("eventfd.drain", eventfd_read(fd, &value));
    record("eventfd.empty", eventfd_read(fd, &value));
    record("epoll.remove", epoll_ctl(ep, EPOLL_CTL_DEL, fd, NULL));
}

static void seals(void) {
    int fd = memfd_create("probe", MFD_ALLOW_SEALING);
    assert(fd >= 0 && write(fd, "abcd", 4) == 4);
    int copy = dup(fd);
    assert(copy >= 0);
    record("fcntl.add_shrink", fcntl(fd, F_ADD_SEALS, F_SEAL_SHRINK));
    record("ftruncate.shrink", ftruncate(copy, 1));
    record("ftruncate.grow", ftruncate(copy, 8));
    record("fcntl.add_write", fcntl(copy, F_ADD_SEALS, F_SEAL_WRITE));
    record("pwrite.sealed", pwrite(fd, "z", 1, 0));
    record("fcntl.get_seals", fcntl(fd, F_GET_SEALS));
    unsigned char data[16] = {0};
    bytes("pread.sealed", pread(copy, data, sizeof(data), 0), data, sizeof(data));
}

static void run(const char *name, unsigned seed, const char *ops) {
    char dir[64];
    const char *fs = !strncmp(name, "shm.", 4) ? "/dev/shm" : "/tmp";
    snprintf(dir, sizeof(dir), "%s/sequence-XXXXXX", fs);
    assert(mkdtemp(dir) && chdir(dir) == 0);
    const char *scenario = strchr(name, '.');
    scenario = scenario ? scenario + 1 : name;
    if (!strcmp(scenario, "file")) file_steps(ops, seed);
    else if (!strcmp(scenario, "xattr")) attributes();
    else if (!strcmp(scenario, "times")) timestamps();
    else if (!strcmp(scenario, "groups")) groups();
    else if (!strcmp(scenario, "dumpable")) dumpable();
    else if (!strcmp(scenario, "priority")) priority();
    else if (!strcmp(scenario, "map")) mapping();
    else if (!strcmp(scenario, "pipe")) pipe_steps();
    else if (!strcmp(scenario, "process")) process();
    else if (!strcmp(scenario, "stream")) messages(SOCK_STREAM, seed);
    else if (!strcmp(scenario, "dgram")) messages(SOCK_DGRAM, seed);
    else if (!strcmp(scenario, "seqpacket")) messages(SOCK_SEQPACKET, seed);
    else if (!strcmp(scenario, "listener")) listener();
    else if (!strcmp(scenario, "epoll")) readiness();
    else if (!strcmp(scenario, "seals")) seals();
    else abort();
}

int main(int argc, char **argv) {
    struct utsname uts;
    assert(uname(&uts) == 0);
    setbuf(stdout, NULL);
    printf("%s %s\n", uts.machine, uts.release);
    for (int i = 1; i < argc; i++) {
        char *token = argv[i];
        printf("begin %s\n", token);
        pid_t child = fork();
        assert(child >= 0);
        if (!child) {
            alarm(5);
            char *sep = strchr(token, ':');
            assert(sep);
            *sep = 0;
            char *end;
            unsigned seed = strtoul(sep + 1, &end, 10);
            assert(*end == ':' && strlen(end + 1) <= 48);
            run(token, seed, end + 1);
            _exit(0);
        }
        int status;
        assert(waitpid(child, &status, 0) == child);
        if (status) {
            fprintf(stderr, "%s failed: status=%d\n", token, status);
            return 1;
        }
        printf("end %s\n", token);
    }
}
