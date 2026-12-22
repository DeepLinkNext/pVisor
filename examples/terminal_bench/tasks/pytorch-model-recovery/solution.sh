#!/bin/bash
set -euo pipefail
cd /app
export OMP_NUM_THREADS=1 MKL_NUM_THREADS=1 PYTHONHASHSEED=0
cat > recover.py <<'PY'
import torch
from torch import nn


class PositionalEncoding(nn.Module):
    def __init__(self, pe):
        super().__init__()
        self.register_buffer("pe", torch.empty_like(pe))

    def forward(self, x):
        return x + self.pe[:, :x.size(1)]


class RecoveredModel(nn.Module):
    def __init__(self, state):
        super().__init__()
        width, features = state["embedding.weight"].shape
        hidden = state["transformer_encoder.layers.0.linear1.weight"].size(0)
        self.embedding = nn.Linear(features, width)
        self.pos_encoder = PositionalEncoding(state["pos_encoder.pe"])
        self.transformer_encoder = nn.TransformerEncoder(
            nn.TransformerEncoderLayer(width, 4, hidden, dropout=0.0), num_layers=3
        )
        self.transformer_decoder = nn.TransformerDecoder(
            nn.TransformerDecoderLayer(width, 4, hidden, dropout=0.0), num_layers=1
        )
        self.output_layer = nn.Linear(width, features)
        self.load_state_dict(state)

    def decode(self, src, tgt):
        memory = self.transformer_encoder(self.pos_encoder(self.embedding(src)))
        return self.transformer_decoder(self.pos_encoder(self.embedding(tgt)), memory)

    def forward(self, src, tgt):
        return self.output_layer(self.decode(src, tgt))


state = torch.load("weights.pt", map_location="cpu", weights_only=True)
dataset = torch.load("dataset.pt", map_location="cpu", weights_only=True)
src, tgt = dataset["src_sequences"], dataset["tgt_sequences"]
model = RecoveredModel(state).eval().requires_grad_(False)
layer = model.output_layer
features = model.decode(src, tgt).flatten(0, 1)
targets = tgt.flatten(0, 1)
before = nn.functional.mse_loss(layer(features), targets)

# Fit only the final projection, keeping its bias and all decoder features fixed.
fit = torch.linalg.lstsq(features.double(), (targets - layer.bias).double(), driver="gelsd")
layer.weight.copy_(fit.solution.T)
after = nn.functional.mse_loss(layer(features), targets)
print(f"MSE: {before.item()} -> {after.item()}")
if not after < before:
    raise RuntimeError("output-layer fit did not improve MSE")
torch.jit.script(model).save("model.pt")
PY
python3 -P -s recover.py
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
