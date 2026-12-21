RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    g++ ca-certificates && rm -rf /var/lib/apt/lists/*
RUN python3 -m pip install --no-cache-dir numpy==2.3.1 opencv-python-headless==4.11.0.86 pytest==8.4.1
RUN python3 -m pip install --no-cache-dir --index-url https://download.pytorch.org/whl/cpu \
    torch==2.7.1+cpu torchvision==0.22.1+cpu
RUN python3 -c "from torchvision.datasets import MNIST; MNIST('/app/data', train=False, download=True)"
