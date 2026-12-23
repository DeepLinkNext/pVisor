RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    python3-numpy python3-pandas python3-scipy python3-networkx && rm -rf /var/lib/apt/lists/*
