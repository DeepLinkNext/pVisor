// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/xattr.h>
#include <unistd.h>

int main(void) {
    alarm(10);
    char dir[] = "/tmp/wal-attrs-XXXXXX";
    assert(mkdtemp(dir) && chdir(dir) == 0);
    int fd = open("file", O_RDWR | O_CREAT | O_EXCL, 0600);
    assert(fd >= 0 && write(fd, "abc", 3) == 3);
    const char key[] = "user.probe";
    char value[1024], out[sizeof(value)];
    for (size_t i = 0; i < sizeof(value); ++i) value[i] = (char)i;
    assert(fsetxattr(fd, key, value, sizeof(value), XATTR_CREATE) == 0);
    assert(fsync(fd) == 0);
    assert(link("file", "alias") == 0);
    assert(rename("file", "moved") == 0);
    assert(getxattr("alias", key, NULL, 0) == sizeof(value));
    assert(lgetxattr("moved", key, out, sizeof(out) - 1) == -1 && errno == ERANGE);
    assert(getxattr("alias", key, out, sizeof(out)) == sizeof(value));
    assert(memcmp(value, out, sizeof(value)) == 0);
    assert(flistxattr(fd, NULL, 0) == sizeof(key));
    assert(listxattr("alias", out, sizeof(key)) == sizeof(key) && !memcmp(key, out, sizeof(key)));
    assert(unlink("moved") == 0);
    assert(setxattr("alias", key, "x", 1, XATTR_REPLACE) == 0);
    assert(fgetxattr(fd, key, out, sizeof(out)) == 1 && out[0] == 'x');
    assert(unlink("alias") == 0);
    int replacement = open("alias", O_RDWR | O_CREAT | O_EXCL, 0600);
    assert(replacement >= 0);
    assert(fsetxattr(replacement, key, "new", 3, XATTR_CREATE) == 0);
    assert(flistxattr(fd, out, sizeof(out)) == sizeof(key) && !memcmp(key, out, sizeof(key)));
    assert(fgetxattr(fd, key, out, sizeof(out)) == 1 && out[0] == 'x');
    assert(fsetxattr(fd, key, "", 0, XATTR_REPLACE) == 0);
    assert(fgetxattr(fd, key, out, sizeof(out)) == 0);
    assert(fremovexattr(fd, key) == 0);
    assert(fgetxattr(fd, key, out, sizeof(out)) == -1 && errno == ENODATA);
    assert(fgetxattr(replacement, key, out, sizeof(out)) == 3 && !memcmp(out, "new", 3));
    assert(close(replacement) == 0 && close(fd) == 0);

    assert(symlink("missing", "link") == 0 && rename("link", "new") == 0);
    assert(lsetxattr("new", key, "x", 1, 0) == -1 && errno == EPERM);
    assert(lgetxattr("new", key, out, sizeof(out)) == -1 && errno == ENODATA);
    assert(llistxattr("new", out, sizeof(out)) == 0);
    assert(lremovexattr("new", key) == -1 && errno == EPERM);
    struct timespec t[2] = {{12345, 0}, {34567, 0}};
    assert(utimensat(AT_FDCWD, "new", t, AT_SYMLINK_NOFOLLOW) == 0);
    struct stat st;
    assert(lstat("new", &st) == 0 && st.st_mtime == 34567 && st.st_atime == 12345);
    assert(stat("new", &st) == -1 && errno == ENOENT);
    puts("WAL_ATTRIBUTES_OK");
    return 0;
}
