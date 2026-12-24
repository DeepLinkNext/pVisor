// SPDX-License-Identifier: MPL-2.0
#include <stdio.h>

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    int a, b;
    unsigned c;
    if (sscanf(argv[argc - 1], "%d:%d:%u", &a, &b, &c) != 3) return 1;
    printf("%d:%d:%u\n", a, b, c);
    return 0;
}
