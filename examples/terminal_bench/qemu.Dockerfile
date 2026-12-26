FROM docker.io/library/debian@sha256:70509c95d1857a3704c0a5d92ee2e0adac95f612a9386889d70760bfd7c1ebba
WORKDIR /app
# Omit the recommended GUI stack: gst-ptp-helper requires unsupported file capabilities.
RUN sed -i 's|deb.debian.org/debian-security|archive.debian.org/debian-security|g' /etc/apt/sources.list && \
    apt-get -o Acquire::Retries=3 update && \
    DEBIAN_FRONTEND=noninteractive apt-get -o Acquire::Retries=3 install -y --no-install-recommends \
    qemu-system-x86 qemu-utils wget ca-certificates openssh-client telnet netcat-traditional \
    expect tmux asciinema python3 util-linux procps iproute2 psmisc && rm -rf /var/lib/apt/lists/*
RUN wget -q https://dl-cdn.alpinelinux.org/alpine/v3.19/releases/x86_64/alpine-extended-3.19.0-x86_64.iso -O /app/alpine.iso && \
    echo '798e4805c5a4908ca231eae751ba5b2bef6cdbd3931f09b4da47fc35c329b741  /app/alpine.iso' | sha256sum -c - && \
    qemu-img create -f qcow2 /app/alpine-disk.qcow2 32G
