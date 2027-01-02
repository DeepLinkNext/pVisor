"""Adapted network acceptance, deliberately separate from the unmodified corpus."""

import argparse
import hashlib
import ipaddress
import json
import os
import select
import socket
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from awesome_probes import wait_for
from check_awesome import REVISION, unpack
from deploy_awesome import HERE, Trial, catalog, cleaned, environment, local_inputs

CAPS = {
    "wireguard": ("NET_ADMIN",),
    "pihole-cloudflared-DoH": ("NET_ADMIN", "SYS_NICE", "SYS_TIME"),
}

# setcap needs a guest-native filesystem. Keep the original binary for cold starts.
FTL_START = """\
mkdir -p /dev/ftl
if ! test -L /usr/bin/pihole-FTL; then
    mv /usr/bin/pihole-FTL /usr/bin/pihole-FTL.orig
    ln -s /dev/ftl/pihole-FTL /usr/bin/pihole-FTL
fi
cp /usr/bin/pihole-FTL.orig /dev/ftl/pihole-FTL
export PATH=/dev/ftl:$$PATH
exec /usr/bin/start.sh
"""


def adapt(name, model):
    services = model["services"]
    model["volumes"] = {"settings": {}}
    if name == "wireguard":
        server = services["wireguard"]
        server["cap_add"].remove("SYS_MODULE")
        server["pid"] = "private"
        server["volumes"] = ["settings:/config"]
        server["environment"]["LOG_CONFS"] = "false"
        services["client"] = {
            "image": server["image"],
            "cap_add": ["NET_ADMIN"],
            "entrypoint": ["/bin/sleep", "180"],
            "volumes": ["settings:/client:ro"],
            "ports": ["51821:51821/udp"],
        }
    else:
        dns = services["pihole"]
        dns["volumes"] = ["settings:/etc/pihole"]
        dns["environment"].pop("FTLCONF_webserver_api_password")
        dns["entrypoint"] = ["/bin/sh", "-ec", FTL_START]
    for service in services.values():
        service["ports"] = ["127.0.0.1:0:" + p.split(":")[-1] for p in service["ports"]]


def check_inputs(directory, model):
    local_inputs(directory, model)
    for service in model["services"].values():
        if any(not port.startswith("127.0.0.1:0:") for port in service["ports"]):
            raise ValueError("expected dynamic loopback ports")


def dns_answer(port, name, protocol):
    output = subprocess.check_output(
        [
            "dig",
            "-r",
            "@127.0.0.1",
            "-p",
            str(port),
            name,
            "A",
            "+short",
            "+tcp" if protocol == "tcp" else "+notcp",
            "+ignore",
            "+time=5",
            "+tries=1",
        ],
        timeout=10,
    )
    addresses = [ipaddress.IPv4Address(line) for line in output.decode().splitlines()]
    if not addresses or not all(ip.is_global for ip in addresses):
        raise RuntimeError("no public A record returned")


def pihole(trial):
    wait_for(
        trial.port("pihole", 80), "/admin/login", lambda s: "Pi-hole" in s, time.monotonic() + 30
    )
    for protocol, domain in [("udp", "example.com"), ("tcp", "example.org")]:
        dns_answer(trial.port("pihole", f"53/{protocol}"), domain, protocol)
        dns_answer(trial.port("dnscrypt-proxy", f"5054/{protocol}"), domain, protocol)
        trial.execute(
            "pihole", f"grep -Fq 'forwarded {domain} to 172.20.0.2' /var/log/pihole/pihole.log"
        )
    logs = trial.compose("logs", "--tail", "200", capture=True, timeout=15)
    if "[cloudflare] OK (DoH)" not in logs:
        raise RuntimeError("Cloudflare DoH was not ready")
    if "FTL user: pihole" not in logs:
        raise RuntimeError("expected a non-root Pi-hole resolver")
    return "non-root FTL, login page, TCP/UDP A records, Pi-hole forwarding and Cloudflare DoH"


# Discover the UDP return address from an incoming datagram. No guest is
# allowed to initiate arbitrary outbound UDP, including the test client.
CLIENT = r"""
set -o pipefail
nc -nvul -W 1 -w 12 51821 >/dev/null 2>/tmp/endpoint
endpoint=$(awk '/Connection received on/ { print $4 ":" $5 }' /tmp/endpoint)
test -n "$endpoint"
ip link add dev testwg type wireguard
wg-quick strip /client/peer1/peer1.conf |
  sed "s/^Endpoint.*/Endpoint = $endpoint/" | wg setconf testwg /dev/stdin
wg set testwg listen-port 51821
ip addr add 10.13.13.2/24 dev testwg
ip link set testwg up
ping -q -I testwg -c 3 -W 3 10.13.13.1
"""


def wireguard(trial):
    trial.execute(
        "wireguard",
        """
        test "$(cat /proc/sys/net/ipv4/conf/all/src_valid_mark)" = 1
        for i in $(seq 1 30); do
            if test -e /run/activeconfs && test "$(wg show wg0 listen-port)" = 51820; then
                exit 0
            fi
            sleep 1
        done
        exit 1
    """,
        timeout=35,
    )
    # The image must initialize its volume before a read-only peer can use it.
    trial.compose("up", "--wait", "--no-build", "--wait-timeout", "30", "client")
    with socket.socket(type=socket.SOCK_DGRAM) as relay:
        relay.bind(("127.0.0.1", 0))
        server = ("127.0.0.1", trial.port("wireguard", "51820/udp"))
        client = ("127.0.0.1", trial.port("client", "51821/udp"))
        seen = set()
        with ThreadPoolExecutor(max_workers=1) as pool:
            ping = pool.submit(trial.execute, "client", CLIENT, timeout=30)
            while not ping.done():
                if not seen:
                    relay.sendto(b"endpoint", client)
                if select.select([relay], [], [], 0.2)[0]:
                    packet, source = relay.recvfrom(2048)
                    if source in (client, server):
                        relay.sendto(packet, client if source == server else server)
                        seen.add(source)
            if " 0% packet loss" not in ping.result() or len(seen) != 2:
                raise RuntimeError("published WireGuard tunnel lost packets")
    trial.execute(
        "wireguard",
        """
        wg show wg0 latest-handshakes | awk 'NR == 1 && $2 > 0 { ok=1 } END { exit !ok }'
        wg show wg0 transfer | awk 'NR == 1 && $2 > 0 && $3 > 0 { ok=1 } END { exit !ok }'
    """,
    )
    return "WireGuard handshake and 3 ICMP round trips via both UDP publications"


def exercise(trial):
    services = ["wireguard"] if trial.name == "wireguard" else []
    trial.compose("up", "--wait", "--no-build", "--wait-timeout", "90", *services)
    before = trial.running()
    if len(before) != (1 if services else 2):
        raise RuntimeError("unexpected service count at startup")
    check = wireguard(trial) if services else pihole(trial)
    after = trial.running()
    if not before <= after or len(after) != 2:
        raise RuntimeError("service membership changed during acceptance")
    return check


def network_trial(binary, root, file):
    return Trial(
        binary,
        root,
        file,
        default_memory_mib=1024,
        publish_udp=True,
        guest_caps=CAPS[file.parent.name],
    )


def deploy(binary, root, name):
    original = root / "samples" / name / "compose.yaml"
    trial = network_trial(binary, root, original)
    result = trial.result
    result.update(
        profile="adapted",
        revision=REVISION,
        guest_caps=CAPS[name],
        startup="server-first" if name == "wireguard" else "compose-up",
        network="loopback-netns" if name == "wireguard" else "loopback-bind-public-egress",
        default_memory_mib=trial.default_memory_mib,
        binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
    )
    started = time.monotonic()
    try:
        model = json.loads(trial.compose("config", "--format", "json", capture=True))
        adapt(name, model)
        trial.file = original.with_name("adapted.json")
        trial.file.write_text(json.dumps(model))
        trial.compose("config", "--check-runtime", "-q")
        check_inputs(
            original.parent, json.loads(trial.compose("config", "--format", "json", capture=True))
        )
        result["adapted_sha256"] = hashlib.sha256(trial.file.read_bytes()).hexdigest()
        trial.compose("pull", timeout=900)
        result["images"] = catalog(root)
        result["cleanup"] = "fail"
        try:
            if name == "wireguard":
                check = subprocess.check_output(
                    [
                        "unshare",
                        "--user",
                        "--map-current-user",
                        "--net",
                        "--keep-caps",
                        "--",
                        sys.executable,
                        "-EsS",
                        Path(__file__).resolve(),
                        "--worker",
                        os.readlink("/proc/self/ns/net"),
                        binary,
                        root,
                    ],
                    text=True,
                    env=environment(root),
                    timeout=270,
                ).strip()
                if not check or "\n" in check:
                    raise RuntimeError("missing or invalid WireGuard probe result")
                result["check"] = check
            else:
                result["check"] = exercise(trial)
        finally:
            trial.compose("down", "-v", "-t", "5", timeout=120)
            if not cleaned(root):
                raise RuntimeError("residual deployment resources")
            result["cleanup"] = "pass"
        result["outcome"] = "pass"
    except Exception as error:
        result.update(outcome="fail", error=type(error).__name__)
        raise
    finally:
        result["elapsed_seconds"] = round(time.monotonic() - started, 2)
        (root / "network-report.json").write_text(json.dumps(result, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--case", required=True, choices=CAPS)
    args = parser.parse_args()
    work = HERE / ".work"
    work.mkdir(mode=0o700, exist_ok=True)
    root = Path(tempfile.mkdtemp(dir=work, prefix="network-"))
    for subdir in ("home", "logs"):
        (root / subdir).mkdir(mode=0o700)
    print("Report:", root / "network-report.json", flush=True)
    unpack(args.archive, root / "samples")
    deploy(args.binary.resolve(strict=True), root, args.case)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--worker"]:
        previous, executable, directory = sys.argv[2:]
        if previous == os.readlink("/proc/self/ns/net") or socket.if_nameindex() != [(1, "lo")]:
            raise RuntimeError("expected a private loopback-only network namespace")
        subprocess.run(["ip", "link", "set", "lo", "up"], check=True, timeout=5)
        path = Path(directory)
        print(
            exercise(network_trial(Path(executable), path, path / "samples/wireguard/adapted.json"))
        )
    else:
        main()
