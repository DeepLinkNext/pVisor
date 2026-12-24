#!/bin/bash
set -euo pipefail
cd /app/task_file
python3 -B - <<'PY'
import json
from collections import Counter
from itertools import accumulate, groupby
from pathlib import Path

from scripts.cost_model import HEADS, HIDDEN, CostModel, align


def length(request):
    return align(request["prompt_len"], 64)


def shared_shapes(buckets):
    counts = Counter(length(r) for requests in buckets for r in requests)
    sizes = sorted(counts)
    prefix = list(accumulate((counts[s] for s in sizes), initial=0))
    # Partition aligned lengths into at most eight intervals. Minimize total
    # allocated prompt tokens, weighting each length by its request count.
    best = {0: (0, ())}
    for groups in range(1, min(8, len(sizes)) + 1):
        previous, best = best, {}
        for end in range(groups, len(sizes) + 1):
            size = sizes[end - 1]
            best[end] = min(
                (cost + size * (prefix[end] - prefix[start]), shapes + (size,))
                for start, (cost, shapes) in previous.items() if start < end
            )
    shapes = best[len(sizes)][1]
    return {s: next(shape for shape in shapes if shape >= s) for s in sizes}


def schedule(bucket, requests, shapes):
    ordered = sorted(requests, key=lambda r: (length(r), -r["gen_len"]))
    for size, group in groupby(ordered, length):
        shape = dict(seq_align=shapes[size], heads_align=HEADS, hidden_align=HIDDEN)
        # Decode is charged at the batch maximum. Limit idle steps to 6%.
        maximum = None
        for r in group:
            if maximum is None or 100 * r["gen_len"] < 94 * maximum:
                maximum = r["gen_len"]
            batch = f"b{bucket}-{size}-{maximum}"
            yield dict(request_id=r["request_id"], batch_id=batch, shape=shape)


buckets = []
for i in (1, 2):
    with open(f"input_data/requests_bucket_{i}.jsonl") as source:
        buckets.append(list(map(json.loads, source)))

shapes = shared_shapes(buckets)
Path("output_data").mkdir(exist_ok=True)
for i, requests in enumerate(buckets, 1):
    plan = list(schedule(i, requests, shapes))
    with open(f"output_data/plan_b{i}.jsonl", "w") as output:
        for row in plan:
            print(json.dumps(row), file=output)
    metrics = CostModel(64).plan_metrics({r["request_id"]: r for r in requests}, plan)
    keys = ("cost", "pad_ratio", "p95_latency_ms", "sequential_timecost")
    print(f"bucket {i}", {k: metrics[k] for k in keys})
PY

mkdir /tmp/scheduler_tests
touch /tmp/scheduler_tests/__init__.py
cp /inputs/{test_outputs,cost_model_for_tests}.py /tmp/scheduler_tests/
python3 -I -m pytest -v -p no:cacheprovider /tmp/scheduler_tests/test_outputs.py
