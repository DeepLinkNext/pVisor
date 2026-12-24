RUN set -eu; packages=""; \
    for tool in tmux python3 script; do \
        if ! command -v "$tool" >/dev/null; then \
            case "$tool" in script) tool=util-linux ;; esac; \
            packages="$packages $tool"; \
        fi; \
    done; \
    if [ -n "$packages" ]; then \
        apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends $packages && rm -rf /var/lib/apt/lists/*; \
    fi
