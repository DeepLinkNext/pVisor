# S-LAZY-009: Standalone commands use a single ordinary image catalog

**Origin**: Unreviewed single-store revision of [#161](https://github.com/DeepLinkNext/pVisor/issues/161).

**Contract**: Both push spellings publish the same pinned image. Explicit imports
preserve OCI metadata and identity without reading file data. Queries stay local.
Legacy files are neither consulted nor modified, even when the name matches.

**Prerequisites**: Executable `SUBJECT_BIN`, Python 3, Bash and loopback sockets.
Uses a native FROM scratch build, no VM or separate daemon binary.

```scrut {output_stream: combined, timeout: 190s}
$ python3 "$TESTDIR/../fixture.py" use S-LAZY-009 --timeout 180 <<'CASE'
> source "$PVISOR_PROJECT_ROOT/tests/spec/lazy-image/regression/fixtures.bash"
> mkdir -m 700 standalone
> cp "$SUBJECT_BIN" standalone/pvisor
> export SUBJECT_BIN="$PWD/standalone/pvisor"
> mkdir context
> printf 'template bytes\n' > context/payload
> printf 'FROM scratch\nCOPY payload /payload\nLABEL role=template\n' > context/Dockerfile
> pvisor build -t lazy:template context
> publisher=$PVISOR_DOCKER_HOME
> mkdir -p .pvisor/images/.distribution/config
> printf 'invalid legacy record' > .pvisor/images/native.json
> printf 'invalid legacy sources' > .pvisor/images/.distribution/config/registries.json
> snapshot legacy .pvisor/images
> pvisor push lazy:template --to "file://$CASE_ROOT/releases" > published.json
> pvisor image push lazy:template --to "file://$CASE_ROOT/releases" > repeated.json
> cmp published.json repeated.json
> assert_absent "$publisher/.distribution"
> assert_absent "$publisher/.ipfs"
> assert_absent "$CASE_ROOT/releases/refs"
> lazy_start_repository "$CASE_ROOT/releases"
> export PVISOR_DOCKER_HOME="$CASE_ROOT/receiver" PVISOR_IMAGE_STORE="$CASE_ROOT/receiver/images"
> source_uri=$(journey_json published.json /source)
> remote="$LAZY_REPOSITORY/${source_uri##*/}"
> expect_refused pvisor image pull native --images-dir .pvisor/images --from "$remote"
> expect_refused pvisor image registry --images-dir .pvisor/images add origin "$LAZY_REPOSITORY"
> expect_refused pvisor image pull native --refresh
> pvisor pull e2b:latest --from "$remote"
> pvisor image pull native:latest --from "$remote"
> pvisor image ls --format '{{.Repository}}' > names
> printf 'e2b\nnative\n' > expected-names
> cmp names expected-names
> pvisor image inspect native:latest e2b:latest > inspected.json
> python3 - "$publisher" "$PVISOR_DOCKER_HOME" "$CASE_ROOT/requests.jsonl" <<'PY'
> import json, sys
> from pathlib import Path
> (before,), records = [json.loads((Path(root) / 'images.json').read_text()) for root in sys.argv[1:3]]
> assert len(records) == 2
> for after in records:
>     for key in ('id', 'digest', 'platform', 'entrypoint', 'cmd', 'env'):
>         assert before[key] == after[key], key
>     assert before['cache']['handle'] == after['cache']['handle']
>     assert before['cache']['location'] != after['cache']['location']
> rows = json.load(open('inspected.json'))
> assert len(rows) == 2 and all(row['Pvisor']['Source'].startswith('http://127.0.0.1:') for row in rows)
> assert all(row['Config']['Labels']['role'] == 'template' for row in rows)
> assert not any('/data/' in json.loads(line)['path'] for line in open(sys.argv[3]))
> PY
> cp "$CASE_ROOT/requests.jsonl" requests-before.jsonl
> expect_refused pvisor image inspect missing --images-dir "$CASE_ROOT/absent"
> expect_refused pvisor image ls --images-dir "$CASE_ROOT/absent"
> assert_absent "$CASE_ROOT/absent"
> expect_refused pvisor image inspect missing
> assert_unchanged legacy .pvisor/images
> cmp requests-before.jsonl "$CASE_ROOT/requests.jsonl"
> assert_absent "$PVISOR_DAEMON_HOME"
> test -z "$(find "$PVISOR_RUN_HOME" -mindepth 1 -print)"
> CASE
PASS S-LAZY-009
```
