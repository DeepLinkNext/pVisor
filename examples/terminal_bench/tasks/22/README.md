# configure-git-webserver

`test.sh` 比较默认轨迹写入的 `/git/server/hooks/post-receive`，不证明 SSH 推送或
HTTP 部署成功。仅在隔离容器内运行，轨迹会创建本地用户和临时密钥；不要挂载凭据。
未收录配置 root 登录、包含固定口令、带凭据的地址或尝试重启的轨迹。

镜像启用 `user.useConfigOnly`，不从容器主机名推断邮箱。默认轨迹第 88 次调用
配置身份前，缺少身份的提交仍会失败。`su - user` 的登录配置固定 Git 作者和
提交者时间，并为 `git push` 加上 `--no-progress`，保留推送结果、错误和退出码。
