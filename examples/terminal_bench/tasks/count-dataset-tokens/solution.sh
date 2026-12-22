#!/bin/bash
set -euo pipefail
cd /app

python3 -I - <<'PY'
from pathlib import Path

import pyarrow.parquet as pq
from tokenizers import Tokenizer

tokenizer = Tokenizer.from_file("tokenizer.json")
science = pq.read_table(
    "metadata.parquet",
    columns=["deepseek_reasoning", "deepseek_solution"],
    filters=[("domain", "in", ["biology", "chemistry", "physics"])],
)
total = 0
for field in science.column_names:
    count = sum(
        len(tokenizer.encode(text, add_special_tokens=False).ids)
        for text in science[field].to_pylist()
    )
    print(f"{field}: {count}")
    total += count
Path("answer.txt").write_text(str(total))
PY

python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
