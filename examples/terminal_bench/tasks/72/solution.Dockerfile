RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    build-essential tcl python3-pytest && rm -rf /var/lib/apt/lists/*
