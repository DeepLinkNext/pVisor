# 1.3 pVisor 网络边界

**问题：Host 上的选择性网络规则控制哪些流量？可复现结论：代理会拒绝指定目标，直连同一目标仍然成功。**

```bash
./run.sh
mise run examples -- 03-network-isolation  # 从仓库根执行并验证
```

脚本启动一个本地 HTTP server，然后平铺执行三个场景：

1. `--overlaynet-allow` 允许经过代理访问声明的目标；
2. `--overlaynet-deny` 拒绝经过代理访问同一目标的请求；
3. 保持同一拒绝规则，用 `curl --noproxy "*"` 直接连接该目标，证明直连不经过代理。

核心命令就是普通的 pVisor CLI：

```bash
printf '[run]\nexecutor = "host"\n' >run.toml
pvisor run --config run.toml --overlaynet-allow 127.0.0.1:<ephemeral-port> -- \
  agent-command

pvisor run --config run.toml --overlaynet-deny 127.0.0.1:<ephemeral-port> -- \
  agent-command
```

纯 OverlayNet 运行会将当前目录作为 Run 的项目关联路径；每次执行的 Run 记录和
Bundle 则独立保存在 `PVISOR_RUN_HOME` 下。

`run.sh` 中的短 `bash -c` 只负责让 curl 显式读取 pVisor 注入的 `$HTTP_PROXY`。
它把 allow、deny 和 direct 三次执行的 stdout、stderr 与退出码保存在工作目录中，便于
直接观察。`mise run examples -- 03-network-isolation` 再检查响应、预期失败和三个 Run Bundle。

预期结论：

```text
Conclusion: Selective host proxy rules do not isolate direct sockets.
```

## 安全边界

本例使用显式 HTTP/HTTPS proxy 的选择性规则，不创建独立网络命名空间：

- 遵守 `HTTP_PROXY` / `HTTPS_PROXY` 的客户端会经过策略；
- 删除代理设置、配置 `NO_PROXY` 或直接创建 socket 可以绕过；
- DNS/UDP 不在当前驱动覆盖范围内；
- Run Bundle 的 `network_non_bypassable` 因此为 `false`。

`--overlaynet-deny-all` 是另一种策略。在 Linux Host 上，它会创建独立网络命名空间，
直连也无法访问宿主机的回环服务，因此不能用它演示选择性代理规则。

## Links

- [pVisor examples](../README.md)
- [Network control](../../../docs/src/zh/guides/policies/network.md)
- [OverlayNet architecture](../../../docs/src/zh/design/overlaynet.md)
