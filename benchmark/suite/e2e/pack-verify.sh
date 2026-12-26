set -eu
printf 'PATHS_READY\n'
cd "$1"
tar -cf "$2/package.tar" ./*.sh
unpacked=$(mktemp -d)
tar -xf "$2/package.tar" -C "$unpacked"
for path in ./*.sh; do
    cmp "$path" "$unpacked/$path"
done
rm -r "$unpacked"
printf 'PATHS_OK\n'
