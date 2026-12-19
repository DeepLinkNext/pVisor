// SPDX-License-Identifier: MPL-2.0
// Run in a disposable two-vCPU guest with a PID 1 reaper.
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

static void require(int ok) {
    if (!ok) {
        perror("kill_fork");
        exit(2);
    }
}

int main(void) {
    int leaked = 0;
    for (int i = 0; i < 100; i++) {
        int pipefd[2];
        require(pipe(pipefd) == 0);
        pid_t leader = fork();
        require(leader >= 0);
        if (!leader) {
            close(pipefd[0]);
            require(setsid() > 0);
            // Increase the time between entry into fork and group insertion.
            volatile char *mem = malloc(16 << 20);
            require(mem != NULL);
            for (int j = 0; j < (16 << 20); j += 4096)
                mem[j] = 1;
            require(write(pipefd[1], "x", 1) == 1);
            pid_t child = fork();
            require(child >= 0);
            sleep(10);
            _exit(1);
        }
        close(pipefd[1]);
        char ready;
        require(read(pipefd[0], &ready, 1) == 1);
        if (i % 5)
            usleep(50 * (i % 5));
        require(kill(-leader, SIGKILL) == 0);
        struct pollfd p = { .fd = pipefd[0], .events = POLLIN };
        int done = poll(&p, 1, 200);
        require(done >= 0);
        if (!done) {
            // The unreaped leader pins the group number until waitpid.
            leaked++;
            require(kill(-leader, SIGKILL) == 0);
            require(poll(&p, 1, 2000) > 0);
        }
        require(p.revents & POLLHUP);
        int status;
        require(waitpid(leader, &status, 0) == leader);
        require(WIFSIGNALED(status) && WTERMSIG(status) == SIGKILL);
        close(pipefd[0]);
    }
    printf("trials=100 leaked=%d\n", leaked);
    return leaked != 0;
}
