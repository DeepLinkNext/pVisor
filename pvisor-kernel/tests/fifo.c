// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

int main(void) {
    alarm(10);
    char dir[] = "/tmp/fifo-XXXXXX";
    assert(mkdtemp(dir) && chdir(dir) == 0);
    umask(0027);
    assert(mkfifo("tokens", 0666) == 0);
    struct stat st;
    assert(stat("tokens", &st) == 0 && S_ISFIFO(st.st_mode));
    assert((st.st_mode & 0777) == 0640);
    assert(mkfifo("tokens", 0600) < 0 && errno == EEXIST);
    assert(open("tokens", O_WRONLY | O_NONBLOCK) < 0 && errno == ENXIO);

    int fd = open("tokens", O_RDWR);
    assert(fd >= 0 && write(fd, "+", 1) == 1);
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        assert(close(fd) == 0);
        int reader = open("tokens", O_RDONLY);
        char token;
        assert(reader >= 0 && read(reader, &token, 1) == 1 && token == '+');
        _exit(0);
    }
    int status;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(rename("tokens", "renamed") == 0);
    assert(chmod("renamed", 0600) == 0);
    assert(stat("renamed", &st) == 0 && (st.st_mode & 0777) == 0600);
    assert(unlink("renamed") == 0);
    assert(mkfifo("renamed", 0600) == 0);
    assert(open("renamed", O_WRONLY | O_NONBLOCK) < 0 && errno == ENXIO);
    char token;
    assert(write(fd, "x", 1) == 1 && read(fd, &token, 1) == 1 && token == 'x');
    assert(close(fd) == 0);
    assert(unlink("renamed") == 0);
    assert(chdir("/") == 0 && rmdir(dir) == 0);
    puts("FIFO_OK");
    return 0;
}
