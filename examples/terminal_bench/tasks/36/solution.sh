#!/usr/bin/env bash
set -euo pipefail
cd /app
export HF_HUB_OFFLINE=1 OMP_NUM_THREADS=1 TOKENIZERS_PARALLELISM=false
cat > app.py <<'PY'
import torch
from flask import Flask, request
from transformers import AutoModelForSequenceClassification, AutoTokenizer

app = Flask(__name__)
path = "/app/model_cache/sentiment_model"
tokenizer = AutoTokenizer.from_pretrained(path)
model = AutoModelForSequenceClassification.from_pretrained(path, use_safetensors=True).eval()


@app.post("/sentiment")
def sentiment():
    body = request.get_json(silent=True)
    text = body.get("text") if isinstance(body, dict) else None
    if not isinstance(text, str) or not text.strip():
        return {"error": "Expected a non-empty text string"}, 400
    tokens = tokenizer(text, truncation=True, max_length=512, return_tensors="pt")
    with torch.inference_mode():
        probabilities = model(**tokens).logits[0].softmax(dim=0).tolist()
    confidence = {model.config.id2label[i].lower(): p for i, p in enumerate(probabilities)}
    return {"sentiment": max(confidence, key=confidence.get), "confidence": confidence}


if __name__ == "__main__":
    app.run(host="0.0.0.0", port=5000)
PY
python3 app.py >/tmp/sentiment.log 2>&1 &
server=$!
trap 'kill "$server" 2>/dev/null || true' EXIT
python3 - <<'PY'
import json
import time
from pathlib import Path

import requests

url = "http://127.0.0.1:5000/sentiment"
deadline = time.monotonic() + 120
while True:
    try:
        requests.get(url, timeout=5)
        break
    except requests.ConnectionError:
        if time.monotonic() >= deadline:
            raise RuntimeError(Path("/tmp/sentiment.log").read_text())
        time.sleep(0.5)

predictions = {}
for text in ["A wonderful evening!", "I regret buying this."]:
    response = requests.post(url, json={"text": text}, timeout=30)
    response.raise_for_status()
    predictions[text] = response.json()
Path("predictions.json").write_text(json.dumps(predictions, indent=2, allow_nan=False) + "\n")
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
