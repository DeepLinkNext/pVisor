# The official fixture reinstalls TeX with networking disabled.
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends python3-pytest && \
    cd /var/cache/apt/archives && apt-get download texlive-latex-base
