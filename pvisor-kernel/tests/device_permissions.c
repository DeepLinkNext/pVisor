// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pty.h>
#include <semaphore.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void metadata(const char *path, mode_t mode, uid_t uid, gid_t gid) {
    struct stat st;
    assert(stat(path, &st) == 0);
    assert((st.st_mode & 07777) == mode && st.st_uid == uid && st.st_gid == gid);
}

static void wait_ok(pid_t child) {
    int status;
    assert(child > 0 && waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static void mounts(void) {
    assert(mount("tmpfs", "/tmp", "tmpfs", 0, "mode=0899") == -1 && errno == EINVAL);
    assert(mount("tmpfs", "/tmp", "tmpfs", 0, "uid=4294967295") == -1 && errno == EINVAL);
    assert(mount("tmpfs", "/tmp", "tmpfs", 0, "size=1m,mode=1770,uid=123,gid=456") == 0);
    metadata("/tmp", 01770, 123, 456);
    assert(umount("/tmp") == 0);
    assert(mount("devpts", "/tmp", "devpts", 0,
                 "newinstance,ptmxmode=0666,uid=1001,gid=44,mode=0620,max=1") == 0);
    metadata("/tmp/ptmx", 0666, 0, 0);
    int master = open("/tmp/ptmx", O_RDWR | O_NOCTTY);
    assert(master >= 0);
    metadata("/tmp/0", 0620, 1001, 44);
    assert(open("/tmp/ptmx", O_RDWR | O_NOCTTY) == -1 && errno == ENOSPC);
    assert(close(master) == 0 && umount("/tmp") == 0);
    assert(mount("devpts", "/tmp", "devpts", 0, "newinstance,max=0") == 0);
    metadata("/tmp/ptmx", 0000, 0, 0);
    master = open("/tmp/ptmx", O_RDWR | O_NOCTTY);
    assert(master >= 0 && close(master) == 0 && umount("/tmp") == 0);
}

static void shared_memory(void) {
    assert(unlink("/dev/shm/other") == -1 && errno == EPERM);
    assert(rmdir("/dev/shm/other-dir") == -1 && errno == EPERM);
    assert(rename("/dev/shm/other", "/dev/shm/moved") == -1 && errno == EPERM);
    assert(unlink("/dev/shm/owned/other") == 0);
    int fd = shm_open("/own", O_RDWR | O_CREAT | O_EXCL, 0600);
    assert(fd >= 0 && ftruncate(fd, 4096) == 0);
    assert(shm_unlink("/own") == 0 && close(fd) == 0);
    sem_t *sem = sem_open("/own-sem", O_CREAT | O_EXCL, 0600, 1);
    assert(sem != SEM_FAILED && sem_trywait(sem) == 0);
    assert(sem_close(sem) == 0 && sem_unlink("/own-sem") == 0);
    assert(mkdir("/dev/shm/own-dir", 0700) == 0 && rmdir("/dev/shm/own-dir") == 0);
    fd = open("/dev/shm", O_TMPFILE | O_RDWR, 0600);
    assert(fd >= 0 && close(fd) == 0);

    fd = memfd_create("permissions", MFD_ALLOW_SEALING);
    struct stat st;
    assert(fd >= 0 && fstat(fd, &st) == 0);
    assert(st.st_uid == getuid() && st.st_gid == getgid() && st.st_nlink == 0);
    assert(fchmod(fd, 0600) == 0);
    char path[64];
    snprintf(path, sizeof(path), "/proc/self/fd/%d", fd);
    int alias = open(path, O_RDWR);
    assert(alias >= 0 && close(alias) == 0);
    assert(ftruncate(fd, 4096) == 0 && fcntl(fd, F_ADD_SEALS, F_SEAL_WRITE) == 0);
    char *view = mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, 0);
    assert(view != MAP_FAILED && !view[0]);
    assert(mprotect(view, 4096, PROT_READ | PROT_WRITE) == -1 && errno == EACCES);
    assert(mmap(view, 4096, PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, 0) == MAP_FAILED && errno == EPERM);
    assert(!view[0] && munmap(view, 4096) == 0 && close(fd) == 0);
}

static long now_ms(void) {
    struct timespec t;
    assert(clock_gettime(CLOCK_MONOTONIC, &t) == 0);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void raw(int fd, int min, int time) {
    struct termios t;
    assert(tcgetattr(fd, &t) == 0);
    cfmakeraw(&t);
    t.c_cc[VMIN] = min;
    t.c_cc[VTIME] = time;
    assert(tcsetattr(fd, TCSANOW, &t) == 0);
}

static void terminal(void) {
    int master, slave;
    char path[128], buf[16];
    assert(openpty(&master, &slave, path, NULL, NULL) == 0);
    metadata(path, 0600, getuid(), getgid());
    int peer = ioctl(master, TIOCGPTPEER, O_RDWR | O_NOCTTY | O_CLOEXEC);
    assert(peer >= 0 && close(peer) == 0);

    // ICANON ignores both control characters.
    struct termios t;
    assert(tcgetattr(slave, &t) == 0);
    t.c_lflag |= ICANON;
    t.c_cc[VMIN] = 8;
    t.c_cc[VTIME] = 0;
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    assert(write(master, "x\n", 2) == 2);
    assert(read(slave, buf, sizeof(buf)) == 2 && !memcmp(buf, "x\n", 2));

    struct iovec vec[] = {{buf, 2}, {buf + 2, 2}};
    assert(write(master, "a\nb\n", 4) == 4);
    assert(readv(slave, vec, 2) == 2 && !memcmp(buf, "a\n", 2));
    assert(readv(slave, vec, 2) == 2 && !memcmp(buf, "b\n", 2));
    assert(write(master, "discard\n", 8) == 8);
    struct pollfd p = {.fd = slave, .events = POLLIN};
    assert(poll(&p, 1, 500) == 1);
    assert(tcsetattr(slave, TCSAFLUSH, &t) == 0 && poll(&p, 1, 0) == 0);
    assert(tcsetattr(slave, TCSADRAIN, &t) == 0);

    raw(slave, 1, 0);
    assert(write(master, "ab", 2) == 2);
    assert(readv(slave, vec, 2) == 2 && !memcmp(buf, "ab", 2));
    raw(slave, 4, 1);
    assert(write(master, "abcd", 4) == 4);
    assert(readv(slave, vec, 2) == 4 && !memcmp(buf, "abcd", 4));

    raw(slave, 0, 0);
    assert(read(slave, buf, sizeof(buf)) == 0);
    raw(slave, 0, 1);
    long start = now_ms();
    assert(read(slave, buf, sizeof(buf)) == 0 && now_ms() - start >= 80);
    raw(slave, 2, 1);
    assert(write(master, "a", 1) == 1);
    start = now_ms();
    assert(read(slave, buf, sizeof(buf)) == 1 && buf[0] == 'a' && now_ms() - start >= 80);

    raw(slave, 3, 0);
    assert(write(master, "b", 1) == 1);
    assert(poll(&p, 1, 20) == 0);
    assert(read(slave, buf, 1) == 1 && buf[0] == 'b');
    assert(fcntl(slave, F_SETFL, O_NONBLOCK) == 0);
    assert(read(slave, buf, sizeof(buf)) == -1 && errno == EAGAIN);
    assert(write(master, "c", 1) == 1);
    assert(read(slave, buf, sizeof(buf)) == 1 && buf[0] == 'c');
    raw(slave, 0, 1);
    assert(read(slave, buf, sizeof(buf)) == -1 && errno == EAGAIN);
    assert(fcntl(slave, F_SETFL, 0) == 0);

    // The first byte arrives after VTIME. Only the gap after the last byte expires.
    raw(slave, 3, 2);
    start = now_ms();
    pid_t child = fork();
    if (child == 0) {
        usleep(300000);
        assert(write(master, "d", 1) == 1);
        usleep(100000);
        assert(write(master, "e", 1) == 1);
        _exit(0);
    }
    assert(child > 0 && read(slave, buf, sizeof(buf)) == 2);
    assert(!memcmp(buf, "de", 2) && now_ms() - start >= 560);
    wait_ok(child);
    assert(close(slave) == 0 && close(master) == 0);
    assert(access(path, F_OK) == -1 && errno == ENOENT);
}

int main(void) {
    alarm(12);
    mounts();
    metadata("/dev/shm", 01777, 0, 0);
    int fd = open("/dev/shm/other", O_CREAT | O_EXCL | O_RDWR, 0600);
    assert(fd >= 0 && close(fd) == 0 && mkdir("/dev/shm/other-dir", 0700) == 0);
    assert(mkdir("/dev/shm/owned", 0700) == 0);
    fd = open("/dev/shm/owned/other", O_CREAT | O_EXCL | O_RDWR, 0600);
    assert(fd >= 0 && close(fd) == 0);
    assert(chown("/dev/shm/owned", 12345, 12345) == 0);
    assert(chmod("/dev/shm/owned", 01777) == 0);
    pid_t child = fork();
    if (!child) {
        alarm(8);
        assert(setgid(12345) == 0 && setuid(12345) == 0);
        shared_memory();
        terminal();
        _exit(0);
    }
    wait_ok(child);
    assert(unlink("/dev/shm/other") == 0 && rmdir("/dev/shm/other-dir") == 0);
    assert(rmdir("/dev/shm/owned") == 0);
    puts("DEVICE_PERMISSIONS_OK");
    return 0;
}
