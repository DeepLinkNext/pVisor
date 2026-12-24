#!/usr/bin/env bash
# Compatibility for existing local and curl-piped wheel installation commands.
set -euo pipefail
echo 'For nightly wheels use scripts/install-wheel-nightly.sh; for the native CLI use scripts/install.sh --nightly.' >&2
if [[ -n "${BASH_SOURCE[0]:-}" ]]; then
  exec bash "$(dirname "${BASH_SOURCE[0]}")/install-wheel-nightly.sh" "$@"
fi
script="$(mktemp)"
trap 'rm -f "$script"' EXIT
curl -q --proto '=https' --proto-redir '=https' -fsSL --max-time 60 \
  --output "$script" https://raw.githubusercontent.com/DeepLinkNext/pVisor/main/scripts/install-wheel-nightly.sh
bash "$script" "$@"
