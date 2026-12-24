#!/bin/bash
set -euo pipefail
cd /workspace
python3 -I - <<'PY'
from pathlib import Path

path = Path("plus_comm.v")
statement, proof, _ = path.read_text().partition("Proof.")
if not proof or "n + m = m + n" not in statement:
    raise ValueError("unexpected theorem")
path.write_text(statement + """Proof.
  intros n m.
  induction n as [|n IH].
  - simpl. rewrite Nat.add_0_r. reflexivity.
  - simpl. rewrite IH, Nat.add_succ_r. reflexivity.
Qed.
""")
PY
coqc plus_comm.v
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
