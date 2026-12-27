/* Shared B-VM-GUEST-ENG and B-PATHS workload. One operation per fresh instance. */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/futex.h>
#include <linux/magic.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <sys/vfs.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#define CHECK(expr) do { if (!(expr)) { \
    fprintf(stderr, "probe failed: %s (errno %d)\n", #expr, errno); exit(1); \
} } while (0)

static uint64_t now(void) {
    struct timespec t;
    CHECK(clock_gettime(CLOCK_MONOTONIC, &t) == 0);
    return (uint64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

static uint64_t cpu(void) {
    uint32_t x = 1;
    uint64_t start = now();
    for (int i = 0; i < 8000000; ++i) {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
    }
    __asm__ volatile("" : "+r"(x)); /* Keep the result inside the timed interval. */
    uint64_t ns = now() - start;
    CHECK(x == 0x9a1c5f10);
    return ns;
}

static uint64_t syscall_getpid(void) {
    pid_t pid = getpid();
    uint64_t start = now();
    for (int i = 0; i < 131072; ++i)
        CHECK(syscall(SYS_getpid) == pid);
    return now() - start;
}

static uint64_t pipe_roundtrip(void) {
    enum { ROUNDS = 4096 };
    int to_child[2], reply[2], status;
    CHECK(pipe(to_child) == 0 && pipe(reply) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        close(to_child[1]);
        close(reply[0]);
        for (int i = 0; i <= ROUNDS; ++i) {
            unsigned char token;
            CHECK(read(to_child[0], &token, 1) == 1);
            token ^= 0xff;
            CHECK(write(reply[1], &token, 1) == 1);
        }
        _exit(0);
    }
    close(to_child[0]);
    close(reply[1]);
    uint64_t start = 0;
    for (int i = 0; i <= ROUNDS; ++i) {
        unsigned char sent = (unsigned char)i, got;
        if (i == 1) /* First exchange establishes readiness outside the clock. */
            start = now();
        CHECK(write(to_child[1], &sent, 1) == 1 && read(reply[0], &got, 1) == 1);
        CHECK((sent ^ got) == 0xff);
    }
    uint64_t ns = now() - start;
    CHECK(close(to_child[1]) == 0 && close(reply[0]) == 0);
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    return ns;
}

static void pin_cpu(int cpu) {
    cpu_set_t set;
    CPU_ZERO(&set);
    CPU_SET(cpu, &set);
    CHECK(sched_setaffinity(0, sizeof(set), &set) == 0);
}

static uint64_t fork_wait(void) {
    uint64_t start = now();
    for (int i = 0; i < 128; ++i) {
        pid_t child = fork();
        CHECK(child >= 0);
        if (!child)
            _exit(42);
        int status;
        CHECK(waitpid(child, &status, 0) == child);
        CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 42);
    }
    return now() - start;
}

static atomic_int turn;

static void await_turn(int me) {
    while (atomic_load(&turn) != me) {
        long rc = syscall(SYS_futex, &turn, FUTEX_WAIT_PRIVATE, 1 - me, NULL, NULL, 0);
        CHECK(rc == 0 || (rc == -1 && errno == EAGAIN));
    }
}

static void handoff(int me) {
    await_turn(me);
    atomic_store(&turn, 1 - me);
    CHECK(syscall(SYS_futex, &turn, FUTEX_WAKE_PRIVATE, 1, NULL, NULL, 0) >= 0);
}

enum { FUTEX_ROUNDS = 4096 };

static void *futex_peer(void *arg) {
    int cpu = *(int *)arg;
    pin_cpu(cpu);
    CHECK(sched_getcpu() == cpu);
    for (int i = 0; i <= FUTEX_ROUNDS; ++i)
        handoff(1);
    return NULL;
}

static uint64_t futex_roundtrip(void) {
    int cpu = sched_getcpu();
    CHECK(cpu >= 0 && cpu < CPU_SETSIZE);
    pin_cpu(cpu);
    pthread_t peer;
    CHECK(pthread_create(&peer, NULL, futex_peer, &cpu) == 0);
    handoff(0);
    // Start after the first reply, and stop after the last, before joining.
    await_turn(0);
    uint64_t start = now();
    for (int i = 0; i < FUTEX_ROUNDS; ++i)
        handoff(0);
    await_turn(0);
    uint64_t elapsed = now() - start;
    CHECK(pthread_join(peer, NULL) == 0 && sched_getcpu() == cpu);
    return elapsed;
}

static uint64_t timer_arm_cancel(void) {
    int fd = timerfd_create(CLOCK_MONOTONIC, 0);
    CHECK(fd >= 0);
    struct itimerspec armed = {.it_value.tv_sec = 60}, zero = {0}, old;
    uint64_t start = now();
    for (int i = 0; i < 8192; ++i) {
        CHECK(timerfd_settime(fd, 0, &armed, &old) == 0);
        CHECK(old.it_value.tv_sec == 0 && old.it_value.tv_nsec == 0);
        CHECK(timerfd_settime(fd, 0, &zero, &old) == 0);
        CHECK(old.it_value.tv_sec > 0);
    }
    uint64_t elapsed = now() - start;
    CHECK(close(fd) == 0);
    return elapsed;
}

static uint64_t fd_dup_close(void) {
    int pipefd[2], fds[256];
    CHECK(pipe(pipefd) == 0);
    for (int i = 0; i < 256; ++i)
        CHECK((fds[i] = dup(pipefd[0])) >= 0);
    int slot = fds[254];
    uint64_t start = now();
    for (int i = 0; i < 32768; ++i) {
        CHECK(close(slot) == 0);
        CHECK(dup(pipefd[0]) == slot);
    }
    uint64_t elapsed = now() - start;
    char token;
    CHECK(write(pipefd[1], "x", 1) == 1 && read(slot, &token, 1) == 1 && token == 'x');
    for (int i = 0; i < 256; ++i)
        CHECK(close(fds[i]) == 0);
    CHECK(close(pipefd[0]) == 0 && close(pipefd[1]) == 0);
    return elapsed;
}

static uint64_t memory_discard(void) {
    const size_t size = 16 * 1024 * 1024;
    unsigned char *p = mmap(NULL, size, PROT_READ | PROT_WRITE,
                            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(p != MAP_FAILED);
    memset(p, 0xa5, size);
    uint64_t start = now();
    for (size_t off = 0; off < size; off += 65536)
        CHECK(madvise(p + off, 65536, MADV_DONTNEED) == 0);
    uint64_t elapsed = now() - start;
    for (size_t i = 0; i < size; ++i)
        CHECK(p[i] == 0);
    CHECK(munmap(p, size) == 0);
    return elapsed;
}

static int pipe_wake_cross_vcpu_once(uint64_t *elapsed, const cpu_set_t *cpuset) {
    enum { ROUNDS = 4096 };
    int to_child[2], reply[2], status;
    CHECK(pipe(to_child) == 0 && pipe(reply) == 0);
    int parent_cpu = sched_getcpu();
    CHECK(parent_cpu >= 0);
    int peer_cpu = parent_cpu == 0 ? 1 : 0;
    if (cpuset) {
        /* Docker cpusets retain host CPU numbers. */
        for (peer_cpu = 0; peer_cpu < CPU_SETSIZE; ++peer_cpu)
            if (peer_cpu != parent_cpu && CPU_ISSET(peer_cpu, cpuset))
                break;
        CHECK(peer_cpu < CPU_SETSIZE);
    }
    // Set the child's initial mask before fork; changing it later may not migrate it.
    pin_cpu(peer_cpu);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        cpu_set_t mask;
        CPU_ZERO(&mask);
        CHECK(sched_getaffinity(0, sizeof(mask), &mask) == 0);
        int inherited = CPU_COUNT(&mask) == 1 && CPU_ISSET(peer_cpu, &mask);
        if (!inherited) /* Baseline kernels without fork affinity inheritance. */
            pin_cpu(peer_cpu);
        close(to_child[1]);
        close(reply[0]);
        int placement[] = {sched_getcpu(), inherited};
        CHECK(placement[0] >= 0);
        CHECK(!inherited || placement[0] == peer_cpu);
        CHECK(write(reply[1], placement, sizeof(placement)) == sizeof(placement));
        for (int i = 0; i <= ROUNDS; ++i) {
            unsigned char token;
            ssize_t n = read(to_child[0], &token, 1);
            if (n == 0 && !inherited && i == 0)
                _exit(0);
            CHECK(n == 1);
            token ^= 0xff;
            CHECK(write(reply[1], &token, 1) == 1);
        }
        _exit(0);
    }
    pin_cpu(parent_cpu);
    close(to_child[0]);
    close(reply[1]);
    int placement[2];
    CHECK(read(reply[0], placement, sizeof(placement)) == sizeof(placement));
    CHECK(sched_getcpu() == parent_cpu);
    if (parent_cpu == placement[0]) {
        CHECK(!placement[1]);
        CHECK(close(to_child[1]) == 0 && close(reply[0]) == 0);
        CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
        return 0;
    }
    uint64_t start = 0;
    for (int i = 0; i <= ROUNDS; ++i) {
        unsigned char sent = (unsigned char)i, got;
        if (i == 1) /* First exchange establishes readiness outside the clock. */
            start = now();
        CHECK(write(to_child[1], &sent, 1) == 1 && read(reply[0], &got, 1) == 1);
        CHECK((sent ^ got) == 0xff);
    }
    uint64_t ns = now() - start;
    CHECK(close(to_child[1]) == 0 && close(reply[0]) == 0);
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    *elapsed = ns;
    return 1;
}

static uint64_t pipe_wake_cross_vcpu(const cpu_set_t *cpuset) {
    CHECK(sysconf(_SC_NPROCESSORS_ONLN) >= 2);
    for (int attempt = 0; attempt < 8; ++attempt) {
        uint64_t ns;
        if (pipe_wake_cross_vcpu_once(&ns, cpuset))
            return ns;
    }
    CHECK(0 && "pipe endpoints did not start on distinct CPUs");
    return 0;
}

static unsigned char *buffer(size_t size, unsigned seed) {
    unsigned char *p = malloc(size);
    CHECK(p != NULL);
    for (size_t i = 0; i < size; ++i)
        p[i] = (unsigned char)(i * 31 + i / 4096 + seed);
    return p;
}

static uint64_t memory(void) {
    size_t size = 16 * 1024 * 1024;
    unsigned char *src = buffer(size, 37), *dst = buffer(size, 5);
    uint64_t start = now();
    for (int i = 0; i < 16; ++i) {
        memcpy(dst, src, size);
        __asm__ volatile("" : : "r"(dst) : "memory");
    }
    uint64_t ns = now() - start;
    CHECK(memcmp(src, dst, size) == 0);
    free(src);
    free(dst);
    return ns;
}

static uint64_t map_touch(void) {
    const size_t size = 32 * 1024 * 1024, page = 4096;
    CHECK(sysconf(_SC_PAGESIZE) == (long)page);
    uint64_t start = now();
    unsigned char *p = mmap(NULL, size, PROT_READ | PROT_WRITE,
                            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(p != MAP_FAILED);
    for (size_t i = 0; i < size; i += page)
        p[i] = 1 + (i / page) % 251;
    __asm__ volatile("" : : "r"(p) : "memory");
    uint64_t ns = now() - start;
    for (size_t i = 0; i < size; i += page)
        CHECK(p[i] == 1 + (i / page) % 251 && p[i + 1] == 0);
    CHECK(munmap(p, size) == 0);
    return ns;
}

static uint64_t file_io(int measure_read, int durable) {
    const size_t size = 4 * 1024 * 1024, chunk = 4096;
    unsigned char *src = buffer(size, 37), *dst = buffer(size, 5);
    int fd = open("payload", O_CREAT | O_EXCL | O_RDWR, 0600);
    CHECK(fd >= 0);
    uint64_t start = now();
    for (size_t i = 0; i < size; i += chunk)
        CHECK(write(fd, src + i, chunk) == (ssize_t)chunk);
    if (durable)
        CHECK(fsync(fd) == 0);
    uint64_t write_ns = now() - start;
    CHECK(lseek(fd, 0, SEEK_SET) == 0);
    start = now();
    for (size_t i = 0; i < size; i += chunk)
        CHECK(read(fd, dst + i, chunk) == (ssize_t)chunk);
    uint64_t read_ns = now() - start;
    CHECK(read(fd, dst, 1) == 0 && memcmp(src, dst, size) == 0);
    CHECK(close(fd) == 0 && unlink("payload") == 0);
    free(src);
    free(dst);
    return measure_read ? read_ns : write_ns;
}

enum access_pattern { WARM_SEQ_READ, SHUFFLED_READ, SHUFFLED_OVERWRITE };

static uint64_t positioned_io(enum access_pattern op, int durable) {
    enum { BLOCKS = 1024, CHUNK = 4096, SIZE = BLOCKS * CHUNK };
    unsigned char *src = buffer(SIZE, 37), *dst = buffer(SIZE, 5);
    unsigned order[BLOCKS];
    int fd = open("payload", O_CREAT | O_EXCL | O_RDWR, 0600);
    CHECK(fd >= 0);
    for (uint32_t i = 0; i < BLOCKS; ++i) {
        order[i] = i;
        memcpy(src + i * CHUNK, &i, sizeof(i));
        CHECK(write(fd, src + i * CHUNK, CHUNK) == CHUNK);
    }
    if (durable)
        CHECK(fsync(fd) == 0);
    for (size_t i = 0; i < SIZE; i += CHUNK)
        CHECK(pread(fd, dst + i, CHUNK, i) == CHUNK);
    CHECK(memcmp(src, dst, SIZE) == 0);
    if (op != WARM_SEQ_READ) {
        uint32_t state = 1729;
        for (unsigned i = BLOCKS - 1; i > 0; --i) {
            state = state * 1664525u + 1013904223u;
            unsigned j = (state >> 8) % (i + 1), tmp = order[i];
            order[i] = order[j];
            order[j] = tmp;
        }
    }
    if (op == SHUFFLED_OVERWRITE)
        for (size_t i = 0; i < SIZE; ++i)
            src[i] ^= 0xff;
    memset(dst, 0, SIZE);
    uint64_t start = now();
    for (unsigned i = 0; i < BLOCKS; ++i) {
        size_t offset = order[i] * CHUNK;
        if (op == SHUFFLED_OVERWRITE)
            CHECK(pwrite(fd, src + offset, CHUNK, offset) == CHUNK);
        else
            CHECK(pread(fd, dst + offset, CHUNK, offset) == CHUNK);
    }
    if (op == SHUFFLED_OVERWRITE && durable)
        CHECK(fsync(fd) == 0);
    uint64_t ns = now() - start;
    if (op == SHUFFLED_OVERWRITE)
        for (size_t i = 0; i < SIZE; i += CHUNK)
            CHECK(pread(fd, dst + i, CHUNK, i) == CHUNK);
    struct stat st;
    CHECK(fstat(fd, &st) == 0 && st.st_size == SIZE && memcmp(src, dst, SIZE) == 0);
    CHECK(close(fd) == 0 && unlink("payload") == 0);
    free(src);
    free(dst);
    return ns;
}

static uint64_t metadata(void) {
    struct stat st;
    uint64_t start = now();
    for (int i = 0; i < 1024; ++i) {
        int fd = open("pending", O_CREAT | O_EXCL | O_WRONLY, 0600);
        CHECK(fd >= 0 && close(fd) == 0);
        CHECK(rename("pending", "ready") == 0);
        CHECK(stat("ready", &st) == 0 && S_ISREG(st.st_mode) && st.st_size == 0);
        CHECK(unlink("ready") == 0);
    }
    uint64_t ns = now() - start;
    CHECK(stat("ready", &st) == -1 && errno == ENOENT);
    CHECK(stat("pending", &st) == -1 && errno == ENOENT);
    return ns;
}

static void tree_name(char *path, size_t size, const char *dir, int f, int relative) {
    int len = relative ? snprintf(path, size, "f%02d", f)
                       : snprintf(path, size, "%s/f%02d", dir, f);
    CHECK(len > 0 && (size_t)len < size);
}

static uint64_t fs_metadata_tree(int phases, unsigned limit, int relative) {
    enum { DIRS = 32, FILES = 32 };
    char dir[32], path[64];
    struct stat st;
    int parents[DIRS];
    int work = phases ? open(".", O_RDONLY | O_DIRECTORY) : -1;
    CHECK(!phases || work >= 0);
    uint64_t start = now();
    for (int d = 0; limit >= 1 && d < DIRS; ++d) {
        CHECK(snprintf(dir, sizeof(dir), "benchmeta-%02d", d) > 0);
        CHECK(mkdir(dir, 0700) == 0);
        if (relative) {
            parents[d] = open(dir, O_RDONLY | O_DIRECTORY);
            CHECK(parents[d] >= 0);
        }
        for (int f = 0; f < FILES; ++f) {
            tree_name(path, sizeof(path), dir, f, relative);
            int fd = relative ? openat(parents[d], path, O_CREAT | O_EXCL | O_WRONLY, 0600)
                              : open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
            CHECK(fd >= 0 && close(fd) == 0);
        }
    }
    uint64_t create = phases ? now() - start : 0;
    uint64_t stat_start = phases ? now() : 0;
    for (int d = 0; limit >= 2 && d < DIRS; ++d) {
        CHECK(snprintf(dir, sizeof(dir), "benchmeta-%02d", d) > 0);
        for (int f = 0; f < FILES; ++f) {
            tree_name(path, sizeof(path), dir, f, relative);
            CHECK((relative ? fstatat(parents[d], path, &st, 0) : stat(path, &st)) == 0 &&
                  S_ISREG(st.st_mode) && st.st_size == 0);
        }
    }
    uint64_t stat_time = phases ? now() - stat_start : 0;
    uint64_t delete_start = phases ? now() : 0;
    for (int d = 0; limit >= 3 && d < DIRS; ++d) {
        CHECK(snprintf(dir, sizeof(dir), "benchmeta-%02d", d) > 0);
        for (int f = 0; f < FILES; ++f) {
            tree_name(path, sizeof(path), dir, f, relative);
            CHECK((relative ? unlinkat(parents[d], path, 0) : unlink(path)) == 0);
        }
        if (relative)
            CHECK(close(parents[d]) == 0);
        CHECK(rmdir(dir) == 0);
    }
    uint64_t ns = now() - start;
    if (relative && limit > 0 && limit < 3)
        for (int d = 0; d < DIRS; ++d)
            CHECK(close(parents[d]) == 0);
    if (phases) {
        uint64_t delete_time = now() - delete_start;
        uint64_t sync_start = now();
        if (limit >= 4)
            CHECK(fsync(work) == 0);
        uint64_t sync = now() - sync_start;
        CHECK(close(work) == 0);
        printf("TREE_PHASES %" PRIu64 " %" PRIu64 " %" PRIu64 " %" PRIu64 "\n",
               create, stat_time, delete_time, sync);
    }
    if (limit >= 3)
        CHECK(stat("benchmeta-00", &st) == -1 && errno == ENOENT);
    return ns ? ns : 1;
}

static int compare_names(const void *a, const void *b) {
    return strcmp(a, b);
}

static uint64_t dirscan(void) {
    enum { FILES = 512, PASSES = 16, WIDTH = sizeof("f0000") };
    char expected[FILES][WIDTH], names[FILES][WIDTH];
    for (int i = 0; i < FILES; ++i) {
        CHECK(snprintf(expected[i], WIDTH, "f%04d", i) == WIDTH - 1);
        int fd = open(expected[i], O_CREAT | O_EXCL | O_WRONLY, 0600);
        CHECK(fd >= 0 && close(fd) == 0);
    }
    uint64_t ns = 0;
    for (int pass = 0; pass < PASSES; ++pass) {
        size_t count = 0;
        uint64_t start = now();
        DIR *dir = opendir(".");
        CHECK(dir != NULL);
        errno = 0;
        struct dirent *entry;
        while ((entry = readdir(dir)) != NULL) {
            if (!strcmp(entry->d_name, ".") || !strcmp(entry->d_name, ".."))
                continue;
            CHECK(count < FILES && strlen(entry->d_name) == WIDTH - 1);
            memcpy(names[count++], entry->d_name, WIDTH);
        }
        CHECK(errno == 0 && closedir(dir) == 0);
        ns += now() - start;
        CHECK(count == FILES);
        qsort(names, FILES, WIDTH, compare_names);
        CHECK(memcmp(names, expected, sizeof(expected)) == 0);
    }
    for (int i = 0; i < FILES; ++i)
        CHECK(unlink(expected[i]) == 0);
    return ns;
}

int main(int argc, char **argv) {
    int docker = argc == 3 && !strcmp(argv[1], "--docker");
    int pvisor = argc == 3 && !strcmp(argv[1], "--pvisor");
    int init = !docker && !pvisor && getpid() == 1;
    const char *condition = docker || pvisor ? argv[2] :
        init ? getenv("BENCH_METRIC") : argc == 2 ? argv[1] : NULL;
    CHECK(condition != NULL);
    const char *metric = condition;
    const char suffix[] = "-4vcpu";
    size_t len = strlen(condition);
    int smp = len > sizeof(suffix) - 1 && !strcmp(condition + len - (sizeof(suffix) - 1), suffix);
    char workload[64];
    cpu_set_t cpuset;
    if (docker) {
        CHECK(getpid() == 1 && sched_getaffinity(0, sizeof(cpuset), &cpuset) == 0);
        CHECK(CPU_COUNT(&cpuset) == 4);
    }
    if (smp) {
        CHECK(docker || sysconf(_SC_NPROCESSORS_ONLN) == 4);
        len -= sizeof(suffix) - 1;
        CHECK(len < sizeof(workload));
        memcpy(workload, condition, len);
        workload[len] = '\0';
        metric = workload;
    }
    struct statfs fs;
    CHECK(statfs("/", &fs) == 0);
    if (!docker)
        CHECK(fs.f_type == (init ? EXT4_SUPER_MAGIC : FUSE_SUPER_MAGIC));
    uint64_t ns;
    if (!strcmp(metric, "cpu-integer")) {
        ns = cpu();
    } else if (!strcmp(metric, "syscall-getpid")) {
        ns = syscall_getpid();
    } else if (!strcmp(metric, "process-fork-wait")) {
        ns = fork_wait();
    } else if (!strcmp(metric, "sync-futex-roundtrip")) {
        ns = futex_roundtrip();
    } else if (!strcmp(metric, "timer-arm-cancel")) {
        ns = timer_arm_cancel();
    } else if (!strcmp(metric, "fd-dup-close")) {
        ns = fd_dup_close();
    } else if (!strcmp(metric, "memory-discard")) {
        ns = memory_discard();
    } else if (!strcmp(metric, "ipc-pipe-roundtrip")) {
        ns = pipe_roundtrip();
    } else if (!strcmp(metric, "ipc-wake-cross-vcpu")) {
        ns = pipe_wake_cross_vcpu(docker ? &cpuset : NULL);
    } else if (!strcmp(metric, "memory-copy")) {
        ns = memory();
    } else if (!strcmp(metric, "memory-map-touch")) {
        ns = map_touch();
    } else if (!strcmp(metric, "fs-metadata-tree")) {
        CHECK(chdir("/work") == 0);
        ns = fs_metadata_tree(0, 3, 0);
    } else if (!strcmp(metric, "fs-metadata-phases")) {
        CHECK(chdir("/work") == 0);
        ns = fs_metadata_tree(1, 4, 0);
    } else if (!strcmp(metric, "fs-metadata-dirfd-phases")) {
        CHECK(chdir("/work") == 0);
        ns = fs_metadata_tree(1, 4, 1);
    } else if (!strncmp(metric, "fs-metadata-prefix", 18)) {
        CHECK(strlen(metric) == 19 && metric[18] >= '0' && metric[18] <= '4');
        CHECK(chdir("/work") == 0);
        ns = fs_metadata_tree(1, metric[18] - '0', 0);
    } else if (!strncmp(metric, "fs-metadata-dirfd-prefix", 24)) {
        CHECK(strlen(metric) == 25 && metric[24] >= '0' && metric[24] <= '4');
        CHECK(chdir("/work") == 0);
        ns = fs_metadata_tree(1, metric[24] - '0', 1);
    } else if (!strncmp(metric, "disk-", 5)) {
        CHECK(chdir("/work") == 0);
        if (!strcmp(metric, "disk-write-fsync"))
            ns = file_io(0, 1);
        else if (!strcmp(metric, "disk-warm-read"))
            ns = positioned_io(WARM_SEQ_READ, 1);
        else if (!strcmp(metric, "disk-shuffled-read"))
            ns = positioned_io(SHUFFLED_READ, 1);
        else if (!strcmp(metric, "disk-shuffled-overwrite-fsync"))
            ns = positioned_io(SHUFFLED_OVERWRITE, 1);
        else
            return 1;
    } else {
        if (pvisor)
            CHECK(mkdir("/ram", 0755) == 0 || errno == EEXIST);
        if (!docker)
            CHECK(mount("tmpfs", "/ram", "tmpfs", 0, NULL) == 0);
        CHECK(chdir("/ram") == 0 && statfs(".", &fs) == 0 && fs.f_type == TMPFS_MAGIC);
        if (!strcmp(metric, "tmpfs-read"))
            ns = file_io(1, 0);
        else if (!strcmp(metric, "tmpfs-write"))
            ns = file_io(0, 0);
        else if (!strcmp(metric, "tmpfs-shuffled-read"))
            ns = positioned_io(SHUFFLED_READ, 0);
        else if (!strcmp(metric, "tmpfs-shuffled-overwrite"))
            ns = positioned_io(SHUFFLED_OVERWRITE, 0);
        else if (!strcmp(metric, "tmpfs-metadata"))
            ns = metadata();
        else if (!strcmp(metric, "tmpfs-dirscan"))
            ns = dirscan();
        else
            return 1;
    }
    CHECK(ns > 0);
    printf("VM_GUEST_OK %s %" PRIu64 "\n", condition, ns);
    CHECK(fflush(stdout) == 0);
    if (init) {
        CHECK(tcdrain(STDOUT_FILENO) == 0);
        CHECK(reboot(RB_AUTOBOOT) == 0);
    }
    return 0;
}
