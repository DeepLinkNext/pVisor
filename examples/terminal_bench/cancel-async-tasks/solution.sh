#!/bin/bash
set -euo pipefail
cd /app
cat > run.py <<'PY'
import asyncio
from collections.abc import Awaitable, Callable


async def run_tasks(tasks: list[Callable[[], Awaitable[None]]], max_concurrent: int) -> None:
    if max_concurrent < 1:
        raise ValueError("max_concurrent must be positive")
    pending = iter(tasks)

    async def worker():
        for job in pending:
            await job()

    # TaskGroup drains active workers on cancellation. Queued jobs have no
    # waiting task that could finish before those workers' async cleanup.
    async with asyncio.TaskGroup() as group:
        for _ in range(min(max_concurrent, len(tasks))):
            group.create_task(worker())
PY
cp /inputs/driver.py test.py
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
