# S-LAZY-005: OCI image publication preserves one revision for both SDKs

**Origin**: New unreviewed target contract for [#161](https://github.com/DeepLinkNext/pVisor/issues/161).

**Contract**: After the OCI source goes offline, publish the local image once.
Import it under two local names without fetching data objects. Both retain
the pinned revision, platform, command and environment, not a service profile.
Retired template and catalog arguments must not create files.

**Prerequisites**: Executable `SUBJECT_BIN`, Python 3, Bash, OpenSSL, loopback
sockets and an amd64 host. No guest execution.

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" use S-LAZY-005 --timeout 180 <<'CASE'
> source "$PVISOR_PROJECT_ROOT/tests/spec/lazy-image/regression/fixtures.bash"
> case "$(uname -m)" in x86_64) ;; *) echo 'native fixture requires an amd64 host' >&2; exit 77 ;; esac
> lazy_start_registry amd64
> publisher="$CASE_ROOT/publisher"
> "$SUBJECT_BIN" pull "$LAZY_OCI"
> lazy_stop_registry
> expect_refused "$SUBJECT_BIN" image prepare --name native --image "$LAZY_OCI" --images-dir "$publisher"
> assert_absent "$publisher"
> expect_refused pvisor image push "$LAZY_OCI" --images-dir "$publisher" --to "file://$CASE_ROOT/retired"
> assert_absent "$publisher"
> assert_absent "$CASE_ROOT/retired"
> pvisor image publish "$LAZY_OCI" --to "file://$CASE_ROOT/releases" > publication.json
> source_uri=$(journey_json publication.json /source)
> lazy_start_repository "$CASE_ROOT/releases"
> publisher=$PVISOR_DOCKER_HOME
> export PVISOR_DOCKER_HOME="$CASE_ROOT/receiver" PVISOR_IMAGE_STORE="$CASE_ROOT/receiver/images"
> for name in native e2b; do
>   pvisor image pull "$name" --from "$LAZY_REPOSITORY/${source_uri##*/}"
> done
> python3 - "$publisher" "$PVISOR_DOCKER_HOME" "$CASE_ROOT/requests.jsonl" "$LAZY_DIGEST" <<'PY'
> import json, sys
> from pathlib import Path
> (before,), records = [json.loads((Path(root) / 'images.json').read_text()) for root in sys.argv[1:3]]
> assert before['digest'] == sys.argv[4]
> assert before['entrypoint'] == ['/bin/sh'] and before['cmd'] == ['-c']
> assert before['env']['EXAMPLE'] == 'value'
> assert len(records) == 2
> for after in records:
>     for key in ('id', 'digest', 'platform', 'entrypoint', 'cmd', 'env'):
>         assert before[key] == after[key], key
>     assert not {'pooled_image', 'native_guest', 'e2b'} & after.keys()
>     assert before['cache']['handle'] == after['cache']['handle']
>     assert before['cache']['location'] != after['cache']['location']
>     assert after['cache']['repository'].startswith('http://127.0.0.1:')
> assert not any('/data/' in json.loads(line)['path'] for line in open(sys.argv[3]))
> PY
> test -z "$(find "$PVISOR_RUN_HOME" -mindepth 1 -print)"
> assert_absent "$PVISOR_DAEMON_HOME"
> CASE
PASS S-LAZY-005
```
