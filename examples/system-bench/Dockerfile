# ubuntu:latest, linux/amd64 (26.04)
FROM docker.io/library/ubuntu@sha256:59ece4bf6b7ecc5850550e13c2703fd252715fa4b0108bddb402651f68274c4c
RUN apt-get -o Acquire::Retries=3 update -o APT::Update::Error-Mode=any && \
    DEBIAN_FRONTEND=noninteractive apt-get -o Acquire::Retries=3 install -y --no-install-recommends \
    build-essential cmake pkg-config python3 tcl-dev unzip xz-utils zlib1g-dev perl && \
    rm -rf /var/lib/apt/lists/*
RUN apt-get -o Acquire::Retries=3 update -o APT::Update::Error-Mode=any && \
    DEBIAN_FRONTEND=noninteractive apt-get -o Acquire::Retries=3 install -y --no-install-recommends \
    golang-go rustc openjdk-21-jdk-headless nodejs esbuild && \
    rm -rf /var/lib/apt/lists/*
