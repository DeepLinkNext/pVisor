RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    python3-venv && rm -rf /var/lib/apt/lists/* && \
    python3 -m venv /opt/query && /opt/query/bin/pip install --no-cache-dir pytest==8.4.1 rdflib==7.1.4
