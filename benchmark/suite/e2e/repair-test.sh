set -eu
printf 'PATHS_READY\n'
cd "$1"
target=$(grep -l '^total=' ./*.sh)
test "$(sh "$target" 8 3)" = 5
sed 's/ - / + /' "$target" > "$2/fixed.sh"
test "$(sh "$2/fixed.sh" 8 3)" = 11
test "$(sh "$2/fixed.sh" -1 4)" = 3
test "$(sh "$2/fixed.sh" 42 0)" = 42
printf 'PATHS_OK\n'
