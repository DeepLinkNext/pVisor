# S-LAZY-006: Retired daemon image commands refuse without side effects

**Origin**: New unreviewed final-retirement contract for [#161](https://github.com/DeepLinkNext/pVisor/issues/161).

**Contract**: The CLI treats `daemon image` and `daemon image-manage` as unknown
subcommands. It exits with code 2, leaves stdout empty and prints the standard
parser error on stderr without a migration hint. The CLI creates no state.
Daemon help omits both names and the IPFS service flag. Registry configuration
and catalog selection also fail. Local image authorization and cache serving
remain available.

**Prerequisites**: Executable `SUBJECT_BIN`,
Python 3 and Bash. No workload or network service is started.

```scrut {output_stream: combined, timeout: 40s}
$ python3 "$TESTDIR/../fixture.py" use S-LAZY-006 --timeout 30 <<'CASE'
> source "$PVISOR_PROJECT_ROOT/tests/spec/lazy-image/regression/fixtures.bash"
> unknown_daemon_command() {
>   expect_exit 2 "$SUBJECT_BIN" daemon "$@" > old.stdout 2> old.stderr
>   test ! -s old.stdout
>   grep -Fx "error: unrecognized subcommand '$1'" old.stderr
>   if grep -Fq 'pvisor image' old.stderr; then fail "unexpected image migration hint"; fi
>   assert_absent "$CASE_ROOT/legacy"
>   assert_absent "$CASE_ROOT/old-target"
> }
> unknown_daemon_command image
> unknown_daemon_command image --help
> expect_exit 2 "$SUBJECT_BIN" help daemon image > help.stdout 2> help.stderr
> test ! -s help.stdout
> cmp old.stderr help.stderr
> unknown_daemon_command image missing --images-dir "$CASE_ROOT/legacy"
> unknown_daemon_command image missing --private --images-dir "$CASE_ROOT/legacy"
> unknown_daemon_command image missing --public --to "file://$CASE_ROOT/old-target" --images-dir "$CASE_ROOT/legacy"
> unknown_daemon_command image-manage --images-dir "$CASE_ROOT/legacy" ls
> "$SUBJECT_BIN" daemon --help > daemon-help
> if grep -Eq '^[[:space:]]+image(-manage)?[[:space:]]' daemon-help; then fail "unexpected daemon image command"; fi
> "$SUBJECT_BIN" daemon start --help > service-help
> grep -F -- '--cache-server' service-help
> if grep -Fq -- '--ipfs' service-help; then fail "unexpected IPFS flag"; fi
> expect_refused "$SUBJECT_BIN" daemon start --cache-server --ipfs --cache-listen "unix://$CASE_ROOT/cache.sock" > old.stdout 2> old.stderr
> test ! -s old.stdout
> grep -F -- '--ipfs' old.stderr
> assert_absent "$CASE_ROOT/cache.sock"
> expect_refused "$SUBJECT_BIN" image prepare --help
> grep -F -- '--sandbox-image' service-help
> expect_refused "$SUBJECT_BIN" image registry --help
> expect_refused "$SUBJECT_BIN" image registry add origin https://example.invalid
> expect_refused "$SUBJECT_BIN" daemon start --sandbox-server --cgroup-root /unused --images-dir "$CASE_ROOT/legacy"
> if grep -F -- '--images-dir' service-help; then exit 1; fi
> assert_absent "$CASE_ROOT/legacy"
> for old in prepare-image registry serve protocol pressure-serve pressure-request; do
>   unknown_daemon_command "$old" --help
> done
> for path in "$PVISOR_IMAGE_STORE" "$PVISOR_DOCKER_HOME" "$PVISOR_DAEMON_HOME" "$WS/.pvisor"; do assert_absent "$path"; done
> test -z "$(find "$PVISOR_RUN_HOME" -mindepth 1 -print)"
> CASE
PASS S-LAZY-006
```
