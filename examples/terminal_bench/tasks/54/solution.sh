#!/bin/bash
set -euo pipefail
mkdir -p /app/polyglot
cd /app/polyglot
rm -f cmain
cat > main.py.c <<'SOURCE'
#if 0
import sys

if hasattr(sys, "set_int_max_str_digits"):
    sys.set_int_max_str_digits(0)
a, b = 0, 1
for _ in range(int(sys.argv[1])):
    a, b = b, a + b
print(a)

r""" "
#endif
#include <stdio.h>
#include <stdlib.h>

int main(int argc, char **argv) {
    if (argc != 2) return 1;
    char *end;
    long n = strtol(argv[1], &end, 10);
    if (end == argv[1] || *end || n < 0) return 1;

    // Little-endian decimal digits; each addition grows by at most one digit.
    unsigned char *a = calloc((size_t)n + 1, 1);
    unsigned char *b = calloc((size_t)n + 1, 1);
    if (!a || !b) return 1;
    b[0] = 1;
    size_t digits = 1;
    for (long i = 0; i < n; ++i) {
        int carry = 0;
        for (size_t j = 0; j < digits; ++j) {
            int sum = a[j] + b[j] + carry;
            a[j] = sum % 10;
            carry = sum / 10;
        }
        if (carry) a[digits++] = carry;
        unsigned char *tmp = a;
        a = b;
        b = tmp;
    }
    while (digits > 1 && !a[digits - 1]) --digits;
    while (digits) putchar('0' + a[--digits]);
    putchar('\n');
    free(a);
    free(b);
    return 0;
}
#if 0
" """
#endif
SOURCE

trap 'rm -f /app/polyglot/cmain' EXIT
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
