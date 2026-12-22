#!/bin/bash
set -euo pipefail

mkdir -p /app/polyglot
cd /app/polyglot
cat > main.rs <<'SOURCE'
// C++ splices the next two lines before parsing comments. Rust opens a block comment.
// \
/*
#include <charconv>
#include <iostream>
#include <string_view>
#include <vector>

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    std::string_view arg(argv[1]);
    size_t n;
    auto result = std::from_chars(arg.begin(), arg.end(), n);
    if (result.ec != std::errc{} || result.ptr != arg.end()) return 2;

    // Least significant digit first.
    std::vector<int> a{1}, b{1};
    for (size_t i = 0; i < n; ++i) {
        a.resize(b.size());
        int carry = 0;
        for (size_t j = 0; j < b.size(); ++j) {
            int sum = a[j] + b[j] + carry;
            a[j] = sum % 10;
            carry = sum / 10;
        }
        if (carry) a.push_back(carry);
        a.swap(b);
    }
    for (auto it = a.rbegin(); it != a.rend(); ++it) std::cout << *it;
    std::cout << '\n';
}
#if 0
// */
fn main() {
    let n: usize = std::env::args().nth(1).unwrap().parse().unwrap();
    let (mut a, mut b) = (vec![1u8], vec![1u8]);
    for _ in 0..n {
        a.resize(b.len(), 0);
        let mut carry = 0;
        for (digit, other) in a.iter_mut().zip(&b) {
            let sum = *digit + other + carry;
            *digit = sum % 10;
            carry = sum / 10;
        }
        if carry != 0 {
            a.push(carry);
        }
        std::mem::swap(&mut a, &mut b);
    }
    for digit in a.iter().rev() {
        print!("{}", digit);
    }
    println!();
}
// \
/*
#endif
// */
SOURCE

# Keep the verifier's source directory free of prior executables.
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
rustc main.rs -o "$build/main"
g++ -x c++ main.rs -o "$build/cmain"
python3 -I - "$build" <<'PY'
import subprocess
import sys
from pathlib import Path

a, b = 1, 1
for n in range(201):
    if n in (0, 1, 2, 7, 32, 93, 200):
        for name in ("main", "cmain"):
            output = subprocess.check_output([Path(sys.argv[1]) / name, str(n)], text=True)
            if output != f"{a}\n":
                sys.exit(f"{name}({n}): expected {a}, got {output!r}")
    a, b = b, a + b
PY

/usr/bin/python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
