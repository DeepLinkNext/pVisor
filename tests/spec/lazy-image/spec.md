# Explicit lazy image publication

Status: **draft, unreviewed feature request**
([#161](https://github.com/DeepLinkNext/pVisor/issues/161)). Push, pull and daemon
image retirement are implemented. Passing tests do not constitute human approval.

## User workflow and boundary

Reuse the existing image catalog and command vocabulary. Build and ordinary
OCI pull produce local Image Pack V1 images. Publish those pinned local images
through a standard image operation with an explicit pVisor destination option:

```sh
pvisor build -t example:latest .
pvisor image publish example:latest --to s3://bucket/pvisor
# Equivalent explicit push extensions:
pvisor push example:latest --to s3://bucket/pvisor
# Equivalent grouped spelling:
pvisor image push example:latest --to s3://bucket/pvisor

pvisor image pull alpine:3.20
pvisor image push alpine:3.20 --to s3://bucket/pvisor

# On another machine; SOURCE is the immutable root returned by push.
pvisor image pull example:latest --from "$SOURCE"
pvisor image ls
pvisor image inspect example:latest
```

There is no separate conversion command and no upload flag on build in this
request. Retain `build --output type=oci,dest=PATH`, quiet output and iidfile
semantics. Image `ls` and `inspect` query catalog objects. To inspect files
inside a pinned image, use the Rust cache client.

`image push` provides explicit S3/file
publication mode. It does not claim that ordinary OCI-registry push is already
implemented: a push without `--to` must retain the OCI meaning or explicitly
refuse if unsupported, never infer an S3 target from ambient cache settings.
`pvisor push` and `pvisor image push` are equivalent entry points, following the
existing build/pull command grouping. They share argument parsing, local-source
selection, destination validation, publication, stdout/stderr and exit behavior.
All push contracts below apply to both spellings; help advertises both.

## Selection and output

| Operation | Contract |
| --- | --- |
| `image push LOCAL --to s3://BUCKET/PREFIX` | Publish the selected local image's fixed revision and dependencies |
| `image push LOCAL --to file:///DIRECTORY` | Produce the same self-contained bundle for static serving/offline staging |
| `image pull LOCAL --from SOURCE` | Import a fixed S3/HTTP(S) Image Pack publication into the ordinary image catalog |
| `image ls/inspect ...` | Query local records without remote resolution or download |

`--images-dir` is rejected, including on root aliases and daemon startup.
Missing local sources are errors, never OCI pull or name
resolution. Snapshot the selected image revision once before upload; changing a
local tag during upload cannot change that publication. Use the image's recorded
platform; selecting another architecture belongs to build/pull, not conversion.

`--to` selects the destination from its URI. S3 and absolute file URIs are
writable; HTTP(S), relative file URIs, credentials, query strings and fragments
are rejected before publication. Ambient `PVISOR_CACHE_BACKEND/LOCATION/SERVER`
cannot redirect push. AWS credentials/region/endpoint remain host-side S3
configuration. Invalid arguments must not create a destination or launch work.

Successful explicit push writes one JSON object with `source`, `image_handle`,
`digest` and `platform`. `source` ends in the descriptor's 64-character
lowercase SHA-256 directory; new images use the immutable `pvisor-image-pack:v1:` identity.
`digest` is the source manifest identity and `platform` is `linux/ARCH`.
Diagnostics go to stderr. Repeated publication of the same pinned image and
portable metadata at the same target returns the same source.

Preserve the image inspect array and its existing Docker fields. A `Pvisor`
extension exposes `Source`, `ImageHandle`, `Digest` and `Platform` for a remotely
bound image; local-only images need no remote source. Querying images must not
silently pull. Do not overload image inspect with file stat/read side effects.

## Import and sandbox authorization

Ordinary `image pull OCI` keeps full OCI acquisition and existing tag behavior.
Only explicit `--from SOURCE` selects lazy publication import. SOURCE is a fixed
S3/HTTP(S) bundle root, not an OCI registry or an incomplete shared-pool prefix.
Without `--from`, `--refresh` is invalid. There is no mutable template registry.

Import authenticates the descriptor and root metadata, then installs
the local reference atomically without fetching data objects. An existing name
requires `--refresh` in this explicit import mode; failed refresh leaves its
old record and pinned revision unchanged. An ordinary digest-qualified import
name must match the published manifest digest. Later reads stay on that
publication and cannot re-resolve a mutable tag to another version.

Descriptors carry the ordinary `Image`. Bundles retain the original OCI
config as `configs/SHA256.json` (at most 1 MiB),
authenticated by the image config ID before local retention. This preserves
labels, health checks, inspect fields and subsequent build defaults. The config is mandatory. Sandbox services authorize the local
image using `--sandbox-image [NAME=]IMAGE`. The image does not select an SDK
or carry per-sandbox resource policy. Old native manifests are not imports.

## Publication and failure invariants

Root and grouped commands share the same immutable export,
integrity verification, object I/O and commit implementation. Push reads the
local pool; it does not repull OCI or unpack a second full rootfs. It must
retain the existing reachable-pack export checks so removed private contents
cannot leak through unused pack slots.

Complete and verify content/index dependencies before making the descriptor
visible. Reconcile uncertain writes using exact bytes and immutable
publication identity. No mutable name reference is published. Partial failures can leave unreferenced remote
objects but cannot replace an old visible publication or alter the source
catalog. Missing objects, corruption and authorization failures remain errors,
not empty bytes, nonexistent guest files or OCI fallback.

Keep AWS credentials out of URLs, portable JSON, logs and implicit guest
environment. Import/read clients write no remote objects. There is no bucket
creation, ACL/public-policy mutation, automatic GC, xattr
expansion or implied WAN performance claim.

Existing V2 shared-pool prefixes, immutable handles and self-contained S3/HTTP
publications remain readable. The `pvisor cache` command group is retired.
Use `pvisor push` for publication and the Rust cache client for protocol
preparation and file diagnostics. VM cache selection and `serve --cache`
continue to use the shared-pool protocol.

The CLI no longer prepares local VM baselines through `cache prepare-rootfs`
or `cache prepare-workspace`. The Rust SDK can prepare either base, and VM
launches can still select a prepared base by store and ID.

## pvisor daemon image retirement

| Legacy operation | Replacement |
| --- | --- |
| `image NAME --public --to URI` | `pvisor image publish NAME --to URI` |
| `image NAME --from SOURCE` | `pvisor image pull NAME --from SOURCE` |
| `image NAME --pull` | `pvisor image pull NAME --from SOURCE --refresh` with a fixed source |
| Local `image NAME` query | `pvisor image inspect NAME` |

These rows refer to `pvisor daemon image`.

The CLI treats `daemon image` and `daemon image-manage` as unknown subcommands.
Both exit with code 2, leave stdout empty and report `unrecognized subcommand`
on stderr without a migration hint. Neither command creates state or starts a
service. `daemon image --help` and `help daemon image` produce the same error.
Daemon help omits both names. `image prepare` and `image registry` are retired.
`daemon start`, `daemon status` and `daemon stop` remain available.

CID import, visibility policy and pin changes leave with the old command.
The daemon no longer accepts `serve --ipfs`. The cache rejects the old
IPFS scheme and image records with the old `ipfs` field instead of falling
back to a local pool. Rebuild or re-import those images from S3/HTTP(S).
The removal does not delete existing catalog, publication or `.ipfs` files.
Push and pull ignore old per-image policy records and create none.

## Executable evidence

| Case | Contract | Required result |
| --- | --- | --- |
| [S-LAZY-001](S-LAZY-001.md) | Ordinary build/image and service behavior, inert help/refusal | PASS |
| [S-LAZY-002](S-LAZY-002.md) | Image push/pull/query options, no duplicate cache tree | PASS |
| [S-LAZY-003](S-LAZY-003.md) | Equivalent push entry points, idempotence and explicit-target selection | PASS |
| [S-LAZY-004](S-LAZY-004.md) | Lazy HTTP import, exact data and atomic failure | PASS |
| [S-LAZY-005](S-LAZY-005.md) | OCI publication, immutable identity and rejection of template selection | PASS; amd64 prerequisite |
| [S-LAZY-006](S-LAZY-006.md) | Unknown daemon image subcommands, help parity and IPFS refusal | PASS |
| [S-LAZY-007](S-LAZY-007.md) | Legacy shared-pool readers, read-only behavior and corruption refusal | PASS |
| [S-LAZY-008](S-LAZY-008.md) | Destination/source admission and no implicit S3 push | PASS |
| [S-LAZY-009](S-LAZY-009.md) | Standalone publication, explicit import and local queries | PASS |

Missing executables, OpenSSL or loopback service readiness fail the cases.
Native fixtures use owned resources and real CLI processes without a VM or
public service.
S-LAZY-005 additionally requires an amd64 host for its native OCI fixture.
An arm64 host reports that prerequisite failure.

Retain `pvisor-cli/tests/cache_backends.rs` and
`apps/cli/tests/image_repository.rs` as the evidence owners for signed S3,
conditional writes, lost acknowledgements, bounded faults/retries, mirror trust,
atomic refresh and concurrent configuration. Their TLS and KVM
guest/mmap/credential tests require explicit native runs.

Concurrent source-tag mutation is outside the local Scrut and fixture coverage.
