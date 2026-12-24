// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pty.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <unistd.h>

#define SEND(fd, s) assert(write(fd, s, sizeof(s) - 1) == (ssize_t)sizeof(s) - 1)
#define EXPECT(fd, s) expect(fd, s, sizeof(s) - 1, __LINE__)

static void expect(int fd, const char *bytes, size_t length, int line)
{
    char buf[128];
    size_t done = 0;
    do {
        struct pollfd p = { .fd = fd, .events = POLLIN };
        if (poll(&p, 1, 1000) != 1 || !(p.revents & POLLIN)) {
            fprintf(stderr, "line %d: timeout after %zu bytes\n", line, done);
            assert(0);
        }
        ssize_t n = read(fd, buf, sizeof(buf));
        if (n < 0 || (n == 0 && length) || done + n > length ||
            memcmp(buf, bytes + done, n)) {
            fprintf(stderr, "line %d: unexpected read %zd at %zu\n", line, n, done);
            assert(0);
        }
        done += n;
    } while (done < length);
}

static void not_ready(int fd)
{
    struct pollfd p = { .fd = fd, .events = POLLIN };
    assert(poll(&p, 1, 20) == 0);
}

static void background_io(void)
{
    // The shell must not be PID 1, which does not count as a job-control parent.
    pid_t shell = fork();
    int status;
    assert(shell >= 0);
    if (shell) {
        assert(waitpid(shell, &status, 0) == shell && status == 0);
        return;
    }

    alarm(5);
    int master, slave;
    assert(setsid() >= 0);
    assert(openpty(&master, &slave, NULL, NULL, NULL) == 0);
    assert(ioctl(slave, TIOCSCTTY, 0) == 0);
    struct termios t;
    assert(tcgetattr(slave, &t) == 0);
    t.c_lflag |= TOSTOP;
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    pid_t reader = fork();
    assert(reader >= 0);
    char buf[2];
    if (!reader) {
        alarm(4);
        assert(setpgid(0, 0) == 0);
        sigset_t mask;
        sigemptyset(&mask);
        sigaddset(&mask, SIGTTIN);
        sigaddset(&mask, SIGTTOU);
        assert(signal(SIGTTIN, SIG_DFL) != SIG_ERR);
        assert(signal(SIGTTOU, SIG_DFL) != SIG_ERR);
        assert(sigprocmask(SIG_BLOCK, &mask, NULL) == 0);
        assert(read(slave, buf, 2) == -1 && errno == EIO);
        SEND(slave, "a");
        assert(signal(SIGTTIN, SIG_IGN) != SIG_ERR);
        assert(signal(SIGTTOU, SIG_IGN) != SIG_ERR);
        assert(sigprocmask(SIG_UNBLOCK, &mask, NULL) == 0);
        assert(read(slave, buf, 2) == -1 && errno == EIO);
        SEND(slave, "b");
        assert(signal(SIGTTIN, SIG_DFL) != SIG_ERR);
        assert(signal(SIGTTOU, SIG_DFL) != SIG_ERR);
        SEND(slave, "c");
        assert(read(slave, buf, 2) == 2 && !memcmp(buf, "x\n", 2));
        _exit(0);
    }
    assert(waitpid(reader, &status, WUNTRACED) == reader);
    assert(WIFSTOPPED(status) && WSTOPSIG(status) == SIGTTOU);
    EXPECT(master, "ab");
    t.c_lflag &= ~TOSTOP;
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    assert(kill(reader, SIGCONT) == 0);
    assert(waitpid(reader, &status, WUNTRACED) == reader);
    assert(WIFSTOPPED(status) && WSTOPSIG(status) == SIGTTIN);
    EXPECT(master, "c");
    assert(tcsetpgrp(slave, reader) == 0);
    SEND(master, "x\n");
    // The session leader's own group is orphaned and cannot take this input.
    assert(read(slave, buf, 2) == -1 && errno == EIO);
    assert(kill(reader, SIGCONT) == 0);
    assert(waitpid(reader, &status, 0) == reader && status == 0);
    _exit(0);
}

static void terminal_signals(int master, int slave)
{
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGINT);
    sigaddset(&mask, SIGWINCH);
    assert(sigprocmask(SIG_BLOCK, &mask, NULL) == 0);
    assert(ioctl(slave, TIOCSCTTY, 0) == 0);
    assert(tcgetpgrp(slave) == getpgrp());
    struct termios t;
    assert(tcgetattr(slave, &t) == 0);
    t.c_iflag = 0;
    t.c_lflag |= ICANON | ISIG;
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    SEND(master, "discard\003keep\n");
    assert(sigtimedwait(&mask, NULL, &(struct timespec){ .tv_sec = 1 }) == SIGINT);
    EXPECT(slave, "keep\n");
    t.c_lflag |= NOFLSH;
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    SEND(master, "ab\003cd\n");
    assert(sigtimedwait(&mask, NULL, &(struct timespec){ .tv_sec = 1 }) == SIGINT);
    EXPECT(slave, "abcd\n");

    struct winsize size = { .ws_row = 31, .ws_col = 99 }, got;
    assert(ioctl(master, TIOCSWINSZ, &size) == 0);
    assert(sigtimedwait(&mask, NULL, &(struct timespec){ .tv_sec = 1 }) == SIGWINCH);
    assert(ioctl(slave, TIOCGWINSZ, &got) == 0);
    assert(got.ws_row == 31 && got.ws_col == 99);
    assert(ioctl(slave, TIOCSWINSZ, &size) == 0);
    assert(sigtimedwait(&mask, NULL, &(struct timespec){ .tv_nsec = 20000000 }) == -1);
    assert(errno == EAGAIN);
}

int main(void)
{
    alarm(10);
    background_io();
    if (getsid(0) != getpid())
        assert(setsid() >= 0);
    int master, slave;
    assert(openpty(&master, &slave, NULL, NULL, NULL) == 0);
    struct termios t;
    assert(tcgetattr(slave, &t) == 0);
    SEND(master, "中文\t\0\033[A\r");
    EXPECT(slave, "中文\t\0\033[A\n");
    EXPECT(master, "中文\t^@^[[A\r\n");
    SEND(master, "ab\177c\025d\n");
    EXPECT(slave, "d\n");
    EXPECT(master, "ab\b \bc\b \b\b \bd\r\n");
    SEND(master, "a b\027x\026\004\n");
    EXPECT(slave, "a x\004\n");
    EXPECT(master, "a b\b \bx^\b^D\r\n");

    t.c_iflag |= IUTF8;
    t.c_cc[VMIN] = 8;
    t.c_cc[VEOL] = ';';
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    SEND(master, "好\177x;y\n");
    EXPECT(slave, "x;");
    EXPECT(slave, "y\n");
    EXPECT(master, "好\b \bx;y\r\n");
    SEND(master, "abc\004\004");
    EXPECT(master, "abc");
    char buf[3];
    assert(read(slave, buf, sizeof(buf)) == 3 && !memcmp(buf, "abc", 3));
    EXPECT(slave, "");
    not_ready(slave);
    not_ready(master);

    t.c_lflag &= ~ECHO;
    t.c_lflag |= ECHONL;
    t.c_iflag |= IGNCR;
    t.c_oflag &= ~ONLCR;
    t.c_cc[VMIN] = 0;
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    assert(fcntl(slave, F_SETFL, O_NONBLOCK) == 0);
    SEND(master, "a\rb\n");
    EXPECT(slave, "ab\n");
    EXPECT(master, "\n");
    assert(read(slave, buf, 1) == -1 && errno == EAGAIN);
    SEND(slave, "x\n");
    EXPECT(master, "x\n");

    t.c_cc[VEOF] = 0;
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    SEND(master, "abc\0d;end\n");
    EXPECT(master, "\n");
    t.c_cc[VEOL] = 0;
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    assert(read(slave, buf, 3) == 3 && !memcmp(buf, "abc", 3));
    EXPECT(slave, "\0d;");
    EXPECT(slave, "end\n");
    SEND(master, "pending");
    not_ready(slave);
    cfmakeraw(&t);
    t.c_oflag |= ONLCR;
    t.c_cc[VMIN] = 3;
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    EXPECT(slave, "pending");
    SEND(master, "raw");
    struct pollfd ready = { .fd = slave, .events = POLLIN };
    assert(poll(&ready, 1, 1000) == 1 && ready.revents == POLLIN);
    t.c_lflag |= ICANON;
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    EXPECT(slave, "raw");
    t.c_lflag &= ~ICANON;
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    SEND(slave, "\0\r\n\377");
    EXPECT(master, "\0\r\n\377");
    SEND(master, "ab");
    not_ready(slave);
    assert(read(slave, buf, 3) == 2 && !memcmp(buf, "ab", 2));
    SEND(master, "\0\004\r");
    EXPECT(slave, "\0\004\r");
    t.c_iflag |= INLCR | ISTRIP;
    t.c_oflag |= OPOST | OCRNL;
    assert(tcsetattr(slave, TCSANOW, &t) == 0);
    SEND(master, "\301\nB");
    EXPECT(slave, "A\rB");
    SEND(slave, "\r\n");
    EXPECT(master, "\n\r\n");
    terminal_signals(master, slave);
    puts("TERMINAL_EDGES_OK");
    return 0;
}
