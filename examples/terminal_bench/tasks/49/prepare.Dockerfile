RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    nginx iproute2 procps net-tools ed apache2-utils && rm -rf /var/lib/apt/lists/*
