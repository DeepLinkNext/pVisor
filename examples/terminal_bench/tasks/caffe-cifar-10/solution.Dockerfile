RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    ca-certificates curl git build-essential libprotobuf-dev protobuf-compiler \
    libgoogle-glog-dev libgflags-dev libboost-system-dev libboost-filesystem-dev \
    libboost-thread-dev libopenblas-dev libhdf5-dev liblmdb-dev python3-pytest && \
    apt-get check && rm -rf /var/lib/apt/lists/*
RUN git clone --depth 1 --branch 1.0 https://github.com/BVLC/caffe.git /app/caffe && \
    test "$(git -C /app/caffe rev-parse HEAD)" = eeebdab16155d34ff8f5f42137da7df4d1c7eab0
RUN curl -fsSL --retry 3 https://cave.cs.toronto.edu/kriz/cifar-10-binary.tar.gz -o /tmp/cifar.tar.gz && \
    echo 'c4a38c50a1bc5f3a1c5537f2155ab9d68f9f25eb1ed8d9ddda3db29a59bca1dd  /tmp/cifar.tar.gz' | sha256sum -c - && \
    tar -xzf /tmp/cifar.tar.gz -C /app/caffe/data/cifar10 --strip-components=1 && \
    rm /tmp/cifar.tar.gz
