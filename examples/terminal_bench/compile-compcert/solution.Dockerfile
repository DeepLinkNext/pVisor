RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    ca-certificates curl gcc binutils libc6-dev libncurses-dev make python3-pytest \
    && rm -rf /var/lib/apt/lists/*

# Noble ships Coq 8.18; upstream supports at most 8.16.1. Scope Bookworm to this toolchain.
RUN set -eu; cd /tmp; \
    curl -fsSL --retry 3 https://ftp-master.debian.org/keys/archive-key-12.asc -o bookworm.asc; \
    echo 'c2a9a16fde95e037bafd0fa6b7e31f41b4ff1e85851de5558f19a2a2f0e955e2  bookworm.asc' | sha256sum -c -; \
    echo 'deb [signed-by=/tmp/bookworm.asc] https://deb.debian.org/debian bookworm main' > bookworm.list; \
    set -- -o Dir::Etc::sourcelist=/tmp/bookworm.list -o Dir::Etc::sourceparts=- -o Acquire::Retries=3; \
    apt-get "$@" update; \
    DEBIAN_FRONTEND=noninteractive apt-get "$@" install -y --no-install-recommends \
        coq=8.16.1+dfsg-1+b2 ocaml=4.13.1-4 ocaml-findlib=1.9.6-1+b1 \
        menhir=20220210+ds-2 libmenhir-ocaml-dev=20220210+ds-2 \
        libcoq-flocq=4.1.0-3+b1 libcoq-menhirlib=20220210+ds-4+b1; \
    coqc -v; ocamlopt -version; menhir --version; ocamlfind query menhirLib; \
    rm -rf bookworm.asc bookworm.list /var/lib/apt/lists/*

# INRIA Non-Commercial License: evaluation only here; commercial use requires an AbsInt agreement.
RUN set -eu; cd /opt; \
    curl -fsSL --retry 3 https://codeload.github.com/AbsInt/CompCert/tar.gz/refs/tags/v3.13.1 -o CompCert.tar.gz; \
    echo 'c4314b358962240bf3e014b0caf3f7ef620a1b9a1af6abbc639a7181c3895b20  CompCert.tar.gz' > CompCert.sha256; \
    sha256sum -c CompCert.sha256
