#!/bin/bash
set -euo pipefail
cd /app
mkdir -p /tests
cp /inputs/gen_large_csv.py /tests/
cat > apply_macros.vim <<'VIM'
call setreg('a', "gUU")
call setreg('b', ":s/ //g\<CR>")
call setreg('c', ":s/\\(.*\\),\\(.*\\),\\(.*\\)/\\3;\\2;\\1;OK/\<CR>")
:%normal! @a
:%normal! @b
:%normal! @c
:wq
VIM
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
sha256sum input.csv > transformed.sha256
