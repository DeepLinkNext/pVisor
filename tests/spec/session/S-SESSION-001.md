# S-SESSION-001: Native task selection must be explicit

**Contract**: A leading task option cannot turn an offline VM shortcut into a
Host write. Help must not create a task, prepare an agent image or launch Codex.
This checks command routing, not the availability of a VM or Host sandbox.

```scrut {output_stream: combined, timeout: 40s}
$ python3 "$TESTDIR/../fixture.py" use S-SESSION-001 --timeout 30 <<'CASE'
> journey_setup
> test -x "$SUBJECT_BIN"
> for flag in '--name=demo' '--timeout=30s' '--stdio=inherit' '--executor=host'; do
>   expect_exit 125 pvisor "$flag" -- /bin/sh -c 'touch launched' 2>"$CASE_ROOT/error"
>   grep -Fq 'run --config' "$CASE_ROOT/error"
> done
> for action in run exec kill; do
>   expect_exit 125 pvisor "$action" --session -- /bin/sh -c 'touch launched' 2>"$CASE_ROOT/error"
>   grep -Fq -- '--session' "$CASE_ROOT/error"
> done
> pvisor run --help > "$CASE_ROOT/task-help"
> grep -Fq -- '--config' "$CASE_ROOT/task-help"
> grep -Fq -- '--spec' "$CASE_ROOT/task-help"
> if grep -Eq -- '--(executor|session)\b' "$CASE_ROOT/task-help"; then exit 1; fi
> pvisor agent codex --help > "$CASE_ROOT/agent-help"
> grep -Fq 'Usage: pvisor agent codex' "$CASE_ROOT/agent-help"
> assert_absent launched
> assert_absent "$PVISOR_DOCKER_HOME"
> assert_absent "$PVISOR_IMAGE_STORE"
> test -z "$(find "$PVISOR_RUN_HOME" -mindepth 1 -print)"
> CASE
PASS S-SESSION-001
```
