// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static char *arg(size_t i) {
    return i == 0 ? "check-vectors" : (i % 2 ? "odd" : "even");
}

static char *env(size_t i) {
    return i % 2 ? "ODD=1" : "EVEN=0";
}

static void put(char *array, size_t index, char *value) {
    memcpy(array + index * sizeof(value), &value, sizeof(value));
}

static void check_exec(void *args, void *vars, int expected_exit) {
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        syscall(SYS_execve, "/probe", args, vars);
        _exit(127);
    }
    int status;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == expected_exit);
}

static void check_error(void *args, void *vars, int expected_errno) {
    assert(syscall(SYS_execve, "/probe", args, vars) == -1);
    assert(errno == expected_errno);
}

int main(int argc, char **argv, char **envp) {
    if (argc > 0 && strcmp(argv[0], "check-vectors") == 0) {
        for (int i = 0; i < argc; ++i) {
            assert(strcmp(argv[i], arg(i)) == 0);
            assert(envp[i] && strcmp(envp[i], env(i)) == 0);
        }
        assert(envp[argc] == NULL);
        return argc;
    }
    if (argc > 0 && strcmp(argv[0], "empty-env") == 0)
        return envp[0] == NULL ? 0 : 1;
    if (envp[0] && strcmp(envp[0], "CHECK_EMPTY_ARGV=1") == 0)
        return argc == 0 || (argc == 1 && argv[0][0] == '\0') ? 0 : 1;

    size_t page = (size_t)sysconf(_SC_PAGESIZE);
    size_t width = sizeof(char *);
    char *base = mmap(NULL, 6 * page, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(base != MAP_FAILED);
    char *guard = base + 2 * page;
    assert(mprotect(guard, page, PROT_NONE) == 0);
    assert(mprotect(guard + 3 * page, page, PROT_NONE) == 0);
    const size_t counts[] = {1, 15, 16, 17, 33};
    for (size_t j = 0; j < sizeof(counts) / sizeof(counts[0]); ++j) {
        size_t n = counts[j];
        char *starts[] = {guard - (n + 1) * width,
                          guard - (n + 1) * width - 1,
                          base + page - width / 2};
        for (size_t k = 0; k < sizeof(starts) / sizeof(starts[0]); ++k) {
            char *args = starts[k], *vars = args + 3 * page;
            for (size_t i = 0; i < n; ++i) {
                put(args, i, arg(i));
                put(vars, i, env(i));
            }
            put(args, n, NULL);
            put(vars, n, NULL);
            check_exec(args, vars, (int)n);
        }
    }

    char *empty_args[] = {"empty-env", NULL};
    char *empty_vars[] = {"CHECK_EMPTY_ARGV=1", NULL};
    put(guard - width, 0, NULL);
    check_exec(empty_args, NULL, 0);
    check_exec(empty_args, guard - width, 0);
    check_exec(NULL, empty_vars, 0);
    check_exec(guard - width, empty_vars, 0);

    put(guard - width, 0, arg(0));
    check_error(guard - width, NULL, EFAULT);
    check_error(empty_args, guard - width, EFAULT);
    check_error(guard - width / 2, NULL, EFAULT);
    size_t limit = 32 * page;
    char *long_arg = malloc(limit + 1);
    assert(long_arg);
    memset(long_arg, 'x', limit);
    long_arg[limit] = '\0';
    put(guard - width, 0, long_arg);
    check_error(guard - width, NULL, E2BIG);
    check_error(empty_args, guard - width, E2BIG);
    free(long_arg);
    assert(munmap(base, 6 * page) == 0);
    puts("EXEC_VECTORS_OK");
    return 0;
}
