/* SPDX-License-Identifier: MPL-2.0 */
#undef NDEBUG
#include <assert.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <unistd.h>

int main(int argc, char **argv) {
    assert(argc == 3);
    int first = open(argv[1], O_RDONLY | O_DIRECTORY);
    int second = open(argv[2], O_RDONLY | O_DIRECTORY);
    assert(first >= 0 && second >= 0);
    struct stat a, b, again;
    assert(fstat(first, &a) == 0 && fstat(second, &b) == 0);
    assert(a.st_dev != b.st_dev);
    assert(stat(argv[1], &again) == 0);
    assert(again.st_dev == a.st_dev && again.st_ino == a.st_ino);
    assert(close(first) == 0 && close(second) == 0);
    puts("VIRTIOFS_DEVICE_IDS_OK");
    return 0;
}
