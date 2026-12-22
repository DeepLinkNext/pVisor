RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    r-base-core python3-numpy python3-pytest && rm -rf /var/lib/apt/lists/*
