RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends sqlite3 file bsdextrautils && rm -rf /var/lib/apt/lists/*
RUN printf '%s\n' 'Acquire::Retries "0";' 'Acquire::http::Timeout "2";' > /etc/apt/apt.conf.d/99-replay-offline
ENV RES_OPTIONS="attempts:1 timeout:1"
