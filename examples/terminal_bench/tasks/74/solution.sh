#!/usr/bin/env bash
set -euo pipefail
cd /app
export OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 GLOO_SOCKET_IFNAME=lo

# The verifier starts TCPStore on localhost. Some guest images have an empty hosts file.
/opt/tensor/bin/python -I -S - <<'PY'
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

cat > parallel_linear.py <<'PY'
import torch
import torch.distributed as dist
from torch import nn
from torch.nn.functional import linear


class _Replicate(torch.autograd.Function):
    @staticmethod
    def forward(ctx, x):
        return x

    @staticmethod
    def backward(ctx, grad):
        # Each output shard contributes to the same input gradient.
        total = grad.clone()
        dist.all_reduce(total)
        return total


class _Gather(torch.autograd.Function):
    @staticmethod
    def forward(ctx, local):
        ctx.size = dist.get_world_size()
        ctx.rank = dist.get_rank()
        parts = [torch.empty_like(local) for _ in range(ctx.size)]
        dist.all_gather(parts, local.contiguous())
        return torch.cat(parts, dim=-1)

    @staticmethod
    def backward(ctx, grad):
        return grad.chunk(ctx.size, dim=-1)[ctx.rank]


class _Sum(torch.autograd.Function):
    @staticmethod
    def forward(ctx, partial):
        total = partial.clone()
        dist.all_reduce(total)
        return total

    @staticmethod
    def backward(ctx, grad):
        # The loss is replicated, not summed across ranks.
        return grad


class _ParallelLinear(nn.Module):
    def __init__(self, in_features, out_features, bias, master_weight):
        super().__init__()
        size = dist.get_world_size()
        if master_weight.shape != (out_features, in_features):
            raise ValueError("expected a weight of shape (out_features, in_features)")
        if master_weight.size(self.axis) % size:
            raise ValueError("sharded dimension must be divisible by world size")
        shard = master_weight.detach().chunk(size, dim=self.axis)[dist.get_rank()]
        self.weight = nn.Parameter(shard.clone())
        self.bias = nn.Parameter(shard.new_zeros(shard.size(0))) if bias else None


class ColumnParallelLinear(_ParallelLinear):
    axis = 0

    def forward(self, x):
        local = linear(_Replicate.apply(x), self.weight, self.bias)
        return _Gather.apply(local)


class RowParallelLinear(_ParallelLinear):
    axis = 1

    def forward(self, scattered_input):
        total = _Sum.apply(linear(scattered_input, self.weight))
        return total if self.bias is None else total + self.bias
PY

exec /opt/tensor/bin/python -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
