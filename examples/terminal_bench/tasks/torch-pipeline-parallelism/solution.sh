#!/usr/bin/env bash
set -euo pipefail
cd /app
export OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 GLOO_SOCKET_IFNAME=lo HF_HUB_OFFLINE=1

# The verifier starts TCPStore on localhost. Some guest images have an empty hosts file.
/opt/pipeline/bin/python -I -S - <<'PY'
import ipaddress
import socket


def resolve():
    return socket.getaddrinfo("localhost", 12355, type=socket.SOCK_STREAM)


try:
    addresses = resolve()
except socket.gaierror:
    with open("/etc/hosts", "r+b") as hosts:
        if hosts.read(1):
            raise
        hosts.write(b"127.0.0.1 localhost\n")
    addresses = resolve()

if not addresses or not all(ipaddress.ip_address(addr[0]).is_loopback for *_, addr in addresses):
    raise RuntimeError("localhost must resolve only to loopback addresses")
PY

cat > pipeline_parallel.py <<'PY'
import torch
import torch.distributed as dist
import torch.nn.functional as F
from transformers.masking_utils import create_causal_mask


def train_step_pipeline_afab(model, inputs, targets, device, dtype):
    rank = dist.get_rank()
    size = dist.get_world_size()
    last = rank == size - 1
    decoder = model.model
    depth = len(decoder.layers)
    layers = decoder.layers[depth * rank // size : depth * (rank + 1) // size]
    layers.to(device=device, dtype=dtype)
    decoder.rotary_emb.to(device=device)
    if rank == 0:
        decoder.embed_tokens.to(device=device, dtype=dtype)
    if last:
        decoder.norm.to(device=device, dtype=dtype)
        model.lm_head.to(device=device, dtype=dtype)

    pending = []
    for tokens, labels in zip(inputs, targets, strict=True):
        if rank == 0:
            stage_input = decoder.embed_tokens(tokens.to(device=device, dtype=torch.long))
        else:
            stage_input = torch.empty(
                (*tokens.shape, model.config.hidden_size), device=device, dtype=dtype
            )
            dist.recv(stage_input, src=rank - 1)
            stage_input.requires_grad_()

        positions = torch.arange(tokens.size(1), device=device)
        position_ids = positions.unsqueeze(0)
        mask = create_causal_mask(model.config, stage_input, None, positions, None, position_ids)
        rotary = decoder.rotary_emb(stage_input, position_ids)
        hidden = stage_input
        for layer in layers:
            hidden = layer(
                hidden,
                attention_mask=mask,
                position_ids=position_ids,
                cache_position=positions,
                position_embeddings=rotary,
                use_cache=False,
            )
            if isinstance(hidden, tuple):
                hidden = hidden[0]

        if last:
            logits = model.lm_head(decoder.norm(hidden))
            output = F.cross_entropy(
                logits.flatten(0, 1),
                labels.to(device=device, dtype=torch.long).flatten(),
                ignore_index=-100,
            ) / len(inputs)
        else:
            output = hidden
            dist.send(output.detach().contiguous(), dst=rank + 1)
        pending.append((stage_input, output))

    # Each received activation starts a local graph; send its gradient back in FIFO order.
    for stage_input, output in pending:
        if last:
            output.backward()
        else:
            gradient = torch.empty_like(output, memory_format=torch.contiguous_format)
            dist.recv(gradient, src=rank + 1)
            output.backward(gradient)
        if rank:
            dist.send(stage_input.grad.contiguous(), dst=rank - 1)
PY

exec /opt/pipeline/bin/python -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
