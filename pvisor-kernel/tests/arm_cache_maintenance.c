// SPDX-License-Identifier: MPL-2.0
#include <stdint.h>
#include <stdio.h>

int main(void) {
    static _Alignas(64) unsigned char line[64];
    uint64_t ctr;
    __asm__ volatile("mrs %0, ctr_el0" : "=r"(ctr));
    if (!ctr)
        return 1;
    __asm__ volatile("dc cvau, %0\n"
                     "dsb ish\n"
                     "ic ivau, %0\n"
                     "dsb ish\n"
                     "isb" :: "r"(line) : "memory");
    puts("ARM_USER_CACHE_OK");
    return 0;
}
