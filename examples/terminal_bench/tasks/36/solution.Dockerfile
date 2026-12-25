RUN python3 -m pip install --no-cache-dir pytest==8.4.1 requests==2.32.5
RUN python3 -c "from huggingface_hub import snapshot_download; snapshot_download( \
    'distilbert/distilbert-base-uncased-finetuned-sst-2-english', \
    revision='714eb0fa89d2f80546fda750413ed43d93601a13', \
    allow_patterns=['model.safetensors', 'config.json', 'vocab.txt', 'tokenizer_config.json'], \
    local_dir='/app/model_cache/sentiment_model')"
