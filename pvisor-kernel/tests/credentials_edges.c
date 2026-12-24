// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static void *set_dumpable(void *unused) {
    (void)unused;
    assert(prctl(PR_SET_DUMPABLE, 0L) == 0);
    return NULL;
}

static void wait_ok(pid_t child) {
    int status;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static void check_groups(void) {
    gid_t ids[] = {17, 8, 17};
    assert(syscall(SYS_setgroups, 3, ids) == 0);
    ids[1] = (gid_t)-1;
    assert(syscall(SYS_setgroups, 3, ids) == -1 && errno == EINVAL);
    assert(syscall(SYS_setgroups, 65537, ids) == -1 && errno == EINVAL);
    assert(syscall(SYS_setgroups, 1, NULL) == -1 && errno == EFAULT);
    assert(getgroups(0, NULL) == 3);
    assert(getgroups(2, ids) == -1 && errno == EINVAL && ids[0] == 17);
    assert(getgroups(3, ids) == 3 && ids[0] == 8 && ids[1] == 17 && ids[2] == 17);
}

static void check_group_access(void) {
    char path[] = "/dev/shm/groups-XXXXXX";
    int fd = mkstemp(path);
    assert(fd >= 0 && fchown(fd, 0, 17) == 0 && fchmod(fd, 0040) == 0);
    assert(close(fd) == 0);
    for (int member = 0; member <= 1; ++member) {
        pid_t child = fork();
        assert(child >= 0);
        if (!child) {
            if (!member) assert(syscall(SYS_setgroups, 0, NULL) == 0);
            assert(setgid(23) == 0 && setuid(42) == 0);
            fd = open(path, O_RDONLY);
            if (member) assert(fd >= 0);
            else assert(fd == -1 && errno == EACCES);
            _exit(0);
        }
        wait_ok(child);
    }
    assert(unlink(path) == 0);
}

int main(int argc, char **argv) {
    (void)argv;
    alarm(10);
    assert(prctl(PR_GET_DUMPABLE) == 1);
    if (argc == 2) {
        assert(getgroups(0, NULL) == 3);
        return 0;
    }
    assert(getgroups(0, NULL) == 0);
    check_groups();
    check_group_access();
    pthread_t thread;
    assert(pthread_create(&thread, NULL, set_dumpable, NULL) == 0);
    assert(pthread_join(thread, NULL) == 0);
    assert(prctl(PR_GET_DUMPABLE) == 0);
    assert(prctl(PR_SET_DUMPABLE, 2L) == -1 && errno == EINVAL);
    assert(prctl(PR_GET_DUMPABLE) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        assert(prctl(PR_GET_DUMPABLE) == 0);
        assert(prctl(PR_SET_DUMPABLE, 1L) == 0);
        assert(syscall(SYS_setgroups, 0, NULL) == 0 && getgroups(0, NULL) == 0);
        assert(prctl(PR_GET_DUMPABLE) == 1);
        assert(setgid(23) == 0 && prctl(PR_GET_DUMPABLE) == 0);
        _exit(0);
    }
    wait_ok(child);
    assert(prctl(PR_GET_DUMPABLE) == 0 && getgroups(0, NULL) == 3);
    child = fork();
    assert(child >= 0);
    if (!child) {
        execl("/probe", "probe", "exec", (char *)NULL);
        _exit(1);
    }
    wait_ok(child);
    puts("CREDENTIALS_OK");
    return 0;
}
