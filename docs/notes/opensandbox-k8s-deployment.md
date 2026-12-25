# pVisor shim OpenSandbox 沙盒 K8s 部署

> 二进制部署（静态 musl，内嵌 guest 内核 6.12.109）+ 节点 execd payload。
> 本文适用于包含 CRI stats、VM runner cgroup 和 Pod netns egress 的 shim 版本。
> 步骤 1–3、5 在每个目标节点执行；步骤 4、6 在集群侧执行一次；步骤 7 在客户端执行。

## 1. 前置检查（每个目标节点）

| 项 | 要求 | 检查 |
| --- | --- | --- |
| 节点 OS | Linux x86_64，cgroup v2 | `uname -m` |
| KVM | `/dev/kvm` 可用 | `ls -l /dev/kvm` |
| containerd | ≥ 2.0（支持 `sandboxer = "shim"`），rootful | `containerd --version` |
| Kubernetes | ≥ 1.30；Cilium eBPF 已验证（KPR/native routing/TCX） | `kubectl version` |
| OpenSandbox | server 已部署并可创建沙盒（已验证 v0.2.2） | `kubectl -n opensandbox get deploy` |

## 2. 安装二进制（每个目标节点）

```bash
install -m755 containerd-shim-pvisor-v2 /usr/local/bin/
```

## 3. 配置 containerd（每个目标节点）

① 写 `/etc/containerd/conf.d/pvisor.toml`（注解直通 pod/container 两处都必须含 `opensandbox.io/*`，漏掉 egress 门控失效）：

```toml
[plugins."io.containerd.cri.v1.runtime".containerd.runtimes.pvisor]
  runtime_type = "io.containerd.pvisor.v2"
  sandboxer = "shim"
  pod_annotations = ["io.pvisor.*", "opensandbox.io/*"]
  container_annotations = ["io.pvisor.*", "opensandbox.io/*"]
```

② 提高 fd 上限并重启：

```bash
mkdir -p /etc/systemd/system/containerd.service.d
printf '[Service]\nLimitNOFILE=1048576\n' > /etc/systemd/system/containerd.service.d/limits.conf
systemctl daemon-reload && systemctl restart containerd
```

## 4. 创建 RuntimeClass（集群，一次）

```bash
kubectl apply -f - <<'EOF'
apiVersion: node.k8s.io/v1
kind: RuntimeClass
metadata:
  name: pvisor
handler: pvisor
EOF
```

`overhead.podFixed` 可选：不加不影响沙盒运行，只在需要把 VMM 固定开销计入
调度/eviction 记账时配置（例如 `cpu: 250m`、`memory: 256Mi`，大规格按实测调大）。

## 5. 节点 payload（每个目标节点）

① 提取 execd / bootstrap.sh（版本须与 server 配套，已验证 v1.1.0；两文件在镜像根目录）：

```bash
install -d /opt/pvisor/payloads /etc/pvisor-shim
REGISTRY="<your-registry>"
crictl pull "$REGISTRY/execd:v1.1.0"
mnt=$(mktemp -d)
ctr -n k8s.io image mount "$REGISTRY/execd:v1.1.0" "$mnt"
cp "$mnt"/execd "$mnt"/bootstrap.sh /opt/pvisor/payloads/ && chmod 755 /opt/pvisor/payloads/*
ctr -n k8s.io image unmount "$mnt"
```

② 写 `/etc/pvisor-shim/injection.json`（每次 Create 重读，改完即生效，无需重启）：

```json
{"share_dir": "/opt/pvisor/payloads", "payloads": {
  "opensandbox-execd":     {"source": "/opt/pvisor/payloads/execd",
    "target": "/opt/opensandbox/execd", "run": false, "bridge": 44772, "share": true},
  "opensandbox-bootstrap": {"source": "/opt/pvisor/payloads/bootstrap.sh",
    "target": "/opt/opensandbox/bootstrap.sh", "run": false, "share": true}
}}
```

③ 写 `/etc/pvisor-shim/config.json`（节点级默认，每次 Create 重读；文件缺省 = 全默认不启用）：

```json
{"vm": {"default_network": "public", "auto_expose": true}}
```

可选：节点配置写为 `{"vm": {"guest_kernel": "rust-native"}}` 可启用 RNGK（默认 `"linux"`）。

## 6. server 模板切 VM 档（集群，一次）

① 保存 `tpl-vm.yaml`：

```yaml
apiVersion: sandbox.opensandbox.io/v1alpha1
kind: BatchSandbox
metadata:
  labels:
    app.kubernetes.io/name: opensandbox
  annotations:
    io.pvisor.executor: vm
    io.pvisor.inject: opensandbox-execd,opensandbox-bootstrap
    io.pvisor.vm.network.allow-private: "true"
spec:
  replicas: 1
  template:
    metadata:
      annotations:
        io.pvisor.executor: vm
        io.pvisor.inject: opensandbox-execd,opensandbox-bootstrap
        io.pvisor.vm.network: "public"
        io.pvisor.vm.network.allow-private: "true"
    spec:
      runtimeClassName: pvisor
      automountServiceAccountToken: false
      restartPolicy: Never
      securityContext:
        seccompProfile: {type: Unconfined}
        appArmorProfile: {type: Unconfined}
```

② 写入模板并重启 server（server 启动时缓存模板，改 ConfigMap 必须 rollout restart）：

```bash
kubectl -n opensandbox get cm opensandbox-custom-templates -o json \
  | python3 -c 'import json,sys; cm=json.load(sys.stdin); cm["data"]={"example.batchsandbox-template.yaml":open("tpl-vm.yaml").read()}; cm["binaryData"]={}; json.dump(cm,sys.stdout)' \
  | kubectl apply -f -
kubectl -n opensandbox rollout restart deploy/opensandbox-server
kubectl -n opensandbox rollout status deploy/opensandbox-server --timeout=180s
```

资源约束：容器 `memory` 至少为 guest RAM + 256MiB；annotation 缺省时
guest = `limit - 256MiB`。需要 guest 512MiB 时容器 memory 至少 768MiB。

## 7. SDK 验证（客户端）

```bash
pip install opensandbox==1.1.0
export REGISTRY="<your-registry>"
export OPEN_SANDBOX_API_KEY=******
python3 - <<'EOF'
import asyncio, datetime, os
from opensandbox import Sandbox
from opensandbox.config.connection import ConnectionConfig

CFG = ConnectionConfig(domain="<host>:<port>", protocol="http",
                       api_key=os.environ["OPEN_SANDBOX_API_KEY"],
                       use_server_proxy=True, request_timeout=180)

async def main():
    sb = await Sandbox.create(image=os.environ["REGISTRY"] + "/python:3.12-slim",
                              entrypoint=["sleep", "600"], timeout=datetime.timedelta(minutes=10),
                              resource={"cpu": "1", "memory": "536870912"},
                              connection_config=CFG, ready_timeout=datetime.timedelta(seconds=150))
    try:
        r = await sb.commands.run("uname -r")
        print("GUEST:", "".join(m.text for m in r.logs.stdout).strip())
    finally:
        await sb.kill()
        await sb.close()
    print("DONE")

asyncio.run(main())
EOF
```

## 8. 注意事项

- 镜像一律走 CRI 拉取（`imagePullSecrets` / `crictl pull`），勿用 `ctr images import`。
- workload 镜像在私有仓库且节点未预缓存：模板补 `imagePullSecrets` 或 SDK create 传 image auth（已验证节点预缓存时可省）。
- 多节点且仅部分节点装 shim：模板补 `nodeSelector` 或改用 RuntimeClass `scheduling` 块，保证沙盒落到装有 shim 的节点（单节点已验证可省）。
- server rollout 卡住、新 pod 反复重启（探针 `no route to host`）：CNI 偶发坏 IP，删该 pod 重建即可。
- 勿用 hostNetwork Pod（containerd ≤ 2.2.5 上游 panic）。
- 网络：出站 socket 在 Pod netns 内，源地址为 Pod IP；标准 Cilium/NetworkPolicy 和 Service DNS 生效。仅支持 TCP egress 和已暴露的 control/bridge 端口入站，不支持 UDP/ICMP、任意入站端口。
- 私网 hostname 仍需 `allow-private`/`private:` 放行。
- 创建持续 502 / 就绪超时：`kubectl -n opensandbox get batchsandboxes` 查残留旧沙盒（客户端异常退出未 kill 会残留至 TTL 才清理），删除后重试。
- server hostPath 卷白名单 `[storage].allowed_host_paths`：空前缀 `""` 为全放行，`"/"` 不匹配。
- 改 containerd 配置/升级前，确认节点无 Running 的 pVisor 沙箱（重启会杀沙箱且不自愈）。
- 容量：容器 memory 按 guest + 256MiB reserve；节点另按约 60–200MB/沙盒（随 vCPU/guest 规格）预留 VMM 固定开销。
- 排障第一入口：注入日志 `/var/log/pvisor-shim/<task-id>/`、门文件 `/run/pvisor-egress-*.json`、bridge socket `/run/pvisor-bridge-*.sock`。
- 只要同宿主机/集群内互通、不出公网，可改用 `"allowlist=private:<pod CIDR>"`（如 `private:<pod-cidr>`；`private:` 前缀放行解析进私网的目标）。

## 附：Pod 注解速查

| 注解 | 作用 |
| --- | --- |
| `io.pvisor.executor: vm` | VM 档 |
| `io.pvisor.vm.cpus` / `io.pvisor.vm.memory-mib` | guest 形状显式覆盖；缺省时从容器 OCI limit 减 256MiB reserve 推导，再缺省 2C/512Mi |
| `io.pvisor.inject` | 注入 payload（OpenSandbox：`opensandbox-execd,opensandbox-bootstrap`） |
| `io.pvisor.vm.network.allow-private: "true"` | 放行解析到私网 IP 的目标 |
| `io.pvisor.vm.network` | 出站模式：`off`/unset 无设备、`public`、`allowlist=<entries>`；注解缺省时回落节点 config.json 的 `vm.default_network` |
