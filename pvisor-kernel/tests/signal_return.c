/* SPDX-License-Identifier: MPL-2.0 */
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#ifdef __x86_64__
#include <sys/user.h>
#endif
#include <sys/wait.h>
#include <unistd.h>

static volatile sig_atomic_t received;
static sigset_t usr1;

static void record_signal(int signo)
{
    if (signo != SIGUSR1)
        _exit(1);
    ++received;
}

static void install(void (*handler)(int), int flags)
{
    struct sigaction sa = {.sa_handler = handler, .sa_flags = flags};
    sigemptyset(&sa.sa_mask);
    assert(sigaction(SIGUSR1, &sa, NULL) == 0);
}

static void check_temporary_mask(void)
{
    sigset_t old, temporary, current, pending;
    assert(pthread_sigmask(SIG_BLOCK, &usr1, &old) == 0);
    assert(pthread_sigmask(SIG_SETMASK, NULL, &temporary) == 0);
    sigdelset(&temporary, SIGUSR1);

    /* No signal: normal ppoll return must still restore the old mask. */
    assert(ppoll(NULL, 0, &(struct timespec){0}, &temporary) == 0);
    assert(pthread_sigmask(SIG_SETMASK, NULL, &current) == 0);
    assert(sigismember(&current, SIGUSR1) == 1);

    assert(kill(getpid(), SIGUSR1) == 0);
    assert(sigpending(&pending) == 0 && sigismember(&pending, SIGUSR1) == 1);
    assert(received == 0);
    assert(sigsuspend(&temporary) == -1 && errno == EINTR);
    assert(received == 1);
    assert(pthread_sigmask(SIG_SETMASK, NULL, &current) == 0);
    assert(sigismember(&current, SIGUSR1) == 1);
    assert(pthread_sigmask(SIG_SETMASK, &old, NULL) == 0);
}

static volatile sig_atomic_t notify_fd;

static void notify_parent(int signo)
{
    record_signal(signo);
    if (write(notify_fd, "!", 1) != 1)
        _exit(1);
}

static void wait_for_blocked_read(pid_t child)
{
    char path[64], line[512];
    snprintf(path, sizeof(path), "/proc/%d/stat", child);
    for (;;) {
        FILE *f = fopen(path, "r");
        assert(f && fgets(line, sizeof(line), f));
        assert(fclose(f) == 0);
        char *end = strrchr(line, ')');
        assert(end && end[1] == ' ' && end[2] != 'Z');
        if (end[2] == 'S')
            return;
        sched_yield();
    }
}

static void check_interrupted_read(int flags)
{
    int data[2], events[2], status;
    char byte;
    assert(pipe(data) == 0 && pipe(events) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        close(events[0]);
        close(data[1]);
        notify_fd = events[1];
        install(notify_parent, flags);
        assert(write(events[1], "R", 1) == 1);
        ssize_t n = read(data[0], &byte, 1);
        if (flags == SA_RESTART)
            assert(n == 1 && byte == 'D');
        else
            assert(n == -1 && errno == EINTR);
        _exit(0);
    }
    close(data[0]);
    close(events[1]);
    assert(read(events[0], &byte, 1) == 1 && byte == 'R');
    wait_for_blocked_read(child);
    assert(kill(child, SIGUSR1) == 0);
    assert(read(events[0], &byte, 1) == 1 && byte == '!');
    if (flags == SA_RESTART)
        assert(write(data[1], "D", 1) == 1);
    assert(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    close(events[0]);
    close(data[1]);
}

enum { ROUNDS = 128 };

static void *syscall_loop(void *arg)
{
    int ack = *(int *)arg;
    pid_t pid = getpid();
    assert(pthread_sigmask(SIG_UNBLOCK, &usr1, NULL) == 0);
    for (int i = 0; i < ROUNDS; ++i) {
        assert(write(ack, "R", 1) == 1);
        while (received == i)
            assert(syscall(SYS_getpid) == pid);
        assert(received == i + 1);
    }
    return NULL;
}

static void check_concurrent_delivery(void)
{
    int ack[2];
    pthread_t thread;
    sigset_t old;
    received = 0;
    assert(pipe(ack) == 0);
    /* Only the syscall thread can receive the process-directed signals. */
    assert(pthread_sigmask(SIG_BLOCK, &usr1, &old) == 0);
    assert(pthread_create(&thread, NULL, syscall_loop, &ack[1]) == 0);
    for (int i = 0; i < ROUNDS; ++i) {
        char byte;
        assert(read(ack[0], &byte, 1) == 1 && byte == 'R');
        if (i % 2 == 0)
            assert(kill(getpid(), SIGUSR1) == 0);
        else
            assert(pthread_kill(thread, SIGUSR1) == 0);
    }
    assert(pthread_join(thread, NULL) == 0);
    assert(received == ROUNDS);
    assert(pthread_sigmask(SIG_SETMASK, &old, NULL) == 0);
    close(ack[0]);
    close(ack[1]);
}

static volatile sig_atomic_t continued;

static void record_continue(int signo)
{
    if (signo != SIGCONT)
        _exit(1);
    ++continued;
}

static int wait_for_exit(pid_t child)
{
    int status;
    for (int i = 0; i < 200; ++i) {
        pid_t rc = waitpid(child, &status, WNOHANG);
        assert(rc >= 0);
        if (rc == child)
            return status;
        usleep(10000);
    }
    assert(kill(child, SIGKILL) == 0);
    assert(waitpid(child, &status, 0) == child);
    assert(0 && "stopped child did not exit");
}

static void check_pending_job_control(void)
{
    sigset_t pending;
    pid_t pid = getpid();
    assert(kill(pid, SIGTSTP) == 0);
    assert(sigpending(&pending) == 0 && sigismember(&pending, SIGTSTP) == 1);
    assert(syscall(SYS_tgkill, pid, pid, SIGCONT) == 0);
    assert(sigpending(&pending) == 0 && sigismember(&pending, SIGTSTP) == 0);
    assert(sigismember(&pending, SIGCONT) == 1);
    assert(kill(pid, SIGTSTP) == 0);
    assert(sigpending(&pending) == 0 && sigismember(&pending, SIGCONT) == 0);
    assert(sigismember(&pending, SIGTSTP) == 1);
}

static void check_masked_continue(int thread_directed)
{
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        struct sigaction sa = {.sa_handler = record_continue};
        sigset_t mask, pending;
        sigemptyset(&sa.sa_mask);
        assert(sigaction(SIGCONT, &sa, NULL) == 0);
        sigemptyset(&mask);
        sigaddset(&mask, SIGCONT);
        sigaddset(&mask, SIGTSTP);
        assert(sigprocmask(SIG_BLOCK, &mask, NULL) == 0);
        check_pending_job_control();
        assert(raise(SIGSTOP) == 0);
        assert(continued == 0);
        assert(sigpending(&pending) == 0 && sigismember(&pending, SIGCONT) == 1);
        assert(sigismember(&pending, SIGTSTP) == 0);
        assert(sigprocmask(SIG_UNBLOCK, &mask, NULL) == 0);
        assert(continued == 1);
        _exit(0);
    }
    int status;
    assert(waitpid(child, &status, WUNTRACED) == child);
    assert(WIFSTOPPED(status) && WSTOPSIG(status) == SIGSTOP);
    if (thread_directed)
        assert(syscall(SYS_tgkill, child, child, SIGCONT) == 0);
    else
        assert(kill(child, SIGCONT) == 0);
    status = wait_for_exit(child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static void check_stopped_return(int signo, int ignore_continue)
{
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        if (ignore_continue)
            assert(signal(SIGCONT, SIG_IGN) != SIG_ERR);
        assert(raise(SIGSTOP) == 0);
        _exit(37);
    }
    int status;
    assert(waitpid(child, &status, WUNTRACED) == child);
    assert(WIFSTOPPED(status) && WSTOPSIG(status) == SIGSTOP);
    assert(kill(child, signo) == 0);
    status = wait_for_exit(child);
    if (signo == SIGKILL)
        assert(WIFSIGNALED(status) && WTERMSIG(status) == SIGKILL);
    else
        assert(WIFEXITED(status) && WEXITSTATUS(status) == 37);
}

#ifdef __x86_64__
enum { TRACED_RCX = 0x1234, TRACED_R11 = 0x5678 };

static void check_syscall_stops(void)
{
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        assert(ptrace(PTRACE_TRACEME, 0, NULL, NULL) == 0);
        assert(raise(SIGSTOP) == 0);
        long pid = SYS_getpid, cx;
        register long flags_reg __asm__("r11");
        __asm__ volatile("syscall" : "+a"(pid), "=c"(cx), "=r"(flags_reg) : : "cc", "memory");
        _exit(pid > 0 && cx == TRACED_RCX && flags_reg == TRACED_R11 ? 0 : 1);
    }
    int status;
    assert(waitpid(child, &status, 0) == child && WIFSTOPPED(status));
    assert(ptrace(PTRACE_SETOPTIONS, child, NULL, PTRACE_O_TRACESYSGOOD) == 0);
    int stops = 0;
    // libc may restore the signal mask before the explicit syscall.
    for (int i = 0; i < 12 && stops < 2; ++i) {
        assert(ptrace(PTRACE_SYSCALL, child, NULL, NULL) == 0);
        assert(waitpid(child, &status, 0) == child && WIFSTOPPED(status));
        assert(WSTOPSIG(status) == (SIGTRAP | 0x80));
        struct user_regs_struct regs;
        assert(ptrace(PTRACE_GETREGS, child, NULL, &regs) == 0);
        if (regs.orig_rax == SYS_getpid) {
            if (stops == 1) {
                assert(regs.rax == (unsigned long)child);
                // SYSRET would clobber the tracer's edits with RIP and RFLAGS.
                regs.rcx = TRACED_RCX;
                regs.r11 = TRACED_R11;
                assert(ptrace(PTRACE_SETREGS, child, NULL, &regs) == 0);
            }
            ++stops;
        }
    }
    assert(stops == 2);
    assert(ptrace(PTRACE_CONT, child, NULL, NULL) == 0);
    assert(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
#endif

int main(void)
{
    sigemptyset(&usr1);
    sigaddset(&usr1, SIGUSR1);
    assert(pthread_sigmask(SIG_UNBLOCK, &usr1, NULL) == 0);
    install(record_signal, 0);
    check_temporary_mask();
    check_interrupted_read(0);
    check_interrupted_read(SA_RESTART);
    check_concurrent_delivery();
    check_stopped_return(SIGCONT, 0);
    check_stopped_return(SIGCONT, 1);
    check_stopped_return(SIGKILL, 0);
    check_masked_continue(0);
    check_masked_continue(1);
#ifdef __x86_64__
    check_syscall_stops();
#endif
    puts("SIGNAL_RETURN_OK");
    return 0;
}
