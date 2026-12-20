// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#undef NDEBUG
#include <assert.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <sys/mman.h>
#include <unistd.h>

static atomic_int stop;
static size_t page_size;

static void *new_page(void) {
    void *page = mmap(NULL, page_size, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(page != MAP_FAILED);
    return page;
}

static void *change_mappings(void *arg) {
    (void)arg;
    while (!atomic_load(&stop))
        assert(munmap(new_page(), page_size) == 0);
    return NULL;
}

int main(void) {
    alarm(20);
    page_size = (size_t)sysconf(_SC_PAGESIZE);
    pthread_t writer;
    assert(pthread_create(&writer, NULL, change_mappings, NULL) == 0);
    for (int i = 0; i < 500; ++i) {
        int fd = open("/proc/self/maps", O_RDONLY);
        assert(fd >= 0);
        // Fault during copy-out while procfs holds the VMAR read guard.
        void *page = new_page();
        assert(read(fd, page, page_size) > 0);
        assert(munmap(page, page_size) == 0);
        assert(close(fd) == 0);
    }
    atomic_store(&stop, 1);
    assert(pthread_join(writer, NULL) == 0);
    puts("MAPS_FAULT_OK");
    return 0;
}
