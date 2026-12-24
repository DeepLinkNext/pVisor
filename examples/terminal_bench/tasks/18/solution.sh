#!/bin/bash
set -euo pipefail
cd /app
mkdir -p /tests
cp sim.c /tests/sim.c
python3 -I - <<'PY'
from pathlib import Path


gates = [f"out{i}" for i in range(32)]


def emit(expression):
    gates.append(expression)
    return f"out{len(gates) - 1}"


zero, one = emit("0"), emit("1")


def choose(bit, yes, no):
    result = []
    for a, b in zip(yes, no, strict=True):
        difference = emit(f"{a} ^ {b}")
        masked = emit(f"{difference} & {bit}")
        result.append(emit(f"{masked} ^ {b}"))
    return result


def add(a, b, carry=zero):
    result = []
    for x, y in zip(a, b, strict=True):
        parity = emit(f"{x} ^ {y}")
        result.append(emit(f"{parity} ^ {carry}"))
        generate = emit(f"{x} & {y}")
        propagate = emit(f"{parity} & {carry}")
        carry = emit(f"{generate} | {propagate}")
    return result, carry


# Restoring square root: bring down two input bits, then try subtracting
# (4 * root + 1). Carry out means no borrow. All bit vectors are LSB first.
root, remainder = [], []
for i in range(30, -1, -2):
    value = gates[i:i+2] + remainder
    trial = [one, zero] + root
    trial += [zero] * (len(value) - len(trial))
    difference, taken = add(value, [emit(f"~{x}") for x in trial], one)
    root = [taken] + root
    remainder = choose(taken, difference, value)[:len(root)+1]


# Signals are evaluated in index order. Forward references read the
# previous step's values; initialize the state on the first step.
start = len(gates)
state = [emit(zero) for _ in range(1 + 14 + 64)]
ready, counter = state[0], state[1:15]
a, b = state[15:47], state[47:]
decremented, active = add(counter, [one] * len(counter))
next_counter = choose(ready, choose(active, decremented, counter), root[2:])

# Advance four Fibonacci terms per step, at most 16383 steps for uint32.
terms = [a, b]
for _ in range(4):
    terms.append(add(terms[-2], terms[-1])[0])
next_a = choose(active, terms[4], a)
next_b = choose(ready, choose(active, terms[5], b), [one] + [zero] * 31)
initialized = emit("1")
gates[start:start + len(state)] = [initialized] + next_counter + next_a + next_b

even = choose(root[1], terms[2], terms[0])
odd = choose(root[1], terms[3], terms[1])
output = choose(root[0], odd, even)
gates.extend(output)
assert len(gates) < 32000
Path("gates.txt").write_text("".join(f"out{i} = {expr}\n" for i, expr in enumerate(gates)))
print("Gate count:", len(gates))
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
