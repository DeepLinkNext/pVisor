#!/usr/bin/env bash
set -euo pipefail
cd /app
cat > kv-store.proto <<'PROTO'
syntax = "proto3";

service KVStore {
  rpc GetVal(GetValRequest) returns (GetValResponse);
  rpc SetVal(SetValRequest) returns (SetValResponse);
}

message GetValRequest { string key = 1; }
message GetValResponse { int32 val = 1; }
message SetValRequest {
  string key = 1;
  int32 value = 2;
}
message SetValResponse { int32 val = 1; }
PROTO
python3 -m grpc_tools.protoc -I. --python_out=. --grpc_python_out=. kv-store.proto
cat > server.py <<'PY'
from concurrent.futures import ThreadPoolExecutor

import grpc
import kv_store_pb2 as messages
import kv_store_pb2_grpc as rpc


class Server(rpc.KVStoreServicer):
    def __init__(self):
        self.values = {}

    def GetVal(self, request, context):
        return messages.GetValResponse(val=self.values.get(request.key, 0))

    def SetVal(self, request, context):
        self.values[request.key] = request.value
        return messages.SetValResponse(val=request.value)


if __name__ == "__main__":
    server = grpc.server(ThreadPoolExecutor(max_workers=4))
    rpc.add_KVStoreServicer_to_server(Server(), server)
    server.add_insecure_port("127.0.0.1:5328")
    server.start()
    server.wait_for_termination()
PY
python3 server.py &
server=$!
trap 'kill "$server" 2>/dev/null || true' EXIT
python3 - <<'PY'
import grpc

with grpc.insecure_channel("127.0.0.1:5328") as channel:
    grpc.channel_ready_future(channel).result(timeout=30)
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
