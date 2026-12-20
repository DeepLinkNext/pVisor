// SPDX-License-Identifier: MPL-2.0
// Run with the disposable host fixture in fs_trace.py.
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    const char *trace = "/proc/rngk_fs_trace";
    if (argc == 2 && !strcmp(argv[1], "off")) {
        assert(access(trace, F_OK) == -1 && errno == ENOENT);
        return 0;
    }
    int flags = O_CREAT | O_EXCL | O_RDWR;
    assert(open("/work/existing", flags | O_TRUNC, 0600) == -1 && errno == EEXIST);
    assert(open("/work/dangling", flags, 0600) == -1 && errno == EEXIST);
    assert(open("/work/.", flags, 0600) == -1 && errno == EEXIST);
    assert(open("/work/missing/", flags, 0600) == -1 && errno == EISDIR);
    int fd = open("/work/first", O_RDONLY);
    assert(fd >= 0);
    struct stat st;
    assert(fstat(fd, &st) == 0 && st.st_nlink == 2);
    assert(unlink("/work/first") == 0);
    assert(fstat(fd, &st) == 0 && st.st_nlink == 1);
    assert(unlink("/work/second") == 0);
    assert(fstat(fd, &st) == 0 && st.st_nlink == 0);
    char bytes[3];
    assert(pread(fd, bytes, 3, 0) == 3 && !memcmp(bytes, "abc", 3));
    assert(close(fd) == 0);
    for (int i = 0; i < 32; ++i) {
        char name[32];
        snprintf(name, sizeof(name), "/work/new%d", i);
        fd = open(name, flags, 0600);
        assert(fd >= 0 && close(fd) == 0);
        assert(stat(name, &st) == 0 && st.st_size == 0);
        assert(unlink(name) == 0);
    }

    fd = open(trace, O_RDONLY);
    assert(fd >= 0);
    char buf[4093];
    ssize_t n;
    while ((n = read(fd, buf, sizeof(buf))) > 0)
        assert(fwrite(buf, 1, n, stdout) == (size_t)n);
    assert(n == 0 && close(fd) == 0 && fflush(stdout) == 0);
    assert(setgid(65534) == 0 && setuid(65534) == 0);
    assert(open(trace, O_RDONLY) == -1 && errno == EACCES);
    assert(open("/work/existing", flags, 0600) == -1 && errno == EEXIST);
    assert(open("/work/denied", flags, 0600) == -1 && errno == EACCES);
    return 0;
}
