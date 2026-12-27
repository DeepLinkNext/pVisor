# S-LAZY-002: Lazy publication extends image commands without a duplicate cache tree

**Origin**: New unreviewed target contract for [#161](https://github.com/DeepLinkNext/pVisor/issues/161).

**Contract**: Root and image help expose equivalent push entry points and their
explicit destination, pull exposes
explicit publication import, and legacy directory selection is absent. No new cache pull/inspect/registry command tree is introduced.
Help leaves all stores absent and starts no service.

**Prerequisites**: Executable `SUBJECT_BIN`, Python 3 and Bash; no network or VM.

```scrut {output_stream: combined, timeout: 40s}
$ python3 "$TESTDIR/../fixture.py" use S-LAZY-002 --timeout 30 <<'CASE'
> source "$PVISOR_PROJECT_ROOT/tests/spec/lazy-image/regression/fixtures.bash"
> pvisor image --help > image-help
> for operation in build pull push ls inspect rm; do grep -Eq "^[[:space:]]+$operation([[:space:]]|$)" image-help; done
> pvisor image push --help > push-help
> grep -F -- '--to' push-help
> if grep -F -- '--images-dir' push-help; then exit 1; fi
> pvisor --help > root-help
> grep -Eq '^[[:space:]]+push([[:space:]]|$)' root-help
> pvisor push --help > root-push-help
> grep -F -- '--to' root-push-help
> if grep -F -- '--images-dir' root-push-help; then exit 1; fi
> pvisor image pull --help > pull-help
> for option in --from --refresh; do grep -F -- "$option" pull-help; done
> if grep -F -- '--images-dir' pull-help; then exit 1; fi
> pvisor image inspect --help > inspect-help
> if grep -F -- '--images-dir' inspect-help; then exit 1; fi
> pvisor image ls --help > list-help
> if grep -F -- '--images-dir' list-help; then exit 1; fi
> ! grep -Eq '^[[:space:]]+cache[[:space:]]' root-help
> for operation in prepare publish list stat read pull inspect registry; do expect_refused pvisor cache "$operation" --help; done
> for path in "$PVISOR_IMAGE_STORE" "$PVISOR_DOCKER_HOME" "$PVISOR_DAEMON_HOME" "$WS/.pvisor"; do assert_absent "$path"; done
> test -z "$(find "$PVISOR_RUN_HOME" -mindepth 1 -print)"
> CASE
PASS S-LAZY-002
```
