RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    libarchive-tools python3-pexpect && rm -rf /var/lib/apt/lists/* \
    && bsdtar -xOf /app/alpine.iso boot/vmlinuz-lts > /app/vmlinuz-lts \
    && bsdtar -xOf /app/alpine.iso boot/initramfs-lts > /app/initramfs-lts \
    && test -s /app/vmlinuz-lts && test -s /app/initramfs-lts
