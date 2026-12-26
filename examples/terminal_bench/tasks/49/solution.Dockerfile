RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    python3-pytest python3-requests && rm -rf /var/lib/apt/lists/*
