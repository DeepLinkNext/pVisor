# Container chaos and soak

These opt-in campaigns use the [prepared runtime](../../podman/README.md).
They do not contribute to the Podman CLI compatibility result.

| Driver | Scope and instructions |
| --- | --- |
| `chaos.py` | Bounded macOS container transitions; [manual](CHAOS.md) |
| `application_chaos.py` | Linux/KVM HTTP application, VM/owner faults and shared data; [manual](APPLICATION_CHAOS.md) |
| `cli_chaos.py` | CLI and memory-pool transitions under systemd resource limits |
| `soak.py` | Linux image/compiler workloads, application chaos and Go contracts |

For CLI chaos, freeze the CLI with built-in daemon commands and matching firmware. Run the whole
process tree in a test-owned systemd user service:

```sh
systemd-run --user --unit=pvisor-cli-chaos-UNIQUE \
  -p MemoryMax=1536M -p MemorySwapMax=0 -p CPUQuota=150% -p TasksMax=384 \
  -p Nice=10 -p IOSchedulingClass=idle --working-directory="$PWD" \
  python3 tests/hardware/container/cli_chaos.py --binary /absolute/frozen/pvisor \
  --output /absolute/new/short/evidence --seconds 7200 --seed 10251526
python3 tests/hardware/container/audit_cli_chaos.py /absolute/new/short/evidence
```

Keep the private socket/evidence path short. The driver owns at most two
1-vCPU/256-MiB VMs, verifies exact generation markers and bytes, and pauses
admission under host memory/disk/load pressure. `--scenario` selects a focused
campaign; `--inject-pool-loss` enables an explicit final owned-pool fault.
Neither an incomplete selection nor a stopped campaign is a full-profile pass.

For soak, build the static HTTP fixture from the application manual, prepare a
test-owned parent slice, and keep the controller/evidence monitor bounded:

```sh
systemctl --user start pvisor-soak-owned.slice
systemctl --user set-property --runtime pvisor-soak-owned.slice \
  MemoryMax=6G MemorySwapMax=0 CPUQuota=600% TasksMax=2048
systemd-run --user --scope --slice=pvisor-soak-owned.slice \
  -p MemoryMax=4G -p MemorySwapMax=0 -p TasksMax=1536 \
  /usr/bin/python3 tests/hardware/container/soak.py --binary /absolute/frozen/pvisor \
  --http-binary /absolute/app-http --output /absolute/new/evidence \
  --seconds 21600 --product-slice pvisor-soak-owned.slice
```

The Linux drivers require pidfd support and delegated cgroup v2. Stop only the
owned units. Retain command bytes, input hashes, resource samples and failed
stores; cleanup errors remain failures. Audits recheck saved evidence without
starting VMs. See [test architecture](../../README.md) for ordinary regressions.
