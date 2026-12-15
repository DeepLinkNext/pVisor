/* B-VM-GUEST-ENG: static timer wake probe, Firecracker PID 1 or pVisor task. */
#define _GNU_SOURCE
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/utsname.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

static long now(void) {
    struct timespec t;
    assert(clock_gettime(CLOCK_MONOTONIC, &t) == 0);
    return t.tv_sec * 1000000000L + t.tv_nsec;
}

static void until(long ns) {
    struct timespec t = {ns / 1000000000L, ns % 1000000000L};
    assert(clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &t, NULL) == 0);
}

static long irqs(int init) {
    FILE *f = fopen(init ? "/proc/interrupts" : "/proc/stat", "r");
    assert(f);
    char *line = NULL;
    size_t cap = 0;
    long count = -1;
    while (getline(&line, &cap, f) > 0)
        if (sscanf(line, init ? " LOC: %ld" : "intr %ld", &count) == 1) break;
    free(line);
    assert(fclose(f) == 0 && count >= 0);
    return count;
}

int main(void) {
    int init = getpid() == 1;
    if (init) {
        assert(mount("proc", "/proc", "proc", 0, NULL) == 0);
        struct termios tty;
        assert(tcgetattr(0, &tty) == 0);
        cfmakeraw(&tty);
        assert(tcsetattr(0, TCSANOW, &tty) == 0);
    }
    struct utsname uts;
    assert(uname(&uts) == 0 && sysconf(_SC_NPROCESSORS_ONLN) == 1);
    setbuf(stdout, NULL);
    printf("READY %ld %s\n", irqs(init), uts.release);
    char line[80];
    while (fgets(line, sizeof(line), stdin)) {
        if (line[0] == 'Q') {
            puts("DONE");
            if (!init) return 0;
            reboot(RB_AUTOBOOT);
            abort();
        }
        if (line[0] == 'T') {
            printf("TIME %ld\n", now());
            continue;
        }
        long base, phase, late[200];
        assert(sscanf(line, "W %ld %ld", &base, &phase) == 2);
        assert(phase >= -2 && phase < 10000000 && base > now() + 20000000);
        until(base - 20000000);
        long first = irqs(init);
        if (phase == -2) {
            // Span the host window without waiting on a guest timer.
            while (now() < base + 2020000000L) {}
        } else if (phase >= 0) {
            for (int i = 0; i < 200; ++i) {
                long deadline = base + phase + i * 10000000L;
                until(deadline);
                late[i] = now() - deadline;
                assert(late[i] >= 0);
            }
        }
        if (phase != -2) until(base + 2020000000L);
        long last = irqs(init);
        // The host drains one console at a time outside the measurement window.
        assert(fgets(line, sizeof(line), stdin) && line[0] == 'R');
        printf("RESULT %ld", last - first);
        if (phase >= 0)
            for (int i = 0; i < 200; ++i) printf(" %ld", late[i] / 1000);
        putchar('\n');
    }
    abort();
}
