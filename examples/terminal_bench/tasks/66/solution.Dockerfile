RUN python3 -m pip install --no-cache-dir --only-binary=:all: \
    pytest==8.4.1 datasets==3.6.0 tqdm==4.67.1 pytest-json-ctrf==0.3.5 \
    huggingface-hub==0.34.4

# Mirror the exact data_files path so load_dataset can open the held-out shard offline.
RUN set -eu; \
    base=https://huggingface.co/datasets/allenai/c4/resolve/1588ec454efa1a09f29cd18ddd04fe05fc8653a2; \
    shard=en/c4-train.00009-of-01024.json.gz; \
    mkdir -p /app/allenai/c4/en; \
    cd /app/allenai/c4; \
    for attempt in 1 2 3; do \
        python3 -c 'import socket, sys, urllib.request; socket.setdefaulttimeout(60); urllib.request.urlretrieve(*sys.argv[1:])' "$base/$shard" "$shard" && \
        echo "807a548efbb10153c9eff0df5733a97a1b51ab1743242530de1b02a8ea17ace7  $shard" | sha256sum -c - && exit 0; \
    done; exit 1
