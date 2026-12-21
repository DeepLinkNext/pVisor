#!/bin/bash
set -euo pipefail

export GIT_AUTHOR_DATE=2025-01-01T00:00:00Z GIT_COMMITTER_DATE=2025-01-01T00:00:00Z
export PYTHONDONTWRITEBYTECODE=1
mkdir /app/repo
cd /app/repo
git init
git config user.name "ARC Merge"
git config user.email "arc@example.org"

fetch_bundle() {
    local bundle=$1 branch=$2 advertised tip
    # Both main refs name the common ancestor, not the detached bundle HEADs.
    advertised=$(git bundle list-heads "$bundle" HEAD)
    git fetch "$bundle" "HEAD:refs/heads/$branch"
    git checkout "$branch"
    tip=$(git rev-parse --verify HEAD)
    [[ $advertised == "$tip HEAD" ]]
}

fetch_bundle /app/bundle1.bundle branch1
first=$(git rev-parse refs/heads/branch1)
fetch_bundle /app/bundle2.bundle branch2
second=$(git rev-parse refs/heads/branch2)
git checkout branch1
if ! git merge --no-ff --no-commit branch2; then
    conflicts=$(git diff --name-only --diff-filter=U)
    [[ $conflicts == algo.py ]]
fi
merge_head=$(git rev-parse --verify MERGE_HEAD)
[[ $merge_head == "$second" ]]

cat > algo.py <<'PY'
def map(grid):
    """Recover the repeating diagonal colors from nonzero clues."""
    period = len({color for row in grid for color in row if color})
    if not period:
        return [list(row) for row in grid]
    cycle = [0] * period
    for i, row in enumerate(grid):
        for j, color in enumerate(row):
            if color:
                cycle[(i + j) % period] = color
    return [[cycle[(i + j) % period] for j in range(len(row))]
            for i, row in enumerate(grid)]
PY
git add algo.py
git commit -m "Merge branch2 into branch1 and reconstruct diagonal cycles"

/usr/bin/python3 -B - <<'PY'
import json
from pathlib import Path
from algo import map

examples = json.loads(Path("/app/examples.json").read_bytes())
assert examples
for number, example in enumerate(examples, 1):
    assert map(example["input"]) == example["output"], f"example {number}"

for colors in ([8, 1, 6], [3, 9, 2]):
    for offset in range(len(colors)):
        row = colors[offset:] + colors[:offset]
        expected = []
        for _ in range(5):
            expected.append((row * 3)[:8])
            row = row[1:] + row[:1]
        sparse = [[0] * 8 for _ in expected]
        sparse[2][3:6] = expected[2][3:6]
        assert map(sparse) == expected
print(f"Validated {len(examples)} examples and 6 sparse grids")
PY

mkdir -p /tests
ln -s /inputs/test.json /tests/test.json
/usr/bin/python3 -B -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py

branch=$(git symbolic-ref HEAD)
parents=$(git show -s --format=%P HEAD)
tip=$(git rev-parse --verify refs/heads/branch2)
status=$(git status --porcelain --untracked-files=all)
[[ $branch == refs/heads/branch1 && $parents == "$first $second" && $tip == "$second" ]]
[[ -z $status ]]
git diff --exit-code "$first" HEAD -- utils.py
git diff --exit-code "$second" HEAD -- requirements.txt .DS_Store
git show HEAD:algo.py | cmp - algo.py
git show -s --format='%H %T %P' HEAD > /tmp/merge.txt
