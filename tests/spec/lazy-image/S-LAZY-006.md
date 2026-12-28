# S-LAZY-006: Retired daemon image commands refuse without side effects

**Origin**: New unreviewed final-retirement contract for [#161](https://github.com/DeepLinkNext/pVisor/issues/161).

**Contract**: Retired daemon image commands fail with a
`pvisor image` migration diagnostic before creating state.
Daemon help omits image and the IPFS service flag. The hidden image-management
entry point also refuses. Registry configuration and catalog selection also refuse. Local image authorization and cache serving remain available.

**Prerequisites**: Executable `SUBJECT_BIN`,
Python 3 and Bash. No workload or network service is started.

```scrut {output_stream: combined, timeout: 40s}
$ python3 "$TESTDIR/../fixture.py" use S-LAZY-006 --timeout 30 <<'CASE'
> source "$PVISOR_PROJECT_ROOT/tests/spec/lazy-image/regression/fixtures.bash"
> "$SUBJECT_BIN" daemon start --help > service-help
> grep -F -- '--cache-server' service-help
> expect_refused "$SUBJECT_BIN" daemon image missing --images-dir "$CASE_ROOT/legacy" > old.stdout 2> old.stderr
> test ! -s old.stdout
> grep -F 'pvisor image' old.stderr
> assert_absent "$CASE_ROOT/legacy"
> expect_refused "$SUBJECT_BIN" daemon image missing --private --images-dir "$CASE_ROOT/legacy" > old.stdout 2> old.stderr
> grep -F 'pvisor image' old.stderr
> assert_absent "$CASE_ROOT/legacy"
> expect_refused "$SUBJECT_BIN" daemon image missing --public --to "file://$CASE_ROOT/old-target" --images-dir "$CASE_ROOT/legacy" > old.stdout 2> old.stderr
> test ! -s old.stdout
> grep -F 'pvisor image' old.stderr
> assert_absent "$CASE_ROOT/legacy"
> assert_absent "$CASE_ROOT/old-target"
> expect_refused "$SUBJECT_BIN" daemon image-manage --images-dir "$CASE_ROOT/legacy" ls > old.stdout 2> old.stderr
> test ! -s old.stdout
> grep -F 'unrecognized subcommand' old.stderr
> assert_absent "$CASE_ROOT/legacy"
> "$SUBJECT_BIN" daemon --help > daemon-help
> ! grep -Eq '^[[:space:]]+image[[:space:]]' daemon-help
> "$SUBJECT_BIN" daemon start --help > service-help
> grep -F -- '--cache-server' service-help
> ! grep -F -- '--ipfs' service-help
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
>   expect_refused "$SUBJECT_BIN" daemon "$old" --help
> done
> for path in "$PVISOR_IMAGE_STORE" "$PVISOR_DOCKER_HOME" "$PVISOR_DAEMON_HOME" "$WS/.pvisor"; do assert_absent "$path"; done
> test -z "$(find "$PVISOR_RUN_HOME" -mindepth 1 -print)"
> CASE
PASS S-LAZY-006
```
