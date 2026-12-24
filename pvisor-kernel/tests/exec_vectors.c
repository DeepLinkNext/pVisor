// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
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

static void check_exec_at(int fd, const char *path, int flags, void *args,
                          void *vars, int expected_exit) {
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        if (fd == AT_FDCWD)
            syscall(SYS_execve, path, args, vars);
        else
            syscall(SYS_execveat, fd, path, args, vars, flags);
        _exit(127);
    }
    int status;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == expected_exit);
}

static void check_exec(void *args, void *vars, int expected_exit) {
    check_exec_at(AT_FDCWD, "/probe", 0, args, vars, expected_exit);
}

static void check_execfn(void) {
    char *args[] = {"not-the-filename", NULL};
    char *vars[] = {"EXPECTED_EXECFN=./probe", NULL};
    assert(chdir("/") == 0);
    check_exec_at(AT_FDCWD, "./probe", 0, args, vars, 0);

    char script[] = "/tmp/execfn-XXXXXX";
    int script_fd = mkstemp(script);
    assert(script_fd >= 0);
    assert(write(script_fd, "#!/probe\n", 9) == 9);
    assert(fchmod(script_fd, 0700) == 0);
    assert(close(script_fd) == 0);
    char expected[128];
    snprintf(expected, sizeof(expected), "EXPECTED_EXECFN=%s", script);
    vars[0] = expected;
    check_exec_at(AT_FDCWD, script, 0, args, vars, 0);
    assert(unlink(script) == 0);

    int fd = open("/probe", O_PATH | O_CLOEXEC);
    assert(fd >= 0);
    snprintf(expected, sizeof(expected), "EXPECTED_EXECFN=/dev/fd/%d", fd);
    check_exec_at(fd, "", AT_EMPTY_PATH, args, vars, 0);
    assert(close(fd) == 0);

    fd = open("/", O_DIRECTORY | O_RDONLY);
    assert(fd >= 0);
    snprintf(expected, sizeof(expected), "EXPECTED_EXECFN=/dev/fd/%d/probe", fd);
    check_exec_at(fd, "probe", 0, args, vars, 0);
    assert(close(fd) == 0);
}

static void check_error(void *args, void *vars, int expected_errno) {
    assert(syscall(SYS_execve, "/probe", args, vars) == -1);
    assert(errno == expected_errno);
}

static void check_total_budget(void) {
    struct rlimit saved;
    assert(getrlimit(RLIMIT_STACK, &saved) == 0);
    struct rlimit small = {.rlim_cur = 512 * 1024, .rlim_max = saved.rlim_max};
    assert(setrlimit(RLIMIT_STACK, &small) == 0);
    char *chunk = malloc(65536);
    assert(chunk);
    memset(chunk, 'a', 65535);
    chunk[65535] = '\0';
    char *args[] = {"empty-env", chunk, NULL};
    char *vars[] = {chunk, NULL};
    check_exec(args, NULL, 0);
    check_error(args, vars, E2BIG);
    // The strings alone fit, but the pointer array does not.
    char **many = calloc(16385, sizeof(*many));
    assert(many);
    for (int i = 0; i < 16384; ++i)
        many[i] = "";
    many[0] = "unexpected-exec";
    check_error(many, NULL, E2BIG);
    free(many);
    free(chunk);
    assert(setrlimit(RLIMIT_STACK, &saved) == 0);
}

int main(int argc, char **argv, char **envp) {
    if (argc > 0 && strcmp(argv[0], "unexpected-exec") == 0)
        return 1;
    const char *execfn = (const char *)getauxval(AT_EXECFN);
    assert(execfn && *execfn);
    const char *expected = getenv("EXPECTED_EXECFN");
    if (expected) {
        assert(strcmp(execfn, expected) == 0);
        assert(argc > 0 && strcmp(argv[0], expected) != 0);
        return 0;
    }
    if (argc > 0 && strcmp(argv[0], "check-vectors") == 0) {
        assert(strcmp(execfn, "/probe") == 0);
        for (int i = 0; i < argc; ++i) {
            assert(strcmp(argv[i], arg(i)) == 0);
            assert(envp[i] && strcmp(envp[i], env(i)) == 0);
        }
        assert(envp[argc] == NULL);
        return argc;
    }
    if (argc > 0 && strcmp(argv[0], "empty-env") == 0)
        return envp[0] == NULL ? 0 : 1;
    if (envp[0] && strcmp(envp[0], "CHECK_EMPTY_ARGV=1") == 0) {
        assert(strcmp(execfn, "/probe") == 0);
        return argc == 0 || (argc == 1 && argv[0][0] == '\0') ? 0 : 1;
    }

    check_execfn();
    check_total_budget();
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
    // Terminate the vector before the guard so only the string exceeds its limit.
    put(guard - 2 * width, 0, long_arg);
    put(guard - 2 * width, 1, NULL);
    check_error(guard - 2 * width, NULL, E2BIG);
    check_error(empty_args, guard - 2 * width, E2BIG);
    free(long_arg);
    assert(munmap(base, 6 * page) == 0);
    puts("EXEC_VECTORS_OK");
    return 0;
}
