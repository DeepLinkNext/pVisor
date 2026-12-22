RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    clang g++ python3-dev python3-venv && rm -rf /var/lib/apt/lists/* && \
    python3 -m venv /opt/stan && /opt/stan/bin/pip install --no-cache-dir \
    pystan==3.10.0 httpstan==4.13.0 numpy==1.26.4 setuptools==75.8.0 \
    marshmallow==3.26.1 pytest==8.4.1
