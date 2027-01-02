#!/usr/bin/env bash
# COPY preserves this directory as guest /; non-root tasks must be able to traverse it.
set -euo pipefail
root=${1:?expected a new absolute rootfs path}
[[ "$root" == /* ]]
mkdir -m 755 "$root"
mkdir -p "$root"/{dev,proc,sys,tmp}
stdlib=$(/usr/bin/python3 -IS -c '
import fcntl, pathlib, sqlite3, sys, sysconfig
assert sys.version_info >= (3, 11)
print(sysconfig.get_path("stdlib"))
')
cd /
tar --exclude=site-packages --exclude=dist-packages --exclude=__pycache__ \
  -cf - "${stdlib#/}" | tar -xf - -C "$root"
programs=(/usr/bin/python3 /bin/sh /bin/cat /bin/sleep)
{
  printf '%s\n' "${programs[@]}"
  ldd "${programs[@]}" "$stdlib"/lib-dynload/*.so |
    awk '$2 == "=>" && $3 ~ /^\// {print $3} $1 ~ /^\// && $2 ~ /^\(/ {print $1}'
} | sort -u | while read -r file; do
  install -D "$file" "$root$file"
done
