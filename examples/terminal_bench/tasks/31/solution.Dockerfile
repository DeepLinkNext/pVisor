RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    poppler-utils tesseract-ocr tesseract-ocr-eng python3-pil python3-pandas python3-pytest \
    && rm -rf /var/lib/apt/lists/*
