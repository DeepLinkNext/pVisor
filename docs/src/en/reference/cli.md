# `pvisor` command reference

Use `pvisor run IMAGE` to run an OCI image in its own VM. Use `exec` to run more commands in that container and `ps -a` to find it after exit. See the [Docker-style command subset](#container-commands) or [native task inputs](#run-task).

| Goal | Launch command | Where writes go |
| --- | --- | --- |
| Run an image in its own Linux VM | `pvisor run IMAGE [COMMAND]` | No project is mounted by default. On Linux, use [`:stage`](#container-staged-binds) to review bind changes; `:rw` writes directly to the host directory. |
| Review local Linux edits using the host kernel | [`pvisor run @host COMMAND`](#run-host-process) | Workspace changes are staged automatically. Startup fails if required controls are unavailable. |
| Use host tools inside a VM (Linux x86_64/KVM) | [`pvisor run @root COMMAND`](#run-host-tools) | Writes are staged. Default apply covers only the project. The VM can read accessible host files, including credentials. |
| Configure a task | `pvisor run --config FILE` (Unix) | Defaults to direct Host workspace writes. On Linux Host, use [`--safe` or `--stage PATH`](#暂存与存储) to enable staging. |

### Selecting a native task on Unix {#run-task}

`run` parses one option list. Choose one input: an image, `@host`, `@root`,
a TOML file or a prepared JSON specification. File inputs can follow other
options. For example, `run --stage ../draft --config host.toml` and
`run --config host.toml --stage ../draft` have the same effect.

| Entry | Input |
| --- | --- |
| `pvisor run --config FILE` | TOML [task configuration](config.md). An explicit command after `--` replaces the configured command. |
| `pvisor run --spec FILE --result-file OUTPUT` | Prepared JSON `SessionSpec` for Host execution. Configuration merging is skipped. |

`--config=FILE` and `--spec=FILE` also work. After an image, `@host` or `@root`, these strings are workload arguments. For example, `pvisor run alpine:3.20 echo --config=demo.toml` prints `--config=demo.toml`. `container run` accepts targets only.

For the native examples, use a trusted `host.toml` with `[run]` and
`executor = "host"` or a `vm.toml`
with `executor = "vm"`. Explicit files replace personal Agent files.
`--config` rejects container-only options and requires `--` before a command override.
`--spec` accepts only `--result-file` and optional `--stage`.

On Unix, run `pvisor --capabilities` on its own to check CLI support without starting a task. Check the JSON for `schema_version: 1` and `operation: "capabilities"`. `run` lists options across input modes; `run_config_only` lists the subset restricted to `--config`. For task terminals, check `exec_stage_path` and the interactive and TTY flags in `exec`. Use `pvisor doctor` separately to check the host.

### Command shortcuts and help {#bare-commands}

**`pvisor -- COMMAND` runs as [`pvisor run @root COMMAND`](#run-host-tools)** on Linux x86_64/KVM. The VM starts offline, stages writes and can read accessible host files, including credentials. Without VM support the command fails; it never retries on the host. Use `run IMAGE` on other platforms.

Everything after `--` is literal workload input. For network access, a terminal or a container name, use the full form, for example `pvisor run -it --name dev @root /bin/sh`. Leading task options such as `pvisor --name dev -- COMMAND` are rejected, not routed to the host. To label a configured task, use `pvisor run --config host.toml --name dev -- COMMAND`.

Use `pvisor ps -a` to [find a stopped container](sessions.md). Native tasks can also be addressed by stage directory. See the [executor guides](../guides/executors/index.md) for environment limits and [platform support](platforms.md) for Windows.

On Unix, `pvisor --help` starts with **Common Commands**, **Management Commands**
and **Commands** in Docker style. Look under **Infrastructure** for
[`doctor`](#doctor) and **Core changes** for `review`, `apply` and `drop`.

Use `pvisor -v` or `pvisor --version` for the short version. `pvisor version`
reports the local client version and platform. `pvisor info` and `pvisor system info`
show container counts by state and the number of distinct local images.
`info` does not initialize missing stores or require
a Docker daemon. Use `doctor` to check whether this host can run a workload.

```bash
pvisor version --format '{{.Client.Version}}'
pvisor info -f '{{.ContainersRunning}}'
pvisor system info --format json
```

Use `--store DIR` for task lookup. `export -o PATH` selects the destination.

Use `pvisor container --help` to list commands and aliases. A bare management
group such as `pvisor container` prints help to stderr and exits successfully.
`pvisor help container run`, `pvisor --help container run` and `pvisor container run --help` show examples
and options sorted by long name within each section. The same lookup works
for nested commands such as `pvisor help image pull`.
An unknown subcommand exits with code `2` without launching a host program of that name.
To run a native task explicitly, use `pvisor run --config FILE`.
An unknown CLI option returns [exit code 125](exit-codes.md).

```bash
pvisor help run
pvisor help review
pvisor help apply
```

Help, version and doctor queries emit no startup logs. Execution commands emit
`process.entry` and `cli.parsed` only after command parsing. These markers do
not measure the complete process-entry or argument-parsing overhead.

## Container commands {#container-commands}

`run`, `exec`, `ps`, `start`, `stop`, `restart`, `wait`, `cp`, `rm`, `logs`,
`build`, `pull`, `inspect`, `kill`, `images`, `rmi`, `network`, `volume` and `builder`
use a Docker-style option subset with one VM per image container and no central daemon.
Use `pvisor COMMAND --help` for supported options. `run --help` separates the
Docker-style subset from pVisor extensions. `--safe` and `--vm` are TOML task
overrides. `--stage` requires a file input; use `--workspace-stage` with an image.

`pvisor container export [-o FILE] CONTAINER` and `pvisor export [-o FILE] CONTAINER`
write the same stopped-container filesystem tar. Only the top-level `export`
accepts `--path` or `--all` for staged project results.

`inspect [--] NAME...` queries only container and image metadata. `--` ends
options; it never starts a command. `--checkpoint` requires `--files`.

`exec` and `kill` use container names and IDs. An ordinary name such as `edit`
never selects a local directory or task label. For a native task, supply an
explicit path such as `./edit`, `last` or the full `run-UUID`. Ambiguous IDs
fail. A registered container ID keeps its container behavior; use the stage
path for cooperative cancellation (KILL or TERM only). `container exec` and
`container kill` always use the container catalog.

```bash
pvisor pull alpine:3.20
pvisor run --rm alpine:3.20 echo hello
pvisor run -d --name redis redis:7
pvisor exec redis redis-cli ping
pvisor stop redis
pvisor rm redis
```

On Linux and Apple Silicon macOS, `pvisor start -a CONTAINER` starts one stopped
container, forwards signals, and streams the new execution's stdout and stderr.
It returns that execution's exit code and does not attach stdin. Default `ps`
and `images` output is aligned in a terminal; `ps` also shows creation age and
running time. Redirected output keeps the original tab-separated columns. Use
`--format` or `-q` to select script output explicitly.

`container exists NAME` and `image exists REF` check local records without
launching or pulling. They return 0 for present, 1 for absent and 125 on a
lookup error. `ps --noheading` omits the header. Read a label with
`ps --format '{{.Label "role"}}'`, or inspect arguments with
`inspect --format '{{len .Args}} {{join .Args " "}}' NAME`.

For image containers, `stop -t N` (`--timeout` or `--time`) signals the main
process first. `rm -f` kills immediately; `rm -f -t N` allows 0–86400 seconds
before escalation. Neither bypasses review. `inspect` reports `stopping`
during shutdown. Manual TERM, KILL or the configured stop signal suppresses
automatic restart and sets `State.StoppedByUser` for that execution.
`run --memory=0 IMAGE` selects the default VM size, not unlimited RAM.
`run --timeout` sets a deadline for `@host`, `@root`, `--workspace-stage`
or a `--config` task, not a plain image container. `--stop-timeout` only
sets the shutdown grace period.

**Writing checkpoints on rootless Linux.** A plain bind preserves host
ownership. A guest account the server cannot assume may overwrite an existing
writable file but fail to create a temporary file for atomic replacement.
Look for `PVFS_UNMAPPED_OWNER` on stderr or in `pvisor logs NAME`. Changing
directory permissions cannot map a UID or GID.

If the image supports arbitrary numeric users, use a current Unix CLI with
`--user @host` in `run`, `exec` or `compose exec`. This selects the caller's
effective UID:GID **inside the VM**, not the `run @host` executor. It replaces
the image user; it does not import supplementary groups or grant write access.
The numeric pair persists across container restarts. Use a fresh output directory:

```bash
mkdir checkpoints && pvisor run --rm --network none --user @host \
  -v "$PWD/checkpoints:/out:rw" alpine:3.20 \
  sh -ec 'umask 077; echo epoch=5 > /out/state.tmp; mv /out/state.tmp /out/state'
cat checkpoints/state
```

Expect `epoch=5`. If the image requires a fixed UID, use a managed volume
with a subdirectory owned by that guest account instead. `@host` is a CLI
override, not a value to put in a Dockerfile or Compose `user:` field.

`tag IMAGE NAME...` adds local names. New short names use `localhost/`.
`untag IMAGE [NAME...]` drops the specified names or all names, retaining the
image by ID. `images --sort repository` sorts by repository and then tag.

`pull --platform linux/amd64` or `linux/arm64` selects the image architecture;
`linux/arm64/v8` is an alias. Omission uses the native platform. Foreign-image
downloads are supported, but `run` and `start` require native images because CPU
emulation is unavailable. For private registries using a Bearer challenge, pass
`--username` with `--password-stdin` to authenticate to the token endpoint.
The CLI rejects `--password` to keep credentials out of process arguments.
Without `--username`, static `auths` entries from `$DOCKER_CONFIG/config.json`
or `~/.docker/config.json` are used when present. Credential helpers and the
Docker Engine API are unsupported.

`run IMAGE`, `run @host` and `run @root` share `ps`, `inspect` and `wait`.
Select by name, container ID or unique ID prefix. Use `ps -a` after exit.
Keep `PVISOR_RUN_HOME` and `PVISOR_DOCKER_HOME` stable: names must be unique
across the selected stores. New foreground targets default to their ID.
Staged safe Host launches through `run --config` also register by
ID. Their `--name` remains a repeatable Agent label. Ordinary direct Host runs
and historical tasks are not promoted.

`status`, `inspect --files`, `review`, `apply`, `drop` and project export use
the same stage selector. For `@host` and `@root`, pass a container name or ID.
Without `--mount`, `last` keeps its workspace meaning. If `edit` matches both
a local path and a container, the command fails. Use `./edit` for the path or
the full container ID for the container. On `review`, `apply` and `drop`,
`--mount` bypasses local path and task lookup to select an image container's
staged bind by its exact guest path. Multiple staged binds require `--mount`.

* `kill -s SIGNAL` targets the main process on `@host` and the main guest
  process group on `@root`. `stop` sends TERM by default and escalates to
  KILL after ten seconds (`-t -1` disables escalation). Check
  `pvisor inspect --format '{{.Pvisor.SignalSupported}}' NAME` for the live
  channel. Without one, neither command falls back to cancellation. Use
  `kill ./stage` for explicit cooperative cancellation.
* `@root` keeps interactive stdin and the existing snapshot eligibility rules.
  The signal channel does not enable `exec` or guest networking. If delivery
  is uncertain, pVisor does not retry and disables further signals and execution
  snapshots for that Execution to prevent replay. `@host` supports `exec` with
  a live Linux PID-namespace broker.
* Non-interactive `run @host COMMAND` and `run @root COMMAND` mirror stdout
  and stderr and retain up to 1 MiB per stream by default for `logs` and
  `logs -f`. Logs can contain secrets. Interactive streams are not recorded.
* `rm` releases a stopped foreground container's name but retains the stage
  directory, checkpoints and evidence accessible by full ID. Resolve pending
  changes first. `rm -f` can stop the workload but cannot bypass review.
  `drop` discards changes without removing the container. Foreground targets
  do not support `start` or `restart`.

If container removal reports pending cleanup, run `pvisor rm --retired FULL_ID`
with the full ID from the error. The command refuses active container records.
An already-absent full ID succeeds, so the command can be repeated.

### Run a staged Host process with `@host` {#run-host-process}

```bash
pvisor run --name edit-demo --network none @host sh -c 'echo hello > hello.txt'
pvisor review edit-demo --diff
pvisor apply edit-demo --path hello.txt
pvisor rm edit-demo
```

`pvisor run [OPTIONS] @host COMMAND [ARG...]` and `pvisor container run`
use the Linux safe Host preset, not a VM. A command is
required. All arguments after the target belong to the workload. This is a
foreground container. Linux FUSE, user namespaces
and the required sandbox controls must be available. Failure never retries
with direct workspace writes.

`--name` sets the container name. Without `-i` or `-t`, `@host` detaches
terminal input but preserves pipes and redirected files. Use `-i` for terminal
input; `-t` requires an existing terminal. `@host` defaults to `--network none`, its
only supported mode. A private network namespace blocks external IP traffic.
Program names grant no network access. Gateway routing is off; configured
Gateway routes and scoped network policies cause startup to fail. Existing
experiments needing Agent presets can use `pvisor run --config host.toml --safe -- COMMAND` with `run.executor = "host"`.
That selective proxy does not block direct sockets. Guest
resources, mounts, environment overrides, `-d` and `--rm` are unsupported.
Ordinary Host tasks in `run --config FILE` write directly by default.

### Run host-installed tools with `@root` {#run-host-tools}

On Linux x86_64 with KVM, put `@root` where an image name normally goes. It is
not an OCI image: pVisor does not pull or list it. The VM reads the live host `/`
as a read-only base and retains writes for review, even after a nonzero exit.
Run from the project whose files you may want to accept:

```bash
pvisor run --name experiment @root /bin/sh -c 'echo changed > example.txt'
pvisor review experiment --diff
pvisor apply experiment --path example.txt --dry-run --diff
pvisor apply experiment --path example.txt
pvisor rm experiment
```

If other changes remain, review them and use `pvisor drop -i experiment` to discard unwanted files before `rm`.

With `@root`, `-v PATH:/:stage` selects one unused host directory for storing
changes, not a bind source. Omit it to use the default task store and the path
printed at exit. With an ordinary image, [`-v HOST:GUEST:stage`](#container-staged-binds)
still stages edits to an existing bind source. Ordinary `apply` accepts changes
only under the project recorded when `@root` was launched.

Guest networking is off unless you pass `--network bridge`. Readable host files,
including credentials, are still visible. `@root` runs in the foreground
and rejects `-d`, `--rm`, port forwarding and
additional mounts. macOS and Windows do not support it.

### Compose projects (experimental) {#compose}

On Linux x86_64 or Apple Silicon macOS, use `pvisor compose` to start services
from one Compose file without a Docker daemon. Complete [VM setup](../start/installation.md#docker-prerequisites), then save this as `compose.yaml` in an empty demo directory. Choose an unused project name if `pvisor-demo` already exists in your container store.

```yaml
name: pvisor-demo
services:
  web:
    image: python:3.12-alpine
    command: ["python", "-m", "http.server", "8000"]
    depends_on: [cache]
  cache:
    image: redis:7
```

Validate the file, wait for startup, list the two services and remove the demo containers:

```bash
pvisor compose config -q
pvisor compose up -d --wait
pvisor compose ps
pvisor compose down
```

Expect `web` and `cache` to be running after `up --wait`. The example
needs registry access on first use. Each service runs in its own VM. Services can resolve each other by name on the
project's default network. Startup can wait for declared dependency conditions,
including health and successful completion. Place `-f FILE` and `-p PROJECT`
before the subcommand. `down` retains images and managed volumes by default.
Check the supported options and examples before moving an existing Compose
project. [Compose command profile](https://github.com/DeepLinkNext/pVisor/blob/main/apps/cli/README.md#compose-command-profile-experimental)

Without a health check, `up --wait` confirms that a service is running.
The first HTTP request can still fail while the server opens its port.
To wait for HTTP readiness, use `healthcheck.test` to probe the endpoint
from inside the service. If another service needs it during startup,
set that dependency's `condition` to `service_healthy`.

In a terminal, `pvisor compose up` follows the current launch's output.
Ctrl+C stops the attached services and retains their containers. When
redirecting output, choose `--foreground`, `-d` or `--wait` explicitly.
Use these commands while the demo is running:

```bash
pvisor compose logs --tail 20 --timestamps web
pvisor compose run --rm web python --version
pvisor compose restart web
```

`logs --tail N` selects N lines per container across both output streams. Add `-f` to keep following;
`--tail 0 -f` shows only new output. Timestamps are UTC observations by the
host, not guest event times. Unindexed history shows `[unknown]`.
`--tail all` selects the full history. Both `logs` and foreground `up`
accept `--no-log-prefix` and `--timestamps`.
`run --rm` starts a noninteractive, disposable container with the service
entrypoint, environment and mounts, without publishing its ports. It returns
the command's exit code. Dependencies stay up; use `--no-deps` to skip them.
`restart` reuses existing containers and their recorded configuration. Use
`up` to apply a new image or configuration.

`-f FILE` takes precedence over `COMPOSE_FILE`, then automatic discovery.
An invalid selection, multiple paths or a discovered override file stops
the operation before it touches the project. Pass `-f` to choose one file.
Use distinct project names (`-p`) for environments sharing a directory.
Without `-f`, the invoking directory's `.env` may set `COMPOSE_FILE` and
takes precedence over the selected project's `.env`.
`COMPOSE_DISABLE_ENV_FILE=1` disables automatic `.env` loading.
`COMPOSE_ENV_FILES=base.env,dev.env` replaces it; explicit `--env-file` wins.

`pvisor compose --env-file dev.env config` uses `dev.env` from the invoking
directory instead of the project's optional `.env`. Repeat `--env-file` to
layer files in order. Later files override earlier ones, and the shell wins.
Service `env_file` paths still resolve from the Compose file directory.
In a service's `env_file` list, `{path: local.env, required: false}` skips
a missing file, and `{path: literal.env, format: raw}` preserves quotes and
dollar signs. `${COMPOSE_PROJECT_NAME}` in a service uses the selected project
name, including a `-p` override.

Use `pvisor compose config -q --check-runtime` before deployment. Plain
`config` and `build --check` validate inputs, not execution support. The
runtime check rejects host networking and alternate runtimes such as WasmEdge.
It does not pull images, start services or verify readiness.

The current source build requires explicit opt-in for two kinds of service declarations.
Put the flags **before** the Compose subcommand. Use the same flags for
`config --check-runtime`, `pull`, `build`, `up` and `run`.

- `--publish-udp` permits declared IPv4 UDP ports (`/udp` or `protocol: udp`).
  Bind to `127.0.0.1` for host-only access. Publishing does not grant general UDP egress.
- `--allow-guest-cap NAME` permits a Linux guest capability requested by the service
  in `cap_add`. Repeat for each required name: `NET_ADMIN`, `SYS_NICE` or `SYS_TIME`.
  With `NET_ADMIN`, the only supported `sysctls` setting is `net.ipv4.conf.all.src_valid_mark` (`0` or `1`).

`config --networks` lists logical networks. One named bridge accepts a private
IPv4 `/24` subnet and static service addresses. Multiple networks share one
interface and one IP per VM. Only peers with a common segment can resolve
each other or exchange packets. Per-network IPAM is unavailable in this mode.
Use `pvisor compose port web 8080` for TCP or `pvisor compose port web 5000/udp` for UDP.
`hostname` sets the guest hostname. `deploy.resources.limits.memory` sets
guest RAM, including fractional sizes such as `1.5G`.

`networks: [default]` uses the project network. `expose` declares internal
TCP ports without publishing them on the host. `secrets: [key]` grants a
service read-only access at `/run/secrets/key` to the ordinary file from
`secrets: {key: {file: ./input}}` at the top level. Keep it outside build
contexts. File binds require hard-link permission on the container store's
filesystem. Custom targets, ownership and modes are not supported.

`pvisor compose config --format json web` exports the resolved service, its
dependencies and their named volumes. Use `config --volumes` to list declared
volume keys. Exports use
pVisor's reloadable model. TCP ports accept numbers and long mappings such as
`{target: 8000, published: 8080, host_ip: 127.0.0.1}`. Long mounts require
`type: bind` or `type: volume` and `target`; `read_only` is optional.
`/data` or a writable volume without `source` requests an anonymous volume,
reused by target during recreation. For example, with both `./frontend:/project`
and `/project/node_modules`, pVisor seeds the empty volume from the image's
`/project/node_modules` before mounting the host source. Nonempty volumes
keep their contents. Bind sources must exist; `~/` uses the
invoking user's home. Automatic host path creation is unsupported.

For a service with `build: ./web`, paths start at the Compose file directory.
Without `build.dockerfile`, pVisor looks for `Dockerfile`, then `Containerfile`
in the context. List the image names and check the build before publishing:

```bash
pvisor compose config --images
pvisor compose build --check --with-dependencies web
pvisor compose build --build-arg VERSION=1 web
```

`config --images` prints one reference per service in `config --services`
order, including `<project>-<service>:latest` for services without `image`.
It does not read Dockerfiles. `compose build` skips image-only services.
With service names, it selects just those services unless `--with-dependencies`
adds their transitive `depends_on` dependencies. `--check` uses the same
selection and [local checks](#image-builds) as a standalone build.
Repeat `--build-arg NAME[=VALUE]` to override `build.args` for every selected
build. The last value wins. `NAME=` sets an empty value; `NAME` forwards
that host variable if set. Overrides do not change Compose interpolation or
persist for future builds. Run `compose up -d --no-build` to use the built images.

If a dependency download exceeds the default 300 seconds, run
`pvisor compose build --timeout 900 web`. The positive integer timeout applies
to each `RUN` in seconds, including VM startup. It conflicts with `--check`
and does not change the default for later `compose up --build` calls.

In `build.args`, `environment` and `labels` mappings, `PORT: 8000` and
`DEBUG: false` become the strings `8000` and `false`. Quote version numbers
such as `"2.00"` to keep the trailing zeros.

### Staged container binds (Linux only) {#container-staged-binds}

Use the pVisor extension `-v HOST:GUEST:stage` to review bind-mount changes before
writing them back to an existing host directory. The guest sees a copy-on-write
view; the host source remains unchanged until apply. Use an explicit bind source
such as `./project` or an absolute directory path and an absolute guest target.
Existing `:ro`/`:rw` binds and named/anonymous volumes are unchanged. `stage`
does not apply to managed volumes, cannot be combined with `ro`/`rw`, and is not
a claim of complete Docker compatibility.

For an existing `./project`, this foreground command exits before review. Preview
without writing, apply only `src`, then drop the remaining candidates:

```bash
pvisor run --name edit -v ./project:/workspace:stage alpine:3.20 \
  sh -c 'mkdir -p /workspace/src; echo kept > /workspace/src/staged.txt; echo discarded > /workspace/scratch.txt'
pvisor review edit --diff
pvisor apply edit --path src --dry-run --diff
pvisor apply edit --path src
pvisor drop -i edit
pvisor rm edit
```

`review`, `apply` and `drop` accept the instance name or ID in the current
container store (`PVISOR_DOCKER_HOME` selects it). `--mount GUEST` must exactly
match a staged bind's absolute guest target; it is not a prefix or host path.
It is optional for exactly one staged bind and required with multiple staged
binds, even if only one still has changes. Ordinary binds and volumes cannot be
selected for these operations.

With existing, disjoint `./project` and `./notes` directories, select each mount
explicitly:

```bash
pvisor run --name edits \
  -v ./project:/workspace:stage -v ./notes:/notes:stage alpine:3.20 \
  sh -c 'echo kept > /workspace/result.txt; echo discarded > /notes/result.txt'
pvisor review edits --mount /workspace --diff
pvisor apply edits --mount /workspace --all --dry-run --diff
pvisor apply edits --mount /workspace --all
pvisor review edits --mount /notes --diff
pvisor drop -i edits --mount /notes
pvisor rm edits
```

Paths and globs select relative to the chosen host source: `--path src` targets
`HOST/src`, not the guest `/workspace/src`. Apply uses the recorded source scope
and directory identity, with preimage conflict checks; it cannot be redirected.
The image rootfs is separate and is never written back to host `/`.
`apply --rootfs` is refused for staged binds. The [apply options](#apply-options)
also govern preview, explicit selection and partial writeback.

Admission rejects these configurations before launch:

- Staged binds combined with `--rm`; remove the instance explicitly after review.
- Any staged bind combined with a direct-writable mount, including apparently
  disjoint writable binds or volumes. Disjoint read-only mounts are permitted.
- Overlapping guest targets or canonical host sources where a staged bind is
  involved, including equal or ancestor/descendant paths.
- Host `/` as a staged source, including an alias with the same filesystem identity.

Review/apply/drop require a stopped instance with confirmed completion evidence;
live instances refuse all three, including preview. `stop` retains the stages
and neither applies nor drops them. Partial apply leaves unselected changes
staged; drop discards the remaining candidates without undoing already-applied
host files. Before `start` can restart an instance, every staged bind must have
its changes resolved by apply/drop (or have no changes). Restart creates a new
generation and fresh bind stages; old stages cannot authorize operations on it.

Unaccepted staged changes, pending apply ledgers or unknown completion/recovery state block cleanup,
including `rm -f`; force removal is not a recovery bypass. Preserve the stage,
ledger and completion evidence for explicit reconciliation. Missing evidence is
not proof that no changes occurred. Apply does not run tests automatically or
provide atomic multi-file writeback; validate accepted changes separately.
Remote API calls and other external side effects are outside apply/drop.

### Same-host container networks {#container-networks}

`run --network` (alias `--net`) selects a pVisor network, not a Docker daemon network.

| Target | Default | Other choices |
| --- | --- | --- |
| Image | `bridge`: peers by IP and OverlayNet egress | `none` omits the NIC; a named bridge adds container-name DNS |
| `@root` | `none`: no guest NIC | `bridge` enables OverlayNet IPv4 TCP/DNS egress without joining the image bridge |
| `@host` | `none`: private network namespace | None |

`network create/ls/inspect/rm` manages image networks in the current `PVISOR_DOCKER_HOME`. `--ip` requires a user-defined network.

```bash
pvisor network create --subnet 172.20.0.0/24 dev
pvisor run -d --name web --network dev python:3.12-alpine python -m http.server 8000
pvisor run --rm --network dev alpine:3.20 wget -qO- http://web:8000/
pvisor network inspect dev
pvisor stop web
pvisor rm web
pvisor network rm dev
```

Members support IPv4 TCP, UDP, ICMP and targeted ARP; external egress retains the TCP/DNS profile. Peer traffic needs no `-p`; publish ports for host access. Only IPv4 /24 networks in the allowed ranges and one network per container are supported. IPv6, host networking and connect/disconnect are unsupported. Stopped containers retain addresses and attachments, so remove containers before removing their network.

### Image builds {#image-builds}

```bash
pvisor build --check .
pvisor build -t app:local --network=none .
pvisor run --rm app:local
pvisor build -f Dockerfile --build-arg VERSION=1 \
  --output type=oci,dest=app.oci.tar -t app:local .
```

`build` accepts local contexts, `-f`, repeated `-t`/`--build-arg`, `--target`,
`--platform` (native only), `--pull`, `--no-cache`, `-q`, `--iidfile`,
`-o type=oci,dest=PATH`, `--network default/none`, `--cpus`, `-m/--memory`,
`--timeout` (seconds per RUN, default 600) and `--progress auto/plain`.
Without `-f`, `build` looks for `Dockerfile`, then `Containerfile`.
Use `--check` to validate the context directory, Dockerfile syntax, native
platform, stage selection and ignore rules without opening the image store,
pulling images or launching a VM. `--target` accepts a name or zero-based
index. `--check -q` prints nothing on success. Checks match local COPY paths
and globs against directory entries after applying ignore rules, without
reading payloads or following symlinks. Variable-dependent paths, files from
previous stages, storage boundaries and RUN results require an actual build.
Omit `--pull`, `--no-cache`, `--iidfile` and `--output` when checking.

Progress on stderr shows the stage name and step number. Only the target
(default: final stage) and its `FROM` and `COPY --from` dependencies execute.
Unrelated stages do not pull images or run commands. A variable in `COPY --from`
keeps all earlier stages. Skipping stages never renumbers numeric references.
Simple terminated heredocs in skipped stages are recognized, not executed.
Selected stages support `RUN <<END sh` and `RUN <<END bash` in the guest.
`COPY --link` requires one source and a fresh destination with no symlink
traversal. The image stays flat. `--check` accepts a `wasi/wasm` scratch output
without RUN but cannot establish WASI publication or runtime support.
`RUN --mount=type=cache,target=/path` shares a private directory between
steps in one build. Its contents are not included in the image or checkpoints.
Do not rely on the cache being populated.

`--format docker` selects Docker schema 2 manifest and descriptor media
types instead of OCI. `--output type=oci` still exports an image layout,
not a Docker archive.

Every RUN uses a fresh VM with a private rootfs overlay. Context files are
captured privately and copied only by COPY; they are never mounted into RUN.
Timeout/failure reaps the VMM; frontend death closes its lifetime pipe. Guest
processes do not survive a RUN boundary. Network defaults to the existing public
IPv4 TCP/DNS policy; `none` omits the NIC. CPU/RAM flags size the VM.

Supported Dockerfile instructions are FROM/AS, RUN, local COPY, completed-stage
COPY --from, ARG, ENV, WORKDIR, USER, CMD, ENTRYPOINT, SHELL, LABEL, EXPOSE,
VOLUME metadata and STOPSIGNAL. COPY supports JSON/globs, numeric or named
`--chown` and octal `--chmod`. The build resolves names in the destination
image's `/etc/passwd` and `/etc/group`; preflight only checks syntax.
`--ignorefile PATH` replaces default ignore rules. Otherwise
`<definition>.dockerignore` takes priority. `Containerfile` prefers
`.containerignore` over `.dockerignore`; other definitions reverse that order.
Simple `$NAME`/`${NAME}` substitutions are supported. `--build-arg NAME` forwards
only that variable; arguments are not secret storage. Images use a single flat
OCI layer, preserving merged deletes, guest ownership/mode, symlinks and hardlinks.
A successful build publishes local tags usable by run; ordinary failures clean
private staging and retain prior tags. Abrupt death can leave unpublished staging.
OCI output requires a new file. Successful RUN instructions publish local
filesystem/configuration checkpoints. Cache hits skip VM launch for that RUN.
`--no-cache` bypasses cache reads and refreshes successful checkpoints. Use
`pvisor builder prune` to remove eligible checkpoints.

This is a Docker build subset: remote/stdin contexts, ADD, ONBUILD, implicit
heredoc interpreters, non-cache RUN mounts, external-image COPY,
extended substitutions, foreign execution, device nodes and file capabilities
are rejected. COPY sources cannot traverse symlinks. OCI registry push, Docker archive output
and multi-platform builds are not implemented. Apple Silicon/HVF has native
acceptance coverage; Linux/KVM needs separate runtime acceptance.

### Publish lazy images {#image-publication}

Publish a local image with `pvisor image publish IMAGE --to URI`.
OCI registry push is unsupported. No destination is inferred from cache settings.
Destinations can be an absolute `file:///` directory, S3 or GCS. Import with
`pvisor pull IMAGE --from SOURCE` or `pvisor image pull`. Imports also support
HTTP(S). This example uses `jq` to read the pinned source URL from the receipt.

```bash
pvisor image pull alpine:3.20
SOURCE=$(pvisor image publish alpine:3.20 --to file:///tmp/pv | jq -r .source)
pvisor image pull alpine:lazy --from "$SOURCE"
pvisor image inspect --format '{{.Pvisor.Source}}' alpine:lazy
```

Import fetches metadata first. Keep the publication available for on-demand file reads.
To replace an existing local name, specify `--refresh`. A failed refresh preserves
the previous binding. Without `--from`, pull uses OCI; `--refresh` requires an explicit source.
See the [shared image cache guide](shared-image-cache.md).

### Maintain the local image pool {#image-maintenance}

`pvisor image df --json` reports the pool format, revisions, objects, bytes and
writable-projection usage. `pvisor image prune` reclaims unreferenced revisions,
content objects, abandoned imports and stale projections while protecting
catalog tags and container-pinned revisions; the default grace is 24 hours and
`--all`, `--until`, `--keep-storage` and `--dry-run` make the scope explicit.
`pvisor image verify` reads every reachable object and fails on corruption.
`pvisor image stats --endpoint tcp://127.0.0.1:PORT` reads process-local cache
server counters; without `--endpoint` it reports local store usage.

## Task owners and durable operations {#session-control}

`pvisor run --config FILE` starts a frontend and a private task owner. Live status, kill, VM
controls and execution capture connect to the owner recorded in the task;
ordinary commands need no socket arguments. Stopped status, review, apply, drop
and inspect run directly in the caller under `session.lock`. Apply/drop refuse a live
owner still holding stage. Interactive execution keeps the original terminal,
allows Ctrl-C to reach the workload, and restores foreground ownership at exit.

The instance protocol is `pvisor-instance-control-4`; same-UID private sockets use bounded newline
JSON and never accept terminal descriptors. Lost replies,
timeouts and cancellation can follow effects and are never automatically retried.

For a newly started, filesystem-isolated Linux host task, use
`pvisor exec -it SELECTOR /bin/sh` to attach a shell. It inherits the
sandbox and ends when the main workload exits. Paused tasks and the
Landlock-only Host path reject attachment. Use
`pvisor status SELECTOR --lifecycle --json` for lightweight lifecycle polling.
`writeback_checked: false` means `completed` describes execution only. Use
full status or `review --history --json` to check pending writes.

See [Session control](../design/architecture.md#session-control) for
control ownership and the [record matrix](../design/records-and-versions.md)
for persistent state.

## Daemon and cache commands {#service}

`run` and `spawn` do not require a sandbox daemon. Invoke `pvisor daemon` directly to serve partial OpenSandbox/E2B profiles, or enable cache/pool components independently.

```bash
pvisor pull --help
pvisor daemon start --help
pvisor daemon start --cache-server --memory-pool
pvisor daemon status
pvisor daemon stop
```

`start` runs in the background. Combine `--cache-server`, `--memory-pool`, `--sandbox-server --cgroup-root DIR` and `--pressure-server --pressure-config FILE` at startup. Without flags it enables only the control endpoint. Repeating `start` reuses a compatible instance; stop and restart to change its services.

Use the same absolute `--state DIR` with all three commands for a custom instance. `status` reports enabled endpoints. Release pressure reservations before `stop`; the detached memory pool and live sandbox VMs survive. See the [daemon guide](../guides/daemon/index.md) for deployment prerequisites. Authorize a local image with `--sandbox-image agent:v1` or `--sandbox-image agent=team/agent:v1`.

## Find the command you need

- **Run Codex:** `pvisor agent codex` writes directly to a trusted project from a VM. Use `pvisor agent delegate codex "Fix the tests"` for staged edits with host Codex. Both need the [agent companion](../guides/agents/codex.md).
- **Review staged changes:** use `review` to see the diff, `apply` to accept selected changes, or `drop` to discard the rest.
- **Understand the execution boundary:** use `status` and `inspect --files`, then read the
  [executor guides](../guides/executors/index.md).
- **Continue a trajectory:** use `replay` only when you already have a supported
  trajectory, after reading the [replay guide](../guides/replay.md).

For example, on a Linux Host with Codex installed and `--safe` available:

```bash
pvisor run --config host.toml --safe -- codex
pvisor review --details last
pvisor apply last --path src
```

`last` can change when you switch directories or start another task.
To keep targeting the same work, use the [full task ID or stage directory](sessions.md#selectors).

### Staging and storage {#暂存与存储}

The table below describes the default CLI behavior. Explicit commit settings,
writable shares and application-compatibility policies can change where writes go.

| Mode or directory | Write destination | After exit |
| --- | --- | --- |
| Ordinary host, no staging | Original workspace | Written to the host; `drop` cannot undo it |
| `--safe` workspace | Copy-on-write stage in task storage | Retained for `review --details`, `apply` and `drop` |
| Workspace with explicit `--stage PATH` | The named stage | Retained; the option also enables staging |
| VM workspace | The named stage or default task storage | Retained |
| Other writes to the VM root | Private temporary upper | Discarded when the VM exits |
| Linux Host `--safe` HOME / XDG state | Separate private stage | Discarded at exit; not part of the workspace Run Bundle |
| Explicit `--mount SOURCE:write` | Host SOURCE | Written directly and persistently; bypasses workspace apply/drop |

Task records and the Run Bundle are stored in run storage. `--stage PATH` chooses
the location; it is not a prerequisite for `--safe` to retain workspace
changes. File review does not undo remote side effects that already happened.

### Filesystem parameters {#文件系统参数}

Host staging, mounted inspection and Host lazy image mounts require Linux FUSE.
On macOS, Host `--safe` and `--stage` are refused. Seatbelt restricts access
but does not stage writes. Use [VM staging](../guides/executors/vm.md) instead.

An ordinary host task writes workspace changes through to the lower by default.
`--safe` retains workspace changes in task storage by default, to be
handled later with `review --details`, `apply` or `drop`. `--stage PATH` only
chooses the storage location and is not a prerequisite for retaining
changes.

```bash
pvisor run --config host.toml --stage ../run-stage -- codex
pvisor run --config host.toml --safe --mount /opt/zcode:read --mount /var/lib/zcode:write -- zcode
pvisor run --config host.toml --access '**/.ssh:deny' -- zcode
pvisor run --config host.toml --access '.env:deny' -- codex
```

`--mount SOURCE:read` grants a host executor read-only access at the original
absolute path and requires `--safe`; `SOURCE:write` modifies host
storage directly. Neither rewrites TARGET, and neither may overlap the
workspace, task storage or writable runtime paths; a read-only share cannot live
under Linux's private `/tmp`. Do not share directories containing secrets.
`--mount SOURCE[:TARGET]:stage` instead adds SOURCE as a lower layer of the
workspace copy-on-write view; it is not an independent directory mount.
`--access PATH-GLOB:deny|warn` accumulates configuration, preset and CLI
rules by default: deny refuses, and warn allows with a warning.
Clearing configuration and default file protection requires an explicit
`--clear-access` before adding CLI rules. deny > warn.
The `:read` access action is rejected; use `:warn`, or
`--mount PATH:read` for true read-only access.

Configure static file and network boundaries before launch. Review staged files after execution
with `review`, accept selected paths with `apply`, and discard the rest with `drop`.
Proxy networking is a cooperative boundary: direct connections can bypass it.

## Safe first run {#安全的第一次运行}

```bash
pvisor run --config host.toml --safe -- codex
pvisor review --details last
```

Host execution preserves the host filesystem view by default; only
`--filesystem sandbox` enables pVisor's synthetic-root/Landlock or Seatbelt
filesystem access policy. `--safe` stages the workspace and gives HOME
(including Codex launched from a shell) a separate copy-on-write view. Without
`--stage`, the changeset and Run Bundle are retained in task storage by default
and can be reviewed, applied or dropped after exit. An explicit
`--stage <PATH>` retains the task and a writable stage, keeps the changes
available for human review, and writes `run-bundle.json` with mode `0600`.

`--strict` requires non-bypassable enforcement evidence for every requested
capability dimension, and otherwise fails closed before the Agent starts. Today
Host and VM both request Network and Subprocess, and neither claims
Subprocess, so `--strict` exits with `UnsupportedPolicy` on those paths. Use the
flag to verify fail-closed behavior, not to mean "a stronger sandbox is ready".
On Linux, `--filesystem sandbox` uses pVisor's rootless launcher with
user/mount/PID namespaces, a minimal bind-projected root, `chroot` and a
kernel-negotiated Landlock policy. `--overlaynet-deny-all` independently adds a
private network namespace; public/allowlist proxy modes remain cooperative. On
macOS, the host executor installs a generated Seatbelt policy only when
filesystem sandbox or network isolation is requested; filesystem policy and
network policy are independent. For a deny-all Run it blocks IP and ambient host
Unix sockets while retaining Session-local IPC. Reads and
selective network policy remain ambient/cooperative and are labeled separately
in the Bundle. The VM executor also reports Session and OverlayFS state.

After completion:

```bash
pvisor review --details last
pvisor fork last -- codex
pvisor apply last --all # or: pvisor drop -i last
```

`fork` snapshots the stopped task's staged filesystem before launching the child.
Pass `--checkpoint ID` to reuse a logical checkpoint. It preserves the staged files and their conflict baseline. Process memory is excluded.

To stop a running task, use `pvisor kill ./stage`. It requests graceful termination
from the task supervisor; check `pvisor status SESSION_ID` for the final state. A
stopped task can still be reviewed and applied or dropped.

## Review pending changes {#review}

`pvisor review edit` counts project, environment and unclassified changes.
It flags deletions, type changes and opaque directories across scopes and
lists up to eight project paths, prioritizing those risks. Use `pvisor review edit --files`
for every recorded path by scope, without contents, logs or action suggestions.
Use `--details` for execution evidence and guarded commands. `--details --diff` adds the project diff.
Scripts use `review edit --json`. `--json` and `--history` are separate from `--details`.

After the workload stops, run `pvisor review edit --diff`. The outcome describes
the original execution; the current stage shows what still needs a decision.
A failed task can leave useful but incomplete results. A checkpoint or historical
record alone cannot authorize writeback.

The bounded diff covers project paths only. For `@root`, check
`pvisor review edit --json` for environment changes even if the project diff
is empty. `handoff.counts` separates project, environment and unclassified
entries; unknown counts do not mean zero. Use `filesystem.changes` for the
full inventory. If completion is `UNKNOWN`, follow the printed status command
to reconcile available receipts. Preserve the stage if evidence is missing.

## Apply staged project changes {#apply}

```bash
pvisor apply SOURCE [OPTIONS]
pvisor review edit --details --diff
pvisor apply edit --reviewed "$REVIEW_ID" --path src --dry-run --diff
pvisor apply edit --approved "${APPROVAL_ID:?}" --path src
pvisor review edit --diff
```

Use the ID printed in the `apply` suggestion from that review as `REVIEW_ID`.
Set `APPROVAL_ID` to the Selection ID from the approved dry run, not `REVIEW_ID`.
For a ready text preview, copy the suggested `pvisor apply ... --approved ...`
command after checking the selection and diff. It preserves the exact paths and
filters. Simply removing `--dry-run` does not bind your write to this preview.
If a diff was skipped or truncated, inspect the files separately before deciding.
For automation, read `review_context.review_id` from the same `review --json`
result you inspected. If absent, stop rather than retrying without the check.
The ID covers the source, scope and **all staged changes**, including binary
files, unselected paths and contents omitted from the bounded diff. A mismatch
blocks the operation (exit 3). Review again after partial acceptance. This
does not lock the stage across commands: keep external writers out of it.

`SOURCE` is required: a task ID, stage directory, workspace selector such as
`last`, or a [staged-bind instance name/ID](#container-staged-binds) (with
`--mount` when needed). Upper directories and internal stage paths, including paths inside the
upper, are refused as apply sources. Shared status/inspect upper selectors are
unchanged. Apply requires a stopped task, valid completion evidence and an
apply-capable stage. The default scope is the recorded project; paths and globs
are relative to that scope. Outside-project changes remain staged.

Writeback cannot be redirected to an arbitrary directory. `apply` rejects
`--target`, `-o` and `--output-dir`. Use `--store` for task lookup.
`SessionService::apply_command` takes an `ApplyCommandRequest` and returns a schema-1 result.

### Selection and output {#apply-options}

| Argument | Contract |
| --- | --- |
| `--path RELATIVE_PATH` | Relative to the project root (`/` for `--rootfs`), not the current directory. Selects descendants; repeatable. |
| `--reviewed ID` | Require the reviewed plan for preview or execution. Without it, the command resolves the current source independently. |
| `--approved ID` | Require the preview's `approval_id` and exactly the same explicit selection, including option order within each repeatable list. Unlike the inventory ID, it binds selected paths and dependencies. Incompatible with `--reviewed` and `--interactive`. |
| `--include GLOB` | Select paths using git-style globs; repeatable. Quote globs against shell expansion. |
| `--exclude GLOB` | Exclude matching paths; repeatable. Exclusions take precedence. Alone, requires `--interactive`. |
| `--all` | Select every change in the current scope. Allows `--exclude`; conflicts with `--path` and `--include`. |
| `-i`, `--interactive` | Open the terminal picker; explicit positive selections preselect matching paths. Conflicts with `--dry-run` and `--json`. |
| `--dry-run` | Read-only preflight: selected changes, required dependencies, blockers and remaining counts. Does not consume staged changes. |
| `--diff` | Requires `--dry-run`. Collect bounded selected-file diffs under the preview locks. Add `--json` for `diff` and `diff_summary` (`complete`, `skipped_files`, `truncated`). Check `required` separately. |
| `--json` | One schema-version-1 result object on stdout; requires `--path`, `--include` or `--all`, and never opens a picker. Diagnostics go to stderr. |
| `--store DIR` | Additional directory for task ID lookup. The default task home is `PVISOR_RUN_HOME` or `~/.pvisor/runs`. |
| `--mount GUEST` | Select the exact staged-bind guest target for a container name/ID; optional for one staged bind, required for multiple. |
| `--rootfs` | Advanced, privileged writeback to the recorded `/` target; refused for container staged binds. |

Without a selection, the picker opens automatically only when **both stdin and
stdout are terminals**. It starts with nothing checked. Non-interactive use must
supply a positive selection (`--path`, `--include` or `--all`); exclusions alone
are rejected, even on a terminal unless `--interactive` is explicit. Positive
selection executes without prompting unless you add `--interactive` or choose
`--dry-run`. Empty, absolute and `..`-containing selection paths are rejected.

In the picker, Space on a directory toggles its eligible subtree. `[~]` means
partial selection: unchecking a child does not reselect it via its parent.
Check the final preview for dependencies. Scripted `--path` remains recursive.

The planner displays explicitly `selected` changes separately from `required`
dependencies such as new parent directories or hard-link peers. A dependency
cannot silently cross the project boundary or override an exclusion; such a
selection is blocked. Stop concurrent editors and other target writers before
applying: preimage checks do not provide a multi-file transaction.

### Terminal review and read-only preview {#apply-preview}

In the picker, ↑/↓ moves, Space toggles, `a` selects all eligible paths, `n`
clears selection, `d` shows a diff, Enter opens preview, and `q` cancels.
Excluded paths cannot be checked. In preview, only `y` applies, `b` returns to the
picker, `d` shows a diff, and `q` quits. Execution pins the source and checks the
preview's expected-plan token. If the plan changes, it shows a fresh preview
and requires confirmation again.

`--dry-run` writes neither the target nor journals, apply ledger or recovery
state. It performs no implicit recovery and creates no target directory or
missing lock files. Preview uses strict read-only observation locks and leases;
preview requires `session.lock` and the applicable lease files.
`run @root` creates them during startup.

### Project authority and recorded targets {#apply-scope}

Linux root-filesystem stages record `ProjectApplyScope` version 1 at launch:
a canonical project `root` other than `/`, plus `device` and `inode` identity.
The ExecutionRecord and Run Bundle carry this scope, bound by the completion receipt.
Apply revalidates that binding and directory identity; replacing the project
directory, changing the contract, or omitting the binding blocks writeback.
Project apply requires the recorded scope. Ordinary workspace stages use only
their owning overlay's recorded target.
Neither that target nor a rootstage's bound project root can be overridden;
apply never guesses a replacement scope.

This restricted rootstage project path supports regular file additions,
modifications and deletions, plus required new directories. Symlinks, special
files, opaque changes, directory deletion/replacement, existing-directory
metadata changes and project-root changes are unsupported. Non-root apply also
rejects logical file modes without owner-read permission, including write-only
`0200`, because recovery must reread postimages without first changing target
permissions. New directories must be caller-owned and owner-readable/searchable.
Private backing permissions do not bypass logical metadata validation. These
restrictions do not redefine ordinary workspace apply.

Advanced `--rootfs` retains its effective-UID-0, same-UID task-lock and storage
requirements: a root-created stage in canonical root-owned storage with
root-owned, non-group/world-writable ancestors. It does not elevate/import a
user-created stage; `/tmp` storage is ineligible. Paths then are relative to `/`.
Non-root project apply on a new contracted rootstage does not authorize rootfs
apply. System writeback is not an atomic OS upgrade or rollback; separately
validate package consistency, services and boot behavior.

### Results and failure handling {#apply-results}

The JSON result has `schema_version: 1`, `operation: "apply"`, `mode`
(`preview` or `execute`), `status`, `source`, `scope`, `selected`, `required`,
`blockers`, `remaining`, `execution`, `candidates` and `plan`. Source identifies
the pinned task/stage/Execution/generation; scope identifies project or rootfs and
the target. `plan` is an opaque confirmation token, not a CLI option.
`remaining.in_scope` and `remaining.outside_scope` predict what would remain
after a ready preview's selected and required paths, or report what remains
after successful execution. Both must be zero for the stage to be empty;
null means unknown. Execution evidence reports `apply_id`, `applied`,
`ledger_confirmed`, `recovery_required` and `error`; `applied` is known only from
confirmed committed intent. Errors before source resolution may have null
`source`, `scope` and `execution`. Parser-level argument errors use CLI diagnostics.

| Exit code | Meaning |
| --- | --- |
| `0` | Ready preview, successful apply, or no matching changes. |
| `2` | Missing arguments, invalid values or unmet selection/terminal requirements. |
| `125` | Unknown option. |
| `3` | Blocked preflight, including conflicts, missing authority/locks, unsupported changes or pending apply. |
| `1` | Execution or service error. |
| `130` | Interactive cancellation. |

When both project-relative and current-directory interpretations match staged
paths, direct project writeback stops. Use `--interactive` or preview the intended
project-relative selection and repeat it with `--approved`. `--reviewed` alone
does not confirm the selection.

For CI, `--require-changes` makes an empty selection `blocked` (exit 3)
on preview or execution, without writes or an approval ID. Use it with
`--path`, `--include` or `--all`, not the picker. It checks for at least one
change across the selection, not every path or the contents of an artifact.

By default, an execution with no matches succeeds without broadening the selection.
An empty `--path` preview returns `no_changes` (exit 0); other empty previews
remain `ready`. Neither issues an approval ID. A skipped or truncated text
diff has `diff_summary.complete: false`, even when the plan can be approved.
If `review_context.file_view` is `target_unavailable`, the original comparison
root could not be verified. No current filesystem inventory or review ID is
provided; preserve the stage and check `review --history`.
A blocked preflight makes no target changes. A pending
apply is blocked without implicit recovery: preserve the stage, its existing
`apply-ledger.json` and recovery evidence for inspection and explicit
reconciliation. No new recovery CLI or automatic repair on retry is provided.
An execution error may leave partial target writes. If `recovery_required`
is true, stop even if the ledger confirms a batch. Compare the target files
with the recorded batch and reconcile before retrying or dropping. Successful apply
does not run tests automatically; validate your project separately.

## Export project files or a rootfs archive {#export}

| Command | Result |
| --- | --- |
| `pvisor export edit --path src --output ../edit-files` | Copy retained project results on Linux. Repeat `--path` or use `--all` for all project changes. |
| `pvisor export box -o box.tar` | Archive a stopped image container's merged rootfs, excluding attached volume contents. Omit `-o` to stream tar to stdout. Live or staged rootfs export is refused. |

For project export, choose a new directory outside the project and stage
under an existing parent. Inspect regular files in `files/` and logical modes,
directories and deletions in `manifest.json`. Deletions are informational.
Empty selections, symlinks, special files, type replacements and opaque
dependencies are refused. Neither export accepts files or consumes pending
changes. Review again before applying; the export may omit dependencies.

## Discard the remainder {#drop}

After each partial apply, run `pvisor review edit --diff` again. Discard affects
**all** remaining changes, including those outside the project. For multiple
staged binds, select one with `--mount` as in the [bind examples](#container-staged-binds).

- **Terminal:** `pvisor drop -i edit` lists the current paths, not a content diff.
  Only `y` followed by Enter confirms. Enter alone cancels (exit 130). The
  confirmation is bound to that list and its content, not to an earlier review.
  A change during the prompt blocks the discard. Requires terminal input and
  output; incompatible with `--reviewed` and `--json`.
- **Scripts:** `pvisor drop edit --reviewed ID` checks the exact inventory from
  the review you approved. Read `review_context.review_id` from that review's JSON.

With terminal input, plain `drop edit` asks for confirmation and requires
terminal output. Use `-i` to require a terminal even in a script. Redirected
input or output and `--json` require `--reviewed ID`; otherwise nothing is discarded. `--json` reports
`dropped` or `already_dropped` on success. If the plan changed, review again;
if an apply is pending, reconcile it first. See [batch decisions](../guides/review-apply.md).
Drop cannot undo accepted host writes or external effects. It leaves the
container in place; use `pvisor rm edit` separately after resolving all stages.

For one stopped `@host` or `@root` task with pending changes, use
`pvisor rm -i edit` to review all remaining paths, discard them and release
the name with one confirmation. Enter cancels both. Exported copies and applied
files remain. If release fails after discard, check `pvisor ps -a --no-trunc`
before retrying plain `rm` by ID. This shortcut does not remove image containers.

## Recover files from a saved workspace {#workspace-versions}

On Linux x86-64 with RNGK, use the container name for a staged
bind or the stage path for a configured VM. `status` and `review` report
the recorded storage choice. `history` lists confirmed WAL + LSM versions
or explains why native staging was used. For multiple staged binds, select
one with `history NAME --mount /work`. Older stages without a catalog cannot
provide versions.

`pvisor doctor --workspace .` reports file counts, logical size, and up to
five large top-level paths. A partial scan gives lower bounds. Exit 1 means
the source check failed. For one OCI `:stage` bind, add `run --versioned` to
refuse fallback before the workload starts. The image and VM still need to qualify.

While the container runs, wait for the tool to finish and pause other writers.
Independent guest execs sync before reporting exit. Within one long-running
agent, run `/dev/pvisor-save tested` inside the guest to request `edit@guest-tested`,
or use the following host commands. The reserved `guest-` prefix identifies
guest requests; names are not test evidence. A name cannot be moved.

```bash
pvisor history pin edit stable
pvisor status edit
pvisor history edit
pvisor review edit@stable --diff
```

`history pin edit stable` publishes first when running and selects the latest
version when stopped. `pvisor history pin edit@2 tested` and `history pin edit@latest tested`
pin existing versions without syncing. Pin a guest label explicitly with
`pvisor history pin edit@guest-tested verified`. Guest labels alone are temporary.
Use a full ID for a container named `pin` or `unpin`.
Live queries show acknowledged versions only. Offline access requires confirmed exit.
Inspect, export and writeback still require a stopped source.

`v1` is the imported project. Subsequent versions represent distinct saved
states, **not every write**. IDs are local to this execution; check the list
first. If it includes `v2` and `app.txt` exists there:

```bash
pvisor history edit
pvisor review edit@2 --diff
pvisor review edit@1..2 --diff
pvisor inspect --files edit@2 -- cat app.txt
pvisor export edit@2 --path app.txt --output ./recovered
```

`edit@2` and `edit@v2` select the same version as `edit --at v2`.
`@initial` and `@latest` select the first and last saved states. Use
`last@2` or `./stage@2` for a task. If a literal path exists at the same
address, use the unambiguous source and `--at` instead. Review compares
with the original project, including edits inherited from a parent. For a
branch, `review retry@1` can therefore include changes even if the child
only ran tests. Use `review retry@initial..latest` for the child's own edits.
Explicit ranges and `--from`/`--to` compare the selected endpoints.
The read-only inspection mount requires
Linux FUSE and a tree without symlinks or special files. Export copies the
selected regular files to `recovered/files/`, even if unchanged, and records
the version in `manifest.json`. `--all` with `--at` selects the entire saved
project. Symlinks and special files in the selection are refused. The output
directory must be new and outside the project and stage.

These commands do not restore processes or write back to the project. Use
`history edit --applied` (or `review edit --history`) for Apply batches.
When a previous version writeback still matches a current proposal, ordinary
review separates verified matching paths from pending edits. This display
does not change the stage, rebase the project or bypass Apply conflict checks.
`history edit --pinned` suggests commands for pinned names only. Drop preserves
pins and lists the names to release before removal.
To accept a saved version before applying the current proposal, preview
`pvisor apply edit@stable --all --dry-run --diff`, then use the printed
approval command or `pvisor apply edit@stable --interactive`. Historical Apply
checks the original project for conflicts and leaves the current proposal
intact. It does not support `--rootfs` or version ranges. Partial Apply leaves the saved views
unchanged. **Full Apply and Drop clear unpinned versions**. Host pins and the
comparison baseline remain readable, with the original version numbers.
`pvisor history edit --pinned` lists pins; `pvisor history unpin edit@stable`
releases a name. After cleanup the last unpin releases the retained archive.
Unpin before restarting or removing the container. Pin updates copy the selected
views and baseline, so allow extra disk space. For automation use `history --json` and
`review --at v2 --json` with the same source.

### Continue from a saved OCI workspace {#version-exec}

For a running or stopped standalone image with one WAL-backed `:stage` mount,
run a new command **before applying the current proposal**. For example, with a script at `/work/test.sh`:

```bash
pvisor exec --name retry edit@2 /bin/sh /work/test.sh
pvisor history retry
pvisor review retry --diff
pvisor apply retry --all --dry-run
```

Unlike `exec edit`, which needs a live container, `exec edit@2` creates a
fresh offline VM. Omit `--name` for an automatic name on stderr. Use `-it`
for a shell. The child uses the pinned image, user and working directory;
it does not resume processes, rootfs edits, network connections or parent
environment overrides. Extra mounts, Compose, configured VM tasks and exec
overrides are not supported. Never run untrusted scripts via `inspect --files`:
its command runs on the host.

The child independently retains the selected files as its `v1`. Review and
Apply still compare the complete proposal against the original project, not
an export directory. Removing the parent does not remove the child's files.
The child is single-use; run `exec retry@latest` with another command to
continue. A changed project may block Apply.

<span id="session-checkpoint-management"></span>

## Task checkpoint management {#task-checkpoints}

`spawn` retains its existing options and defaults. These interfaces support workspace checkpoints for stopped tasks:

```bash
pvisor checkpoint create ./stage/task --request-id before-refactor --json
pvisor checkpoint list ./stage/task --json
pvisor checkpoint show ./stage/task CHECKPOINT_ID --json
pvisor review ./stage/task --checkpoint CHECKPOINT_ID --diff
pvisor inspect --files ./stage/task --checkpoint CHECKPOINT_ID -- ls
pvisor fork ./stage/task --state workspace --checkpoint CHECKPOINT_ID --stage ./stage/branch -- codex
pvisor checkpoint delete ./stage/task CHECKPOINT_ID --json
pvisor checkpoint gc ./stage/task --json
```

Checkpoints belong to the selected task. The default kind is workspace, preserving
the staged upper, preimages, policy and source Execution. Lower layers remain external
path references; this does not save process memory or guarantee that external
lowers remain unchanged. Unique ID prefixes resolve; ambiguous prefixes fail.
Creation requests can be retried with `--request-id`; a deleted result cannot be
captured again by reusing the same key. Forks retain hard-link references to the
source manifest, requiring parent and child stages on the same filesystem;
deletion is refused while references exist. `drop SESSION` preserves the task,
checkpoints and branch references. `apply/drop` require an explicit task and records
confirming it has stopped. `review` JSON distinguishes recorded execution
evidence from the currently selected file view; successful apply/drop advances
the workspace generation.

Reading or forking saved workspace checkpoints requires the source task lease and refuses a running source.

### Full VM execution checkpoints {#full-vm-execution-checkpoints}

For VMs with native capture support, these commands seal CPU, RAM, devices and filesystem state:

```bash
pvisor run --config vm.toml --rootfs /path/to/rootfs --overlaynet off --stage ./stage/task -- /bin/agent
pvisor checkpoint create ./stage/task --kind execution --ram-storage compressed --request-id save-1 --json
pvisor suspend ./stage/task --ram-storage raw --request-id pause-1 --timeout 2m --json
pvisor resume ./stage/task --request-id resume-1
pvisor fork ./stage/task --state execution --checkpoint CHECKPOINT_ID --stage ./stage/branch --request-id branch-1
pvisor checkpoint verify ./stage/task CHECKPOINT_ID --json
pvisor checkpoint gc ./stage/task --kind execution --json
```

`create --kind execution` captures and continues the source. `suspend` succeeds only after publication and confirmed native VM termination; timeout only ends the client's wait and is not termination evidence. Retrying the same `--request-id` does not repeat capture. `resume` restores only the current suspended head, retaining the task ID and creating a new Execution while preserving previous records and Bundles. The original stage remains a selector for the current Execution. Restoration retains the captured guest environment instead of inheriting the shell issuing resume.

Execution forks reject replacement commands. Selecting a historical checkpoint can leave the parent running; without one, a running parent is captured and continued, while a suspended parent supplies its head. The child owns private RAM and filesystem upper layers. `--ram-storage raw|compressed` applies only to new capture and defaults to compressed. `resume` and execution `fork` accept `--eager-ram` to read all RAM before startup. Local Linux restores default to lazy loading. Local macOS restores always materialize RAM and reuse that file for eager startup.

The current native profile supports Linux x86_64 and macOS ARM64 with no network devices and private RAM. Host root `/`, networking devices, shared memory pools, writable RAM backing and cold-page compression are outside this restore contract. `spawn` does not disable networking or DAX or change rootfs to enable capture; `status SESSION --json` reports capability and blockers. Restore requires the same host boot, pVisor binary and firmware.

When the stage is inside the workspace, capture storage is placed outside guest backing roots and recorded as task-owned. When necessary, restored file copies also use an independent directory, with their paths retained in the Execution record for review/apply. Capture retains the guest-visible projection, excluding stage management directories already hidden from the guest. Visible content, metadata and hard-link audits remain complete.

Suspended tasks refuse apply/drop and workspace capture. `kill ./stage` withdraws continuation rights while retaining checkpoint history, allowing subsequent workspace decisions. Execution checkpoints share list/show/delete entries with workspace checkpoints; deletion checks the suspended head, branch references and storage leases. Branch references are retained conservatively; task deletion/archiving has no release interface yet. GC collects unpublished transactions, tombstones and unreferenced RAM content in this task's stores, never published checkpoints. It is not cross-task store-wide collection and does not clean daemon sandbox state.

Immutable base management uses `checkpoint import-base SESSION ROOTFS --json` and `checkpoint verify-base SESSION BASE_ID --json`. Import returns an owned rootfs path usable by subsequent `run --config vm.toml --rootfs PATH`. See [task checkpoint design](../design/session-checkpoint-cli.md#10-当前实现与验收边界) for implementation and acceptance.

## What `--safe` controls {#safe-参数预设}

`run @host` requests the safe profile and independently selects `--network none`. The profile alone does not mean offline. `run @root` stages writes in an offline VM by default, but it can read accessible host credentials. An image container's `:stage` mount controls writeback only.

For existing `spawn` experiments, `--safe` and TOML `[run] profile = "safe"` request the same profile. Neither selects a VM. Prepared JSON `--spec` requests do not accept `--safe`.

```bash
pvisor run --config host.toml --safe -- claude
pvisor run --config vm.toml --safe --rootfs image=my-agent-image:latest -- codex
pvisor run --config host.toml --safe --overlaynet-allow inference.example.com:443 -- zcode
```

| Control | Default or requirement |
| --- | --- |
| Required isolation | Startup fails if required sandbox controls cannot be installed. `--filesystem host` and `--overlaynet off` are incompatible. |
| Workspace and file access | Request staging and apply [file rules](policy.md#presets). A warning, for example on `.env`, does not block a read. |
| Environment | Clear configured `run.pass_env`; explicit `--pass-env NAME` can grant individual variables. |
| Network | Use the program name to set default destinations. `--no-agent-defaults` removes those grants without turning off isolation. |

For defaults, precedence is **explicit CLI > preset > configuration file > ordinary defaults**. The final configuration must still meet the isolation requirements. `--strict` separately checks all requested capabilities, including resource limits.

- macOS host: Seatbelt installs the requested filesystem controls and limits
  sockets to the assigned proxy and allowed local IPC. The agent uses a
  private HOME. Inspect the actual read/write/network observations and validate
  any paths the task must protect. [Executor boundaries](../security/executor-boundaries.md)
- Linux host: `--safe` requires rootless namespaces, a synthetic root, chroot,
  Landlock and a copy-on-write HOME view. Selective egress and Gateway traffic
  are forwarded cooperatively through the supervisor loopback proxy, and direct
  sockets may still bypass it; use a VM or deny-all when a non-bypassable network
  boundary is required. The launcher projects the host HOME through a private
  stage; overlay deny rules do not hide secret files at their original paths
  outside the workspace view.
- VM: requires the existing `auto` network boundary; safe does not select a VM
  automatically.
- container: currently lacks a complete enforcement boundary, so `--safe`
  refuses to start.

Isolation setup failure stops the run. `--safe` cannot be combined with
`--overlaynet off`.

The preset grants only the HTTPS destinations (port 443) in the table below;
other destinations are denied by default.

| Command | Default destinations |
|---|---|
| `codex`, `bash`, `sh`, `zsh`, `fish` | `api.openai.com`, `chatgpt.com`, `ab.chatgpt.com` |
| `claude` | `api.anthropic.com` |
| `gemini` | `generativelanguage.googleapis.com` |

Unknown commands deny ordinary egress. Set grants explicitly with
`--overlaynet-allow HOST:PORT` (which replaces the preset list); existing deny
rules and rate limits remain in force, and Gateway uses explicitly
configured routes.

Linux Host `--safe` stages the workspace for review. It discards changes in
the private HOME and XDG state views at exit. `--pass-env CODEX_HOME` passes
the variable without adding a mount or a private stage for its path.
`--mount PATH:write` grants persistent writes that bypass review.

The Linux sandbox does not automatically share an executable's neighboring
files. For libraries outside the projected roots, use a read-only share such
as `--mount /opt/tool/lib:read`.

`--no-agent-defaults` skips personal Agent files, command-specific network
presets and automatic client adjustments. Under `--safe`, use explicit grants
or Gateway routes.

The typed preset clears configured `run.pass_env` internally;
`--clear-pass-env` also works on its own, and an explicit `--pass-env NAME`
afterward still applies. All commands, including Codex, receive a baseline
environment plus explicitly projected keys. `--safe`
stages the workspace by default; existing container mounts and filesystem lower
layers are retained, and the project base, rootfs and executor are unchanged.
Deliver credentials to the Agent with an explicit `--pass-env`, or let a
configured Gateway hold the upstream key on the trusted side.

Startup summarizes the requested settings. Check [execution evidence](../security/executor-boundaries.md) for the controls actually installed. Keep these limits in mind:

- Without `--safe`, host selective proxies remain bypassable.
- Hostname rules cannot distinguish inference, telemetry and upload APIs under
  the same hostname, or prevent content smuggled inside model requests.
- Wildcard rules cover the OverlayFS view; on Linux the projected HOME may still
  expose sensitive files at their original paths, and explicitly granted extra
  paths need their own protection. Filename rules cannot recognize renamed
  copies, secrets in source code or content in Git history, and there is no
  bulk-read or tool-call attribution monitoring.
- Expanding the share scope or choosing `--rootfs host` increases the accessible
  data; `--safe` cannot be combined with disabling OverlayNet.

## File access rules

```bash
pvisor run --config host.toml --safe --mount /opt/tool:read --access '**/.ssh:deny' --access '**/.env*:warn' -- my-agent
```

`--mount SOURCE:read|write` is a host executor's explicit share, granting
read-only or persistent write access respectively; a read-only share requires
`--safe`. `--mount SOURCE[:TARGET]:stage` composes a lower layer of
the workspace view.
`--access PATH-GLOB:deny|warn` appends file rules and does not replace the
default protections; only `--clear-access` clears them explicitly.
`warn` only warns and is not read-only; file rules cover inspection,
reading, modification and deletion within the view.

Rules match relative to the mount root: `*` does not cross directories, `**` may
cross directories, and matching a directory covers all of its descendants.
To prevent alias bypasses on case-insensitive filesystems, matching is
case-insensitive; absolute paths, empty rules and `.`/`..` path components are
invalid. deny takes precedence over warn. A path that matches deny is hidden
from directory enumeration, and access, creation and modification are refused;
warn allows access and prints the path to the supervisor's stderr without
printing file contents. A warning indicates a filesystem access execution
(including metadata access), not an exact count of content reads; kernel caching
may coalesce accesses.

The default `--safe` deny covers `.ssh` and `.gnupg` directories at any level
and the files `id_rsa`, `id_dsa`, `id_ecdsa`, `id_ecdsa_sk`, `id_ed25519` and
`id_ed25519_sk`. The default warn covers `.env`, `.env.*`, `*.pem`, `*.key`,
`*.pub`, `*.p12`, `*.pfx`, `.aws/credentials`, `.netrc` and `.npmrc`. Public
keys inside `.ssh` are hidden with the directory; public keys outside only warn.
This does not identify every private key; add rules for custom file names.

In TOML:

```toml
[overlayfs]
stage = "../stage-001"
mount = [{ source = "/opt/tool", access = "stage" }]
access = [
  { path = "**/.ssh", level = "deny" },
  { path = "**/.env", level = "warn" },
]
```

Explicit CLI access rules are appended after configuration and safe presets;
deny takes precedence over warn. Rules are stored with the Run and overlay
records.

FUSE and VM virtio-fs share the rule checks. With deny enabled, this version
conservatively refuses all multiply-linked regular files and new hard links to
prevent alias reads; ordinary directory renames, exchanges and deletions check
the affected subtree and refuse the operation when it includes a protected file.
Symlinks are resolved by the mount namespace, and file opens do not follow a
final symlink to the raw backing file. The VM applies rules to the root view as
well and protects the workspace's original paths and the overlay backing
directories. This does not replace executor isolation: host environment reads,
extra container shares and credentials outside this view still require separate
controls. Backing directories should be managed by a trusted supervisor; the
rules do not promise to resist races from other host processes concurrently
rewriting backing files.

## Replay an Agent trajectory {#replay-an-agent-trajectory}

`pvisor replay` assumes the caller has normally created a fresh sandbox. It
replays complete tool batches through `after_step`, rebuilds the selected
Agent native context with fresh observations, then starts the live Agent:

```bash
pvisor replay \
  --agent claude-code \
  --trajectory /input/session.jsonl \
  --after-step 30 \
  --agent-entrypoint /usr/bin/claude \
  --boundary-user-prompt 'Review the fresh observation before continuing.'
```

OpenHands, mini-swe-agent, Pi agent, OpenCode, Codex and SWE-agent use the model
endpoint and credentials already present in their environment. Pi requires the
exact `0.83.0` runtime and accepts native RPC event JSONL containing the core
`read`, `bash`, `edit` and `write` tools. Claude Code uses a temporary bridge
owned by SandboxReplay because its native resume transport inserts wake-up
messages. The bridge validates and removes that exact Resume Transport envelope
before forwarding the model request. It does not enable pVisor Gateway, capture
model traffic or persist a bridge audit. Continuation requires Claude Code
`2.1.119`, `2.1.154` or newer `2.1.x`; older builds, other version lines, or
builds that do not emit the expected resume nonce envelope fail closed before
the first upstream request. Repository tests cover the legacy attachment set
(skill_listing without names, string and object todo/task reminders) and both
native resume envelopes with and without the continue event; the version gate
covers 2.1.119, 2.1.154, 2.1.201, 2.1.220 and 2.1.299. Additional real-binary
spot checks covered 2.1.170, 2.1.190, 2.1.198, 2.1.210 and 2.1.267. Other 2.1.x builds are accepted but can still fail closed during
continuation-session cleanup after prefix tools have run if they introduce an
unknown envelope event or attachment. Claude converts accepted native
attachments into `<system-reminder>` text before the bridge sees the request;
pVisor removes the structured attachment events during native cleanup. A nonce
message may only carry `<system-reminder>` text beside the nonce; a build that
merges an attachment as bare text or a non-text block fails closed before the
first upstream request.

OpenCode requires the exact `1.17.7` runtime and its native
`opencode run --format=json` event JSONL; Codex requires the exact `0.149.0`
runtime and Codex rollout `response_item` JSONL. Both rebuild the native prefix
in the fresh sandbox and invoke their native resume command for continuation.
Codex derives its native session ID from the trajectory's `session_meta`; the
request `session_id` is only a model-router/Run key and cannot override the
native session. When the native session is missing, continuation fails closed.

The equivalent strict replay TOML is:

```toml
[replay]
agent = "claude-code"
trajectory = "/input/session.jsonl"
after_step = 30
agent_entrypoint = "/usr/bin/claude"
max_steps = 200
session_id = "task-291-execution-1"
replay_only = false
disable_thinking = true
boundary_user_prompt = "Review the fresh observation before continuing."
```

Pi uses the same CLI/TOML surface. When the runtime is installed at
`/opt/pi-agent`, for example:

```bash
pvisor replay --agent pi-agent \
  --trajectory /input/pi-agent.events.jsonl \
  --after-step 30 \
  --agent-entrypoint /opt/pi-agent/bin/pi
```

Replay has three modes. The default replays the prefix and continues;
`--replay-only` executes the prefix and stops before a model request; and
`--prepare-only` constructs the prefix without executing tools or requiring a
runtime. `--max-steps` is the total action budget, including replayed actions:
`--after-step 30 --max-steps 50` leaves at most 20 continuation actions;
replay-only's budget must cover the prefix, and continuation must also leave at
least one live action.
`--allow-stale-observations` is an explicit Claude-only escape hatch. The
recorded prefix may contain `Agent`, `TaskCreate`, `TaskGet`, `TaskList`,
`TaskOutput`, `TaskStop`, `TaskUpdate`, `TodoWrite`, `WebFetch` and `WebSearch`.
Those calls reuse the source observation without execution; each reused
observation is recorded as `stale` in `observation-comparison.json` and
`replay-events.jsonl`, and the v3 result becomes `degraded`. The reason is
`stale_source_observation` for read-only/absent operations, `stale_task_state`
for task/todo state mutations (`TaskCreate`, `TaskStop`, `TaskUpdate`,
`TodoWrite`), and `stale_agent_side_effects` for non-Explore `Agent` calls,
whose side effects are not reproduced. Fresh tools (`Bash`, `Edit`, `Glob`, `Grep`, `MultiEdit`,
`Read`, `Write`) are re-executed. Every other tool name and `Bash` with
`run_in_background` remain rejected before execution. `prepare_only` accepts
the stale set without executing any tool.

`--boundary-user-prompt TEXT` appends one user message after the boundary
observation and before live model inference. The TOML spelling is
`replay.boundary_user_prompt`. pVisor writes the prompt into the native session
used for Claude resume as a boundary user event, and the bridge re-inserts it
after the boundary observation in every model request so the continuation keeps
a continuous model history. Structured results record one logical injection;
`native/reconstructed-prefix.jsonl` remains boundary-only, while
`native/continued-session.jsonl` contains the prompt event. A boundary prompt
marker on the replay prefix (active chain) cannot be reused as a new source
prefix in any mode, including prepare-only and replay-only; use the original
trajectory or select a boundary before the marker. Without a configured prompt
the replay boundary is used unchanged. Structured results and replay journals store only injection state,
length and a digest; Agent-native prepared or continued trajectories may
contain the user message. With a prompt configured, the input condition in
`next-action-comparison.json` is `boundary_user_prompt_appended`; text
similarity and tool agreement are then observational only and cannot be read
as replay fidelity under identical input.

The result schema is `sandbox-playback.result/v3`: `phase` is `prepared`,
`replayed` or `continued`; `quality` is `verified` or `degraded`;
`agent_status` distinguishes `not_started`, `completed`, `max_steps` and
`failed`, plus state/output locations, artifacts and an optional structured
failure. For Claude, `agent.version` reports the detected executable version
when a runtime is resolved; prepare-only records the profile version. The native
format is `claude-code/native-jsonl-2.1.220` and the profile identifier is
`claude-code/2.1.220/native-resume-v1`. Failed results keep the logs and native
trajectory already produced;
even when the OpenHands process exits 0, the result is still a failure if the
controller reports a fatal status. Non-Claude callers use `prepare_only = true`
to construct a prefix without executing replay.

`disable_thinking` belongs to `[replay]` and is also exposed as
`--disable-thinking`. Claude Code's protocol bridge applies it to the upstream
request; OpenCode omits its `--thinking` flag when it is set. It does not turn
on Gateway routing. Optional `[run]`, `[overlayfs]` and `[overlaynet]` sections
create an outer managed `pvisor run --config FILE`; they do not change the inner replay model
path. Replay's filesystem parameters are governed by `pvisor replay --help`;
do not copy `spawn`'s `--stage/--mount` grammar directly.

By default, replay's internal state, WAL, manifest, fresh-observation
comparisons and native working files remain under
`/tmp/pvisor-sandbox-replay` and disappear with the sandbox. Replay does not
enable pVisor Gateway, a model-traffic capture store or a Claude Resume
Transport audit. A caller that explicitly selects `--state-dir` or
`--output-dir` owns those files. Use `--replay-only` to execute the prefix and
stop before live inference, or `--prepare-only` to construct it without
execution.

## One configuration model

`pvisor run --config FILE` has one canonical `SessionConfig`. The CLI covers its common fields,
but fresh CLI launches set `run.inherit_env` to false regardless of the
program name or TOML value. Use `--pass-env NAME` for specific variables.
`--config` reads an explicit TOML `SessionConfig`. pVisor does not discover a
hidden project configuration file.

`--spec` executes a prepared JSON `SessionSpec` on the host. It requires
`--result-file` and accepts only `--stage` alongside it.
Like `run --config FILE`, it requires a new path outside task storage. The JSON
wraps the `ExecutionResult` in the `result` field.
Set timeouts, resource limits and policy in the JSON itself. Other options
and replacement commands are rejected before execution.

Use a TOML file for structured network rules, model routes
and VM tuning. For example, save this as `run.toml` for a Gateway-enabled build.
The host supplies `OPENAI_API_KEY`; do not put its value in the file.

```toml
filesystem = "sandbox"

[run]
agent = "my-agent"
executor = "host"
command = ["my-agent"]

[overlayfs]
stage = "../stage-001"
mount = [{ source = "/opt/tool", access = "stage" }]
access = [{ path = "**/.ssh", level = "deny" }]

[overlaynet]
mode = "proxy"
policy = "allowlist"

[[overlaynet.rules]]
host = "api.openai.com"
ports = [443]

[[overlaynet.deny]]
host = "169.254.0.0/16"

[[overlaynet.limits]]
bytes_per_second = 1250000

[gateway]
mode = "route"

[[gateway.routes]]
name = "openai"
provider = "openai"
upstream = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"

```

Run it with `pvisor run --config run.toml`. Gateway routes authorized model
requests without saving a transcript. Check the Run Bundle
for execution results. Explicit CLI scalars replace TOML scalars. A new
`--overlaynet-allow` list replaces configured grants, `--mount` replaces mounts
and `--access` appends rules. The serialized `[overlayfs]` fields `stage`, `mount`, `access` and
`max_size` map to `--stage`, `--mount`, `--access` and
`--overlayfs-max-size`. The command after `--` replaces `run.command`.
Before publishing success, the runtime sums the logical sizes of regular files
in the final changeset, once per path. This excludes task logs and metadata
and does not bound peak disk use. Exceeding the limit fails the task and
returns a nonzero CLI status without discarding changes or replacing the
child's exit code. Workspace fork refuses a stage with this limit.

Use `--vm` for a VM or set `run.executor` in TOML
to `host` or `vm`. Without `--vm`, the selected file determines
the executor; the default is `host`. For plain Host execution without Agent
files or presets, use `run --config host.toml --no-agent-defaults`.
This can write directly to the host and is not equivalent to `run @host`.
`--rootfs`, `--cpu` and `vm.image_store` require VM.
Task proxy and Gateway admin addresses default to `127.0.0.1:0`. Port `0`
lets the OS choose; a fixed port is used as supplied or binding fails.

The [native OCI executor is retired](../guides/executors/container.md).
Use `pvisor run IMAGE` for an image in a VM. For a VM task, `--rootfs PATH`
or `--rootfs image=IMAGE` replaces the configured source, clearing the other one.

`--vm` uses statically linked `pvisor-vm` and its embedded init to boot a
minimal Linux guest. `vm.ram_backing` creates a new
private file backing live RAM. In ordinary file-backed mode, omitting it creates
an execution-local file in the user cache, deleted on normal exit; the cold pager
below instead uses anonymous RAM without a live backing file. Setting
`ram_compression = true` under `[vm]` selects the PVZRAM v2 manifest and immutable
Zstd Seekable base/delta sidecar files
at startup, requiring Linux FUSE. On macOS, restoring local VM snapshots
materializes the verified RAM image in private temporary storage before mapping;
allow disk space for its full logical size. The external FUSE pager is unavailable.
Use the live VM options below or call `pause`, `resume` or `offload` on the
`Execution` returned by `ExecutionHandle::execution()` in Rust.
A new offload destination must be on the backing's existing filesystem.
Reclaim reports sampled residency, not guaranteed zero RAM. The file is not a
complete VM snapshot. Existing [storage/control tests and compressed artifacts](../design/offload/index.md#experiments)
establish limited implementation evidence, not end-to-end guest correctness or
production memory savings. Compressed exit still does not commit a new generation:
writes after the last resume may be discarded, leaving only the last committed head.

### VM memory and control options {#vm-memory-options}

Select `run.executor = "vm"` and put advanced settings in `[vm]`.
Use `pvisor run --config vm.toml --cpu 2 --memory 1GiB` to override resources.
`-M` selects the automatic pool. See the [configuration example](config.md#vm-control-memory).

| TOML field under `[vm]` | Default / purpose |
| --- | --- |
| `control_socket` | Automatic private endpoint; override only for debugging |
| `ram_backing` | Execution-local in file-backed mode; new files only |
| `ram_compression` | `false`; Linux FUSE Seekable backing |
| `cold_ram_compression` | `false`; Linux x86_64 local live cold pager |
| `ram_dedup` | `false`; best-effort host dedup advice |
| `memory_pool` | Unset; `auto` or an external pool socket |
| `node_socket` | Unset; same-host service for immutable images/restored RAM |
| `snapshot_filesystem_pool` | Unset; immutable lower pool for Linux x86_64 offline native checkpoints |

The local cold pager combines reclaim and instance-local compression in one
option; there are no separate cold-reclaim and local-compression toggles. It
conflicts with backing/FUSE compression, dedup, external pools, snapshot
capture/restore, the snapshot filesystem pool and whole-VM offload. Dedup
conflicts with either compression mode and external pools. These conflicts are
checked after config/CLI merging. Disable conflicting settings in TOML.
The filesystem pool must be host-owned, outside VM-writable roots and snapshot
stores, and on the task's volume; setting a node socket does not grant transparent
recovery if the service fails.

### Live VM Execution controls {#vm-instance-control}

Normal controls read the canonical private owner address from the task record:

```bash
pvisor status last --json
pvisor suspend last --vm-pause
pvisor resume last
pvisor suspend last --vm-offload --vm-ram-file /private/vm-ram/offloaded.ram
pvisor resume last --vm-load
```

`status` reports task state. `suspend --vm-pause` pauses vCPUs;
`--vm-offload` uses stronger CPU/device quiescence and optionally writes a
host-only RAM file on the same filesystem. Pause and offload conflict;
`--vm-ram-file` requires offload. Live `resume`, including `--vm-load`, continues
the same Execution without restoring a snapshot. Ordinary suspend captures an
execution checkpoint and stops the Execution. Stopped resume restores that sealed
checkpoint. Live transition replies contain JSON `status` and `value`.

Live pause/offload rejects `--request-id`, `--ram-storage` and explicit
`--timeout`. `resume --vm-load` rejects `--request-id` and `--eager-ram`.
Debug sockets cannot be combined with a lookup store or a status review
or lifecycle projection.

`--vm-socket PATH` is a debug override, requiring `--vm-session-id ID` and
`--vm-execution-id ID`; any positional selector must match the explicit task ID.
These flags are hidden and local to status/suspend/resume. `vm.control_socket`
chooses the path at VM creation. Both CLI and embedded custom endpoints must be
inside canonical `/tmp/pvisor-host-<UID>` (usually `/private/tmp` on macOS), with
same-UID non-symlink `0700` ancestors and a `0600` socket. Existing sockets are
never overwritten. Default paths use `sessions/<session-id>/<execution-id>/control.sock`;
the terminal owner removes discovery when the Execution ends. Executors exclude
the whole authority root from Guest access. These are host records, not guest
discovery files. For the debug override's cancellation behavior, see
[owner control limits](../design/architecture.md#host-limits) and the [owner protocol](../design/architecture.md#host-wire) for framing.

### VM local live cold compression {#vm-cold-ram-compression}

Set `cold_ram_compression = true` under `[vm]` on Linux x86_64. The default
is `false`. The runner automatically starts an experimental userfaultfd
pager over private anonymous RAM with bounded instance-local `LocalColdRamStore`.
It needs neither FUSE nor a pool and is distinct from `vm.ram_compression`.

Kernel-fault userfaultfd syscall or `/dev/userfaultfd` permission is required;
compiled support is not authorization. Missing permission fails startup without
fallback, and pVisor changes no global sysctl. See [local compression](../design/memory-optimization/compression-local.md#direction)
for a user-specific ACL grant/revoke example and restricted mappings/build features.
It rejects `vm.ram_backing`, `vm.ram_compression`, `vm.ram_dedup`,
`vm.snapshot_filesystem_pool`, snapshot capture/restore and whole-VM offload.
Linux external `vm.memory_pool` negotiates physical sharing (private COW mappings,
no userfaultfd) or sealed compressed objects (local decode, kernel-fault userfaultfd). It requires private anonymous RAM and is mutually
exclusive with instance-local compression. Guest execution continues between short capture/recheck windows
without application participation: this is eviction/refault probing, not ordinary
pause or a true read-access heat detector. No production-density gain is promised.

### VM RAM dedup advice {#vm-ram-dedup}

Set `ram_dedup = true` under `[vm]` to opt into cross-workload content-sharing risks. The default is `false`. This is not a promise of savings. It conflicts with `vm.memory_pool`, `vm.ram_compression`, `vm.cold_ram_compression` and `PVISOR_EXPERIMENTAL_MEMORY_POOL`.

On Linux, a fresh VM with dedup enabled and no explicit `vm.ram_backing` uses private anonymous RAM eligible for KSM. This path does not support whole-VM offload. Explicit writable RAM backing keeps shared mappings and skips dedup advice.

The runner calls `handle.advise_ram_dedup()` explicitly and writes a best-effort installation report to stderr; advice failure does not stop execution. Linux advice covers ordinary private anonymous RAM and restored private COW mappings. Live `MAP_SHARED` RAM is skipped without mapping conversion; macOS reports unsupported for otherwise eligible mappings. `accepted_bytes` means advice was accepted for those ranges, not merged bytes, savings or an enabled KSM scanner. No global KSM settings change and no new service is required. See [current integration and evidence](../design/memory-optimization/deduplication.md#direction) for eligibility, snapshot ownership and validation limits.

### Check local prerequisites {#doctor}

```bash
pvisor doctor
pvisor doctor --json
```

Run this check in the same terminal or runner that will launch the task.
An outer sandbox can change which directory owners, devices and namespaces
the process sees. If an ownership check fails, verify the executable path and
UID mapping rather than changing system directory permissions.

Read the checks for your intended mode. Missing VM firmware does not rule out
`@host`, and a successful KVM probe says nothing about Host staging. A preflight
does not run your workload, boot a guest or prove isolation. Verify staging with
the [first-run exercise](../start/first-run.md#agent-style).

Exit 0 means the report was produced, **not** that all checks passed. In
schema 1, `operation` is `doctor`. Read `checks.owner_executable`, `checks.sandbox_scratch`, `checks.fuse`,
`checks.filesystem_namespaces` and `checks.network_namespaces`. Each has a
`status` (`available`, `unavailable`, `unknown` or `unsupported`) and `reason`.
`unknown` is not a pass; `unsupported` can mean the probe itself is not
implemented on this platform. The FUSE check opens the device without mounting.
`vm` contains the [VM report](#vm-check); `next_steps` gives guidance for
`host`, `root`, `image` and `staged_bind`.
`cli_version` identifies the build version. `host_checks_passed` requires all
five Host checks to be `available`, independent of VM availability.
The scratch check tests private launcher storage outside projected state.
If it fails, set `TMPDIR` to a writable directory outside `HOME` and the XDG state directories.

### VM availability preflight {#vm-check}

```bash
pvisor doctor --json
```

The `vm` object uses schema version 1 with `operation: "vm-check"`,
`platform`, `architecture`, `backend`, `can_create_vm`, `reason`, `firmware`,
`boot_verified` and `scope`. Linux opens `/dev/kvm`, requires KVM API 12 and
creates/closes an empty VM. Apple Silicon attempts HVF VM creation/destruction.
It never changes device permissions or boots a guest.

Firmware is `embedded`, `bundled_unloaded`, `missing` or `unsupported`.
Discovery does not load bundled firmware; `boot_verified` is always false.
Rootfs, guest tools, staging and lifecycle capabilities require separate checks.
Reporting unavailable virtualization is a successful query (exit 0); inspect
the JSON fields rather than the exit code alone. Plugin default/fallback
authorization is defined in the [plugin policy](../guides/agents/plugins.md#execution-policy).

### VM rootfs and executor boundaries {#vm-rootfs}

With `--vm`, `--rootfs image=IMAGE` pulls an
OCI/Docker image directly, without invoking Docker, Podman or Buildah. When no
explicit rootfs or image is supplied, Linux uses the host `/` through virtiofs
and OverlayFS by default, preserving the host runtime, PATH and HOME without
pulling an image. On macOS, supply a Linux rootfs or image explicitly.
Manifests and layer digests are verified, the host architecture selects
`linux/arm64` or `linux/amd64`, and the unpacked rootfs becomes the shared
lower layer of a pVisor OverlayFS. `vm.image_store` overrides the platform cache
directory. OCI cache targets are marked immutable, and this protection survives
logical checkpoint/fork, so `pvisor apply` cannot mutate a rootfs shared by
other Runs.

On Linux, `--vm --rootfs host` selects the host `/` as the VM rootfs lower.
`--rootfs <PATH>` uses a
prepared directory and `--rootfs image=<PATH>` uses an OCI image or image path;
the three are mutually exclusive, and host rootfs is rejected on macOS. This is
the unified rootfs syntax; `--mount SOURCE[:TARGET]:stage` composes extra lower
layers for the guest workspace, and the current workspace is the implicit bottom
layer. Read/write explicit host shares are currently supported only by the host
executor. Workspace changes enter the named stage or default task storage and are
retained after exit; other writes to the VM root use a temporary upper and are
discarded when the VM exits.

The merged rootfs is guest `/`, and `/workspace` becomes the guest cwd. On both
Linux and macOS, `pvisor-vm` serves pVisor's rootfs and workspace
copy-on-write unions directly over virtio-fs. The VMM never re-exports a host
FUSE mount and does not materialize or reconcile either tree. Linux uses KVM and
Apple Silicon macOS uses HVF through the same executor. Linux static musl and
macOS ARM64 product builds embed the compressed guest kernel, require no firmware
shared library at runtime. Linux static builds reject `--vm-library-dir`;
macOS product builds use the embedded kernel regardless of that directory. Source builds prepare the repository-maintained firmware through
`mise run build` or `mise run fw -- build`. Runtime resolution only uses local
firmware and fails when it is missing; it neither downloads nor compiles it.
For standalone macOS Cargo builds without a build-time kernel input, `--vm-library-dir` selects an existing firmware directory. OverlayNet `auto` uses the non-bypassable VM smoltcp IPv4
TCP/DNS driver, while Gateway uses an internal route through the guest
virtual router. Linux additionally confines the VMM with namespaces and
Landlock. The macOS VMM still has the invoking user's host permissions, so
despite the guest-kernel isolation the first OCI-image version must not be
treated as a hostile multi-tenant boundary.

On host execution, the four visible OverlayNet policy flags and
Gateway routing automatically enable the proxy driver. `--safe` stages the
workspace by default and `--mount` adds explicit lower layers; see
[Staging and storage](#暂存与存储) for write destinations. When a stage is nested
inside a base or compose layer, pVisor hides that subtree from the merged view
and rejects guest tries to recreate it. VM Runs create no live host
mountpoint, preventing host indexers from recursively entering `<stage>/merged`.
The reverse topology, where a stage contains a lower layer, is rejected. Until
pVisor can safely materialize a complete merged-vs-base diff, a composed Run
rejects a subsequent `pvisor apply`. Selective host network rules
apply to traffic through the explicit proxy. Host deny-all uses a namespace or
Seatbelt to block direct egress. On a pVisor VM, `auto` uses smoltcp IPv4 TCP/DNS and
`off` leaves the guest offline; deny-all still permits configured internal
Gateway routes. See [network boundaries](../guides/policies/network.md) for the
scope of each path.

#### Use a sealed rootfs {#prepared-rootfs}

Prepare a quiescent, independent Linux rootfs in a private store using the
Rust SDK's `SnapshotStore::prepare_rootfs`. Set `BASE_ID` to the returned
base's `reference().id`. Keep the store outside the workspace,
stage, every guest-visible path and writable VM backing/control paths.

```bash
pvisor run --config vm.toml --rootfs-base-store /srv/pvisor-bases --rootfs-base BASE_ID -- /bin/sh
```

Initial preparation copies and verifies contents and metadata, then commits a
persistent pin. Later ordinary CLI runs have
the task owner authenticate the object, acquire a lifetime lease and attach
the Immutable physical lower without sealing it again. The workspace remains
live by default; an explicit [sealed workspace](#prepared-workspace) can select
a fixed generation.

`--rootfs-base-store` and `--rootfs-base` must be supplied together. They conflict
with `--rootfs` and OCI image sources; the host executor and JSON
`--spec` reject them. TOML uses `vm.prepared_rootfs.store` and
`vm.prepared_rootfs.base.id` with explicit `[run] executor = "vm"`. A recorded
`vm.rootfs` must match the authenticated result. The store pin survives process
exit and GC; there is currently no prepared-entry removal API. External store
edits are unsupported. This source currently rejects execution checkpoint
capture/restore; workspace logical checkpoints remain independent.
Apply protection on ordinary directories, OCI or lazy projections does not
grant this physical ownership.

On Linux x86_64, a fresh native launch with an authenticated prepared rootfs
automatically requests read-only FLUSH elimination for that VM. Set
`preserve_readonly_flush = true` in `[vm]` to keep the original behavior.
The guest must negotiate support, and only
eligible local Immutable read-only fds skip backend FLUSH. Older guests and
ineligible fds retain the original FLUSH. SDK calls without a selected and
authenticated prepared rootfs (including calls supplying only a `with_rootfs_base`
owner), and macOS retain their previous behavior. This
FLUSH default does not enable negative caching, WB or DAX.

#### Use a sealed workspace {#prepared-workspace}

Prepare a quiescent project in a separate private store using the Rust SDK's
`SnapshotStore::prepare_workspace`, then run from the live project directory.
Set `WORKSPACE_ID` to the returned base's `reference().id` and `ROOTFS_ID` to
the prepared rootfs ID.

```bash
cd /srv/project
pvisor run --config vm.toml --rootfs-base-store /srv/pvisor-bases --rootfs-base ROOTFS_ID \
  --workspace-base-store /srv/pvisor-workspace-bases --workspace-base WORKSPACE_ID \
  --stage /srv/pvisor-stages/review-1 -- /bin/sh
```

Initial preparation copies
and verifies contents and metadata. A persistent pin survives process exit and
GC; later task owners authenticate the workspace catalog again and acquire a
lifetime lease without sealing the source again.

Reads use the selected fixed generation; subsequent host project edits do not
enter the current Run's snapshot read view. Writes enter a fresh stage. Ordinary
`pvisor apply` still targets the original live project, checking the snapshot
baseline for selected written paths and retaining conflicts. This does not
provide serializable transaction checks over every read path. `apply --target`
is removed globally, including for prepared workspaces; writeback uses the
recorded target.

Supply both workspace arguments together. They require prepared rootfs, a
native VM, a fresh stage and one workspace lower. TOML uses
`overlayfs.prepared_workspace.store` and `overlayfs.prepared_workspace.base.id`.
Explicit host execution, JSON `--spec`, compose, logical workspace
checkpoint fork/restore and execution checkpoint capture/restore are rejected.
Creating and reading workspace checkpoints remain independently available.
Keep the two stores independent of each other
and outside the project, stage, guest-visible paths and writable VM
backing/control paths. External store edits are unsupported. This entry inherits
the [scoped prepared-rootfs read-only FLUSH default](#prepared-rootfs).
Linux-hosted Rust native guests reuse eligible immutable lower file data even
without sealing the whole workspace. This does not enable negative caching, WB or DAX. Set
`vm.preserve_readonly_flush = true` to preserve the original FLUSH.

## Run project discovery {#run-项目发现}

The current directory is the default project association. `--mount` identifies
additional host lower layers and, optionally, their Agent-visible paths. Each
Run receives an independent directory under pVisor's default records root. If
that root would fall inside the selected OverlayFS base or a compose layer,
pVisor instead uses the system temporary Run root to keep the writable stage
disjoint:

```text
project/                         # reusable workspace / default base

~/.pvisor/runs/
└── run-<uuid>/                  # one generated Run and default stage
    ├── run.json
    ├── run-bundle.json          # mode 0600; outcome + safety + changes + effects
    ├── overlay.json             # when OverlayFS is enabled
    ├── upper/
    ├── merged/
    ├── checkpoints/
    ├── lease.lock
    └── control.sock             # while a live OverlayFS Run is available
```

Shared lifecycle selectors used by `status` and `inspect --files` accept a Run id,
Run directory, project workspace, `run.json`, upper, or merged path. `apply`
accepts only a task ID, stage directory or workspace selector (including `last`),
not upper or internal stage paths. A project workspace selects its latest Run;
apply writes to that Run's recorded target or bound project scope, never an
override. `--store` selects lookup storage, not the writeback destination:

```bash
pvisor status /path/to/project
pvisor inspect --files /path/to/project -- rg TODO .
pvisor apply /path/to/project --all
pvisor apply /path/to/project --path src --path tests/unit
pvisor apply /path/to/project --include 'docs/**' --exclude 'docs/generated/**'
pvisor apply /path/to/project --store /path/to/run-store --all --exclude 'build/**'
pvisor drop -i /path/to/project
```

`inspect --files` creates a separate kernel-read-only view. `apply` and `drop` refuse
to mutate a live Run. A filtered apply is dependency-closed and repeatable:
unselected paths remain staged, while opaque directories and hard-link groups
remain atomic. Each successful batch is persisted in `apply-ledger.json`.
The overlay records a durable first-touch fingerprint for every mutated target
path. `apply` fails closed if a selected target path changed after staging;
prepared batches recover forward, and individual non-directory replacements
commit with a same-directory atomic rename. The host filesystem still provides
no single atomic commit point for an arbitrary multi-file batch.
Applying all remaining changes or dropping the stage is terminal; `drop` cannot
undo already applied batches, and `apply` cannot recover discarded changes.
Terminal cleanup removes `upper`, `work` and other disposable staging data but
retains compact Run/Overlay metadata, the apply ledger and capture artifacts.

### Shared image file cache

`pvisor daemon start --cache-server` serves OCI image files on a Unix socket at
`pvisor/cache.sock` in the user cache directory by default. Use
`--cache-image-store DIR` for an existing OCI store. The Rust cache client uses
`PVISOR_CACHE_SERVER` and verifies bounded reads with SHA-256. Publish portable
images with `pvisor image publish IMAGE --to URI`.

Set `--images-max-bytes N` to enable periodic pruning of unreferenced shared
image data. See [image maintenance](../guides/daemon/index.md#image-maintenance)
for the lifetime of sandbox pins.

`GET /v1/image-metrics` with the lifecycle API key returns
pool, GC and optional cache-worker counters for controllers.

VM image runs automatically probe the default socket; when the service is
available they attach the remote image directly to the virtio-fs service as a
read-only lower without an intermediate host FUSE mount, fetch 1 MiB blocks on
demand, and cache them persistently. A missing or stale default socket
falls back to local OCI preparation. An explicitly configured server must work;
`PVISOR_CACHE_SERVER=off` forces local preparation. Explicit rootfs directories
keep their current behavior. See the
[shared image cache protocol](shared-image-cache.md) for the full protocol,
limits and SSH remote access.


Use `pvisor daemon start --memory-pool` for local runs, or add `--memory-pool` to a sandbox deployment. The daemon manages the detached pool worker. Native `pvisor run --config vm.toml --vm-memory-pool SOCKET` remains an explicit runtime option with platform/protocol limits, not a service launcher.

Physical/legacy pool loss fails dependent VMs; Linux sealed-compressed clients retain local recovery and stop new publication. Select it with daemon `--memory-pool-mode compressed`. See [daemon pool activation and budgets](../guides/daemon/index.md#memory-pool); historical macOS compressed-pool results retain their [version scope](../design/memory-optimization/proof-of-concept.md#v1-integration).
