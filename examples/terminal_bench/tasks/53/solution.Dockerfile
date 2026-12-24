RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    ca-certificates python3-venv && rm -rf /var/lib/apt/lists/* && \
    python3 -m venv /opt/check && \
    /opt/check/bin/pip install --no-cache-dir --only-binary=:all: \
        pytest==8.4.1 pillow==11.2.1 numpy==2.3.1
