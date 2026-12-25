#!/bin/bash
set -euo pipefail
cd /app
cat > start_alpine.sh <<'SH'
#!/bin/bash
exec qemu-system-x86_64 -accel tcg -m 768 -display none -monitor none -no-reboot \
    -nic none -serial telnet:127.0.0.1:6665,server \
    -kernel /app/vmlinuz-lts -initrd /app/initramfs-lts -cdrom /app/alpine.iso \
    -append 'console=ttyS0 modules=loop,squashfs,sd-mod,sr-mod quiet'
SH
cat > check_login.sh <<'SH'
#!/bin/bash
exec expect -f - <<'TCL'
set timeout 180
spawn telnet 127.0.0.1 6665
expect {
    "localhost login: " { exit 0 }
    timeout { exit 1 }
    eof { exit 1 }
}
TCL
SH
chmod +x start_alpine.sh check_login.sh
./start_alpine.sh > /tmp/qemu.log 2>&1 &
vm=$!
trap 'kill "$vm" 2>/dev/null || true; wait "$vm" || true' EXIT
for i in {1..50}; do
    kill -0 "$vm" || { cat /tmp/qemu.log >&2; exit 1; }
    grep -q 'waiting for connection' /tmp/qemu.log && break
    sleep 0.2
done
./check_login.sh > /tmp/login.log || { cat /tmp/login.log /tmp/qemu.log >&2; exit 1; }
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
tr -d '\r' < /tmp/data.txt | grep -Fx '6.6.4-1-lts' > /tmp/kernel-version.txt
