RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends sshpass sudo && rm -rf /var/lib/apt/lists/*
RUN if [ ! -s /etc/hosts ]; then printf '127.0.0.1\tlocalhost\n::1\tlocalhost\n' > /etc/hosts; fi
RUN printf '%s\n' 'Acquire::Retries "0";' 'Acquire::http::Timeout "2";' > /etc/apt/apt.conf.d/99-replay-offline
ENV RES_OPTIONS="attempts:1 timeout:1"
