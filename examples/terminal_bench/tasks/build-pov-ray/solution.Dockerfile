RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    gcc libc6-dev python3-pytest python3-skimage && rm -rf /var/lib/apt/lists/*
RUN set -eu; cd /opt; \
    base=https://www.povray.org/ftp/pub/povray/Old-Versions/Official-2.2; \
    curl -fsSL --retry 2 "$base/POVSRC.TAR.Z" -o POVSRC.TAR.Z; \
    curl -fsSL --retry 2 "$base/POVDOC.TAR.Z" -o POVDOC.TAR.Z; \
    echo '4d8a7073fadaca82827f1354428393cd13e4d3f71a5a3149fd7d6fffd77293d4  POVSRC.TAR.Z' | sha256sum -c -; \
    echo 'e70e44d1fe8835c4dff7c7a55bd6629b15e6a15b2ab7f2f49ee9e2dc016cc470  POVDOC.TAR.Z' | sha256sum -c -
