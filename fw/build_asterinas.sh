#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 4 ]]; then
    echo "Usage: $0 <aarch64|x86_64> <asterinas checkout> <linux_vdso checkout> <busybox ELF>" >&2
    exit 2
fi

arch=$1
asterinas=$2
vdso=$3
shell=$(realpath "$4")
case "$arch" in
    aarch64)
        shell_hash=4153c38e5fae82970d47f082bd2de92cc52339220a601290b415de70e3990db0
        boot_args=(--scheme aarch64)
        image=asterinas-osdk-bin.elf.qemu_bin
        ;;
    x86_64)
        shell_hash=a8f8e4d190ee9a769d8e9487c3fd4b7031c7f3c3163bd20ab8a86d309c0a28eb
        boot_args=(--boot-method vmm-direct --features pvh_boot)
        image=asterinas-osdk-bin.elf
        ;;
    *)
        echo "Unsupported Asterinas architecture: $arch" >&2
        exit 2
        ;;
esac
printf '%s  %s\n' "$shell_hash" "$shell" | sha256sum --check

fw_dir=$(cd -- "$(dirname -- "$0")" && pwd)
build=$(mktemp -d)
packed=
trap 'rm -rf -- "$build"; rm -f -- "$packed"' EXIT
mkdir "$build/source" "$build/vdso" "$build/bin"
git -C "$asterinas" archive c4b7ed575b7b32773475b194d2ad41fb6d03765b | tar -x -C "$build/source"
git -C "$vdso" show "8af571775a3d3a1df3e84fc9709b9d6b160c771a:vdso_$arch.so" \
    > "$build/vdso/vdso_$arch.so"
cd "$build/source"
git apply "$fw_dir/asterinas-arm64.patch" "$fw_dir/asterinas-minimal.patch"

export RUSTUP_TOOLCHAIN=nightly-2026-07-21
export CARGO_TARGET_DIR="$build/target" CARGO_PROFILE_RELEASE_DEBUG=0
export OSDK_TARGET_ARCH="$arch" ENABLE_KVM=0
export VDSO_LIBRARY_DIR="$build/vdso" PVISOR_ASTERINAS_SHELL="$shell"
export PATH="$build/bin:$PATH"
host=$(rustc -vV | sed -n 's/^host: //p')
llvm_bin="$(rustc --print sysroot)/lib/rustlib/$host/bin"
ln -s "$llvm_bin/llvm-objcopy" "$build/bin/rust-objcopy"
ln -s "$llvm_bin/llvm-strip" "$build/bin/rust-strip"
OSDK_LOCAL_DEV=1 cargo install --locked --path osdk --root "$build"
cd kernel
cargo osdk build "${boot_args[@]}" --release --no-default-features
packed=$(mktemp "$fw_dir/.asterinas-$arch.XXXXXX")
gzip -n -9 -c "$CARGO_TARGET_DIR/osdk/asterinas/$image" > "$packed"
gzip -t "$packed"
chmod 0644 "$packed"
mv -- "$packed" "$fw_dir/asterinas-$arch.gz"
