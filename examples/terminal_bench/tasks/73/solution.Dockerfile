RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    python3-venv ca-certificates && rm -rf /var/lib/apt/lists/* && \
    python3 -m venv /opt/pipeline && \
    /opt/pipeline/bin/pip install --no-cache-dir --only-binary=:all: \
        pytest==8.4.1 numpy==2.2.6 transformers==4.55.0 && \
    /opt/pipeline/bin/pip install --no-cache-dir --only-binary=:all: \
        --index-url https://download.pytorch.org/whl/cpu torch==2.7.0+cpu
