RUN python3 -c 'from huggingface_hub import snapshot_download; snapshot_download("BAAI/bge-small-zh-v1.5", revision="7999e1d3359715c523056ef9478215996d62a620", allow_patterns=["*.json", "vocab.txt", "model.safetensors"], token=False)'
ENV HF_HUB_OFFLINE=1 TRANSFORMERS_OFFLINE=1 PIP_NO_INDEX=1 OMP_NUM_THREADS=1
