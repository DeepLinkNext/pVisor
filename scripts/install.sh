#!/bin/sh
set -eu

fail() {
    printf 'pVisor installer: %s\n' "$*" >&2
    exit 1
}

download() {
    curl -q --proto '=https' --proto-redir '=https' -fsSL \
        --connect-timeout 15 --max-time 180 --output "$2" "$1" ||
        fail "could not download $1"
}

cleanup() {
    if [ "${legacy_lock_owned:-}" = yes ]; then
        rmdir "$install_dir/.install-lock" || exit 1
    fi
    rm -rf "$work"
}

lock_installation() {
    # The shell and its publication children share the directory descriptor.
    # The kernel releases the lock even if the installer is killed.
    exec 9<"$install_dir"
    if command -v flock >/dev/null 2>&1; then
        flock -n 9 || fail "could not lock $install_dir; check for an active installer"
    elif command -v perl >/dev/null 2>&1; then
        # macOS ships Perl but not the util-linux flock command.
        perl -MFcntl=:flock -e 'open my $dir, "<&=9" or die $!; flock($dir, LOCK_EX | LOCK_NB) or die $!' ||
            fail "could not lock $install_dir; check for an active installer"
    else
        fail "flock or Perl is required to lock the installation directory"
    fi
    if ! mkdir "$install_dir/.install-lock"; then
        fail "legacy .install-lock in $install_dir; after confirming no older installer is running, run rmdir .install-lock in that directory and retry"
    fi
    legacy_lock_owned=yes
}

main() {
    legacy_lock_owned=no
    version=
    install_dir=
    channel=stable
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --nightly)
                channel=nightly
                shift ;;
            --version)
                [ "$#" -ge 2 ] && [ -n "$2" ] || fail "--version needs a value"
                version=${2#v}
                printf '%s\n' "$version" |
                    awk 'NR == 1 && /^[0-9]+\.[0-9]+\.[0-9]+((a|b|rc)[1-9][0-9]*)?$/ { valid = 1 } END { exit !(NR == 1 && valid) }' ||
                    fail "expected a version such as 0.5.0a1 or 0.4.0"
                shift 2 ;;
            --install-dir)
                [ "$#" -ge 2 ] && [ -n "$2" ] || fail "--install-dir needs a value"
                install_dir=$2
                shift 2 ;;
            -h|--help)
                printf '%s\n' 'Usage: sh install.sh [--nightly | --version VERSION] [--install-dir /absolute/path]' \
                    'Requires curl, tar, sha256sum or shasum, and flock or Perl.' \
                    'Stable (default): $HOME/.local/share/pvisor/cli.' \
                    'Nightly: $HOME/.local/share/pvisor/cli-nightly.'
                return ;;
            *) fail "unknown argument: $1" ;;
        esac
    done

    tag=
    slot=cli
    if [ "$channel" = nightly ]; then
        [ -z "$version" ] || fail "--nightly and --version cannot be combined"
        tag=nightly
        slot=cli-nightly
    elif [ -n "$version" ]; then
        tag=v$version
    fi

    host=$(uname -sm)
    case "$host" in
        'Linux x86_64') platform=linux-x86_64; replace_link=-fT ;;
        'Darwin arm64') platform=macos-arm64; replace_link=-fh ;;
        *) fail "no published native package for $host" ;;
    esac
    command -v curl >/dev/null 2>&1 || fail "curl is required"
    command -v tar >/dev/null 2>&1 || fail "tar is required"
    if command -v sha256sum >/dev/null 2>&1; then
        set -- sha256sum
    elif command -v shasum >/dev/null 2>&1; then
        set -- shasum -a 256
    else
        fail "sha256sum or shasum is required"
    fi

    install_dir=${install_dir:-"${HOME:?HOME is not set}/.local/share/pvisor/$slot"}
    case "$install_dir" in /*) ;; *) fail "--install-dir must be absolute" ;; esac
    umask 077
    mkdir -p "$install_dir"
    work=$(mktemp -d "$install_dir/.stage.XXXXXXXX")
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM

    releases=https://github.com/DeepLinkNext/pVisor/releases
    release_path=${tag:+download/$tag}
    index="$releases/${release_path:-latest/download}/SHA256SUMS"
    download "$index" "$work/SHA256SUMS"
    record=$(awk -v platform="$platform" -v wanted="$version" -v channel="$channel" '
        function valid_version(v) {
            if (channel == "nightly") return v ~ /^[0-9]+\.[0-9]+\.[0-9]+((a|b|rc)[1-9][0-9]*)?\+g[0-9]+\.[0-9a-f]+$/
            return v ~ /^[0-9]+\.[0-9]+\.[0-9]+((a|b|rc)[1-9][0-9]*)?$/
        }
        {
            name = $2
            sub(/^\*/, "", name)
            candidate = name
            if (!sub(/^pvisor-/, "", candidate)) next
            sub(/-.*/, "", candidate)
            if (!valid_version(candidate) ||
                name != "pvisor-" candidate "-" platform ".tar.gz" ||
                (wanted != "" && candidate != wanted)) next
            count++
            valid = NF == 2 && length($1) == 64 && $1 ~ /^[0-9a-fA-F]+$/
            record = candidate " " name " " tolower($1)
        }
        END {
            if (count != 1 || !valid) exit 1
            print record
        }' "$work/SHA256SUMS") || fail "expected one valid $platform archive checksum in $index"
    IFS=' ' read -r version asset expected <<EOF
$record
EOF
    download "$releases/download/${tag:-v$version}/$asset" "$work/$asset"
    actual=$("$@" < "$work/$asset") || fail "could not hash $asset"
    [ "${actual%% *}" = "$expected" ] || fail "checksum mismatch for $asset"

    tar -tzf "$work/$asset" > "$work/members" || fail "cannot list $asset"
    binaries='pvisor pvisor-replay'
    files='LICENSE NOTICE bin/libkrunfw.SOURCE'
    if grep -qxF product-binaries.txt "$work/members"; then
        # The version alone does not identify the archive's binary inventory.
        tar -xOzf "$work/$asset" product-binaries.txt > "$work/inventory" ||
            fail "cannot read binary inventory"
        # Earlier archives with inventories shipped only the replay companion.
        if grep -qxF 'cli pvisor-agent' "$work/inventory"; then
            binaries='pvisor pvisor-agent pvisor-replay'
        fi
        printf 'cli %s\n' $binaries > "$work/expected-inventory"
        cmp -s "$work/inventory" "$work/expected-inventory" ||
            fail "unsupported binary inventory in $asset"
        files="$files product-binaries.txt"
    else
        case "$version" in
            0.3.0|0.3.1) binaries="$binaries pvisor-daemon pvisor-tui" ;;
            0.3.2|0.4.0) binaries="$binaries pvisor-daemon" ;;
            *+g*)
                if grep -qxF bin/pvisor-daemon "$work/members"; then
                    binaries="$binaries pvisor-daemon"
                fi ;;
        esac
    fi
    for binary in $binaries; do files="$files bin/$binary"; done
    for file in $files; do printf '%s\n' "$file"; done | LC_ALL=C sort > "$work/expected"
    LC_ALL=C sort "$work/members" > "$work/actual"
    cmp -s "$work/expected" "$work/actual" ||
        fail "archive is missing a required file or contains unexpected entries"
    mkdir -p "$work/payload/bin"
    for file in $files; do
        tar -xOzf "$work/$asset" "$file" > "$work/payload/$file" &&
            [ -s "$work/payload/$file" ] || fail "archive is missing a nonempty $file"
    done
    for binary in $binaries; do chmod 755 "$work/payload/bin/$binary"; done

    lock_installation
    [ -L "$install_dir/current" ] || [ ! -e "$install_dir/current" ] ||
        fail "refusing to replace $install_dir/current: it is not a symlink"
    [ ! -L "$install_dir/versions" ] || fail "refusing a symlinked versions directory"
    release="$install_dir/versions/$version"
    mkdir -p "$install_dir/versions"
    if [ -e "$release" ] || [ -L "$release" ]; then
        [ -d "$release" ] && [ ! -L "$release" ] && [ ! -L "$release/bin" ] ||
            fail "invalid installed release at $release"
        for file in $files; do
            [ -f "$release/$file" ] && [ ! -L "$release/$file" ] &&
                cmp -s "$work/payload/$file" "$release/$file" ||
                fail "installed $release differs from the verified archive; choose a new --install-dir"
        done
        for binary in $binaries; do
            [ -x "$release/bin/$binary" ] || fail "installed $release/bin/$binary is not executable"
        done
    else
        mv "$work/payload" "$release"
    fi

    # Switch the complete verified version together.
    ln -s "versions/$version" "$work/current"
    mv "$replace_link" "$work/current" "$install_dir/current"
    bin_dir="$install_dir/current/bin"
    printf 'Installed pVisor %s in %s\n' "$version" "$bin_dir"
    case ":$PATH:" in
        *":$bin_dir:"*) ;;
        *) printf 'Add to PATH: %s\n' "$bin_dir" ;;
    esac
}

# A piped script must receive the whole invocation before it can install.
{
    main "$@"
}
