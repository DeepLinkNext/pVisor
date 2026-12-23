// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <unistd.h>

static int resident(int fd, off_t offset, size_t page) {
    unsigned char vec = 0;
    void *p = mmap(NULL, page, PROT_READ, MAP_SHARED, fd, offset);
    assert(p != MAP_FAILED);
    assert(mincore(p, page, &vec) == 0);
    assert(munmap(p, page) == 0);
    return vec & 1;
}

int main(void) {
    size_t page = sysconf(_SC_PAGESIZE);
    unsigned char vec[3] = {0};
    char *mem = mmap(NULL, 3 * page, PROT_READ | PROT_WRITE,
                     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(mem != MAP_FAILED);
    assert(mincore(mem + 1, 1, vec) < 0 && errno == EINVAL);
    assert(mincore(mem, 0, vec) == 0);
    mem[page] = 1;
    assert(mincore(mem, 2 * page + 1, vec) == 0);
    assert(!(vec[0] & 1) && (vec[1] & 1) && !(vec[2] & 1));
    assert(munmap(mem + page, page) == 0);
    assert(mincore(mem, 3 * page, vec) < 0 && errno == ENOMEM);
    assert(munmap(mem, 3 * page) == 0);

    char name[] = "/tmp/residency-XXXXXX";
    int fd = mkstemp(name);
    assert(fd >= 0);
    assert(pwrite(fd, "a", 1, 0) == 1);
    assert(resident(fd, 0, page));
    assert(pwrite(fd, "b", 1, page) == 1);
    assert(fsync(fd) == 0);
    assert(posix_fadvise(fd, 1, page - 1, POSIX_FADV_DONTNEED) == 0);
    assert(resident(fd, 0, page));
    assert(posix_fadvise(fd, page, 0, POSIX_FADV_DONTNEED) == 0);
    assert(resident(fd, 0, page) && !resident(fd, page, page));
    char c;
    assert(pread(fd, &c, 1, page) == 1 && c == 'b');
    assert(resident(fd, page, page));
    assert(posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED) == 0);
    assert(!resident(fd, 0, page) && !resident(fd, page, page));
    assert(pread(fd, &c, 1, 0) == 1 && c == 'a');
    assert(close(fd) == 0 && unlink(name) == 0);
    puts("MINCORE_OK");
    return 0;
}
