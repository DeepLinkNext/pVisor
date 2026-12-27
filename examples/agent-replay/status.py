"""Show the latest two-backend attempt for each agent-replay task."""

from collections import Counter

from run import HERE, ROWS, inputs, latest, verify


def main():
    counts = Counter()
    for number, row in ROWS.items():
        task = HERE / "tasks" / str(number)
        record = latest(task)
        try:
            config, replay = inputs(task)
            if record is None:
                state = "unrun"
            elif verify(record, config, replay)["consistent"]:
                state = "consistent"
            else:
                state = "different"
        except (OSError, ValueError, KeyError, TypeError):
            state = "incomplete"
        counts[state] += 1
        print(f"{number:2} {row['id']:32} {row['actions']:>3} {state}")
    print(dict(counts))


if __name__ == "__main__":
    main()
