// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/sched.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/sysinfo.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static void put(const char *path, const char *value) {
    int fd = open(path, O_WRONLY);
    assert(fd >= 0);
    assert(write(fd, value, strlen(value)) == (ssize_t)strlen(value));
    assert(close(fd) == 0);
}

static unsigned number(const char *path) {
    unsigned n;
    FILE *file = fopen(path, "r");
    assert(file && fscanf(file, "%u", &n) == 1 && fclose(file) == 0);
    return n;
}

static atomic_int ready, stop;

static void *busy(void *unused) {
    atomic_store(&ready, gettid());
    while (!atomic_load(&stop))
        sched_yield();
    return unused;
}

static void wait_ok(pid_t child) {
    int status;
    assert(child > 0 && waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static void *replace_leader(void *unused) {
    (void)unused;
    execl("/probe", "probe", "after-exec", NULL);
    _exit(1);
}

static void exec_limit(void) {
    pid_t child = fork();
    if (!child) {
        alarm(10);
        struct rlimit limit = {2, 2};
        assert(setrlimit(RLIMIT_NPROC, &limit) == 0 && setuid(12345) == 0);
        pthread_t thread;
        assert(pthread_create(&thread, NULL, replace_leader, NULL) == 0);
        pause();
        _exit(1);
    }
    wait_ok(child);
}

static void uid_limit(void) {
    pid_t child = fork();
    if (!child) {
        struct rlimit limit = {2, 2};
        assert(setrlimit(RLIMIT_NPROC, &limit) == 0 && setuid(12345) == 0);
        pid_t p = fork();
        if (!p)
            _exit(0);
        siginfo_t info;
        assert(p > 0 && waitid(P_PID, p, &info, WEXITED | WNOWAIT) == 0);
        assert(fork() == -1 && errno == EAGAIN);
        wait_ok(p);
        pthread_t t;
        assert(pthread_create(&t, NULL, busy, NULL) == 0);
        assert(fork() == -1 && errno == EAGAIN);
        atomic_store(&stop, 1);
        assert(pthread_join(t, NULL) == 0);
        _exit(0);
    }
    wait_ok(child);
}

static void tasks(void) {
    assert(chdir("/sys/fs/cgroup") == 0);
    put("cgroup.subtree_control", "+pids");
    assert(mkdir("limits", 0755) == 0 && chdir("limits") == 0);
    put("cgroup.subtree_control", "+pids");
    assert(mkdir("a", 0755) == 0 && mkdir("b", 0755) == 0);
    put("a/cgroup.procs", "0");
    put("pids.max", "2");
    struct clone_args invalid = {.flags = CLONE_PIDFD, .pidfd = 1, .exit_signal = SIGCHLD};
    assert(syscall(SYS_clone3, &invalid, sizeof(invalid)) == -1 && errno == EFAULT);
    assert(number("a/pids.current") == 1);
    struct sysinfo before, during;
    assert(sysinfo(&before) == 0);
    pthread_t t, rejected;
    assert(pthread_create(&t, NULL, busy, NULL) == 0);
    while (!atomic_load(&ready))
        sched_yield();
    assert(sysinfo(&during) == 0 && during.procs == before.procs + 1);
    assert(number("a/pids.current") == 2 && number("pids.current") == 2);
    put("cgroup.subtree_control", "-pids");
    put("cgroup.subtree_control", "+pids");
    assert(number("a/pids.current") == 2);
    assert(pthread_create(&rejected, NULL, busy, NULL) == EAGAIN);
    assert(fork() == -1 && errno == EAGAIN);
    put("b/cgroup.procs", "0");
    assert(number("a/pids.current") == 0 && number("b/pids.current") == 2);
    assert(number("pids.current") == 2 && number("pids.peak") == 3);
    FILE *file = fopen("b/cgroup.threads", "r");
    int x, y;
    assert(file && fscanf(file, "%d%d", &x, &y) == 2 && fclose(file) == 0);
    assert((x == getpid() && y == ready) || (y == getpid() && x == ready));
    unsigned running, total;
    // Controller updates may wake or create kernel workers. Compare a stable snapshot.
    do {
        assert(sysinfo(&before) == 0);
        file = fopen("/proc/loadavg", "r");
        assert(file && fscanf(file, "%*s %*s %*s %u/%u", &running, &total) == 2);
        assert(fclose(file) == 0 && running >= 2 && total >= running);
        assert(sysinfo(&during) == 0);
    } while (before.procs != during.procs);
    assert(total == during.procs);
    file = fopen("/proc/stat", "r");
    char line[256];
    running = 0;
    assert(file);
    while (fgets(line, sizeof(line), file)) {
        if (sscanf(line, "procs_running %u", &running) == 1)
            break;
    }
    assert(fclose(file) == 0 && running >= 2);
    atomic_store(&stop, 1);
    assert(pthread_join(t, NULL) == 0);
    while (number("pids.current") != 1)
        usleep(1000);
    pid_t child = fork();
    if (!child)
        _exit(0);
    siginfo_t info;
    assert(child > 0 && waitid(P_PID, child, &info, WEXITED | WNOWAIT) == 0);
    assert(number("pids.current") == 2);
    wait_ok(child);
    assert(number("pids.current") == 1);
    put("../cgroup.procs", "0");
    assert(number("pids.current") == 0);
    assert(rmdir("a") == 0 && rmdir("b") == 0);
    assert(chdir("..") == 0 && rmdir("limits") == 0);
}

static long blocks(int fd, off_t size) {
    struct stat st;
    assert(fstat(fd, &st) == 0 && st.st_size == size);
    return st.st_blocks;
}

static long available(int fd) {
    struct statfs fs;
    assert(fstatfs(fd, &fs) == 0);
    return fs.f_bavail;
}

static void sparse(void) {
    long page = sysconf(_SC_PAGESIZE), sectors = page / 512;
    int fd = open("/dev/shm/sparse", O_CREAT | O_EXCL | O_RDWR, 0600);
    assert(fd >= 0 && unlink("/dev/shm/sparse") == 0);
    long free_pages = available(fd);
    assert(free_pages > 4);
    assert(ftruncate(fd, 16 * page) == 0 && blocks(fd, 16 * page) == 0);
    volatile char *read_map = mmap(NULL, 16 * page, PROT_READ, MAP_SHARED, fd, 0);
    assert(read_map != MAP_FAILED && read_map[0] == 0);
    assert(blocks(fd, 16 * page) == sectors);
    assert(munmap((void *)read_map, 16 * page) == 0);
    assert(fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 0, page) == 0);
    assert(pwrite(fd, "a", 1, page) == 1);
    assert(fallocate(fd, FALLOC_FL_KEEP_SIZE, 20 * page, page) == 0);
    assert(blocks(fd, 16 * page) == 2 * sectors);
    assert(fallocate(fd, 0, 20 * page, page) == 0);
    assert(blocks(fd, 21 * page) == 2 * sectors);
    assert(lseek(fd, 2 * page, SEEK_DATA) == 20 * page);
    assert(pwrite(fd, "b", 1, 20 * page) == 1);
    assert(lseek(fd, 2 * page, SEEK_DATA) == 20 * page);
    assert(available(fd) == free_pages - 2);
    assert(fallocate(fd, 0, 0, (free_pages + 1) * page) == -1 && errno == ENOSPC);
    assert(blocks(fd, 21 * page) == 2 * sectors && available(fd) == free_pages - 2);
    assert(fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, page, page) == 0);
    assert(blocks(fd, 21 * page) == sectors);
    char *map = mmap(NULL, page, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    assert(map != MAP_FAILED);
    map[0] = 'c';
    assert(blocks(fd, 21 * page) == 2 * sectors);
    assert(munmap(map, page) == 0);
    assert(ftruncate(fd, 0) == 0 && blocks(fd, 0) == 0);
    assert(fallocate(fd, FALLOC_FL_KEEP_SIZE, page, page) == 0);
    assert(ftruncate(fd, 0) == 0 && blocks(fd, 0) == 0);
    assert(fallocate(fd, 0, 0, page) == 0);
    assert(lseek(fd, 0, SEEK_DATA) == -1 && errno == ENXIO);
    assert(ftruncate(fd, 0) == 0);
    assert(pwrite(fd, "z", 1, 0) == 1);
    off_t far = (1LL << 32) - 1;
    assert(fallocate(fd, 0, far, 4) == 0);
    assert(blocks(fd, far + 4) == 3 * sectors);
    assert(ftruncate(fd, 0) == 0);
    assert(available(fd) == free_pages && close(fd) == 0);
}

static void capacity(void) {
    long page = sysconf(_SC_PAGESIZE);
    assert(mkdir("/tmp/small", 0755) == 0);
    assert(mount("tmpfs", "/tmp/small", "tmpfs", 0, "size=16k") == 0);
    int a = open("/tmp/small/a", O_CREAT | O_RDWR, 0600);
    int b = open("/tmp/small/b", O_CREAT | O_RDWR, 0600);
    assert(a >= 0 && b >= 0 && available(a) == 4);
    assert(fallocate(a, FALLOC_FL_KEEP_SIZE, 8 * page, page) == 0);
    assert(fallocate(b, 0, 0, page) == 0);
    assert(available(a) == 2);
    assert(fallocate(a, 0, 0, 3 * page) == -1 && errno == ENOSPC);
    assert(available(b) == 2 && blocks(a, 0) == page / 512);
    char *data = calloc(3, page);
    assert(data && write(a, data, 3 * page) == 2 * page);
    free(data);
    assert(available(a) == 0 && blocks(a, 2 * page) == 3 * page / 512);
    assert(write(a, "a", 1) == -1 && errno == ENOSPC);
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        assert(ftruncate(b, 2 * page) == 0);
        volatile char *map = mmap(NULL, page, PROT_WRITE | PROT_READ, MAP_SHARED, b, page);
        assert(map != MAP_FAILED);
        map[0] = 1;
        _exit(1);
    }
    int status;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFSIGNALED(status) && WTERMSIG(status) == SIGBUS);
    assert(pwrite(a, "b", 1, 8 * page) == 1);
    assert(unlink("/tmp/small/b") == 0 && available(a) == 0);
    assert(close(b) == 0 && available(a) == 1);
    assert(ftruncate(a, 0) == 0 && available(a) == 4);
    assert(close(a) == 0 && unlink("/tmp/small/a") == 0);
    assert(umount("/tmp/small") == 0 && rmdir("/tmp/small") == 0);
}

int main(int argc, char **argv) {
    setbuf(stdout, NULL);
    alarm(20);
    if (argc == 2 && !strcmp(argv[1], "after-exec")) {
        // The old leader must no longer consume the second UID slot.
        pid_t child = fork();
        if (!child)
            _exit(0);
        wait_ok(child);
        return 0;
    }
    sparse();
    capacity();
    puts("SPARSE_OK");
    uid_limit();
    exec_limit();
    puts("NPROC_OK");
    tasks();
    puts("RESOURCE_LIMITS_OK");
    return 0;
}
