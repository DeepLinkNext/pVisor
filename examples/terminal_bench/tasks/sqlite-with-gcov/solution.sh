#!/bin/bash
set -euo pipefail
cd /app
mkdir sqlite
tar -xzf vendor/sqlite-fossil-release.tar.gz -C sqlite --strip-components=1
cd sqlite
./configure --disable-shared
make sqlite3.c shell.c
# A per-source seed keeps GCC's gcov stamp independent of compilation time.
for source in sqlite3.c shell.c; do
    gcc -O0 --coverage -frandom-seed="$source" -c "$source"
done
gcc --coverage -o sqlite3 shell.o sqlite3.o -lm -lpthread -ldl
install -m 755 sqlite3 /usr/local/bin/sqlite3
test "$(command -v sqlite3)" = /usr/local/bin/sqlite3
test "$(sqlite3 :memory: 'SELECT 40 + 2;')" = 42
for file in sqlite3.gcno sqlite3.gcda shell.gcno shell.gcda; do
    test -s "$file"
    echo "$file"
done > /app/coverage-files.txt
gcov -n sqlite3.c shell.c
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
