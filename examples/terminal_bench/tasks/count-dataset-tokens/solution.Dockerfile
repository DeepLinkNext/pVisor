RUN python3 -m pip install --no-cache-dir --only-binary=:all: \
    numpy==2.2.6 pyarrow==20.0.0 tokenizers==0.21.4 pytest==8.4.2

RUN set -eu; \
    cd /app; \
    fetch() { \
        python3 -I -c 'import socket, sys, urllib.request; socket.setdefaulttimeout(60); urllib.request.urlretrieve(*sys.argv[1:])' "$1" "$2"; \
        echo "$3  $2" | sha256sum -c -; \
    }; \
    fetch https://huggingface.co/datasets/ryanmarten/OpenThoughts-1k-sample/resolve/a82400884621626d41bef89b7604f8054e7e00e0/metadata/train-00000-of-00001.parquet \
        metadata.parquet 235faa2830b56e8e8bc863c72cdefe1cc2a6a402129ec9a623360f95a7215323; \
    fetch https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct/resolve/989aa7980e4cf806f80c7fef2b1adb7bc71aa306/tokenizer.json \
        tokenizer.json c0382117ea329cdf097041132f6d735924b697924d6f6fc3945713e96ce87539
