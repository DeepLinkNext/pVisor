// SPDX-License-Identifier: MPL-2.0
// Run in a fresh writable directory, once on Linux and once on the Rust guest.
#include <assert.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static void create(const char *name, char content) {
    int fd = open(name, O_CREAT | O_EXCL | O_WRONLY, 0600);
    assert(fd >= 0 && write(fd, &content, 1) == 1 && close(fd) == 0);
}

static void verify(const char *name, char content) {
    char bytes[2];
    int fd = open(name, O_RDONLY);
    assert(fd >= 0 && read(fd, bytes, sizeof(bytes)) == 1 && bytes[0] == content);
    assert(close(fd) == 0);
}

int main(int argc, char **argv) {
    assert(argc == 2 && (!strcmp(argv[1], "linux") || !strcmp(argv[1], "rngk")));
    int linux_names = !strcmp(argv[1], "linux");
    const char *names[] = {"name-\xef\xbf\xbd", "name-\xfe", "name-\xff"};
    create(names[0], '0');
    for (int i = 1; i < 3; i++) {
        if (linux_names) {
            create(names[i], '0' + i);
            verify(names[i], '0' + i);
        } else {
            assert(open(names[i], O_CREAT | O_EXCL | O_WRONLY, 0600) == -1 && errno == EINVAL);
            assert(open(names[i], O_WRONLY | O_TRUNC) == -1 && errno == EINVAL);
            assert(rename(names[0], names[i]) == -1 && errno == EINVAL);
            assert(link(names[i], "alias") == -1 && errno == EINVAL);
            assert(symlink(names[i], "alias") == -1 && errno == EINVAL);
            assert(unlink(names[i]) == -1 && errno == EINVAL);
        }
        verify(names[0], '0');
    }
    DIR *dir = opendir(".");
    assert(dir);
    int seen[3] = {0};
    errno = 0;
    for (struct dirent *entry; (entry = readdir(dir));) {
        for (int i = 0; i < 3; i++) {
            if (!strcmp(entry->d_name, names[i]))
                seen[i]++;
        }
    }
    assert(!errno && closedir(dir) == 0);
    assert(seen[0] == 1 && seen[1] == linux_names && seen[2] == linux_names);
    if (linux_names) {
        assert(unlink(names[1]) == 0);
        verify(names[2], '2');
        assert(unlink(names[2]) == 0);
    }
    verify(names[0], '0');
    assert(unlink(names[0]) == 0);
    puts("BYTE_NAMES_OK");
}
