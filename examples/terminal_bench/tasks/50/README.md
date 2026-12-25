# 50 · 自签开发证书

`./test.sh` 在每端用 OpenSSL 独立随机生成 RSA 密钥并签发证书，运行
[上游原版 6 项 pytest](https://github.com/harbor-framework/terminal-bench-2/blob/69671fbaac6d67a7ef0dfec016cc38a64ef7a77c/openssl-selfsigned-cert/tests/test_outputs.py)。
`./verify.sh` 比较检查脚本和证书属性，核对 pytest 记录。容器内验证自签名、当前有效性、
精确的 365 天时长、主体与签发者、RSA 位数、公私钥配对、密钥与组合 PEM 的 600 权限、
组合内容以及记录中的实际日期和 SHA-256 指纹。私钥和组合 PEM 不导出；
签发时间、指纹和公钥字节不跨端比较。

`./run.sh` 仍回放原轨迹，排除会把私钥内容打印到终端的 `oNFzpDi` 和 `oby9ScP`。
回放只提取检查脚本，默认 `EaPeZBU` 还提取证书主体、公钥位数和有效时长。
原脚本解析主体时可能报错，保留原调用状态；这些检查不是官方验收。
