# 41 · 构建轨迹回放

默认轨迹 `ZgKh8yT` 保留 144 次调用。`checked-replay.sh` 等待第 140 次
全盘查找结束，检查后四次查询的 Shell 状态和末条查询输出。三份构建产物
一致不代表完整回放一致，也不验证游戏能否运行。

第 140 次调用使用 `--hold-paste-client call_21_8`。投递按键的 tmux 客户端
等到 Shell 返回新提示符后再退出，避免 `find` 枚举到客户端 PID 后目录随即消失。
原始按键、等待时间和退出状态比较均保留。

排查 `call_21_8` 时，在同一镜像的新隔离容器内单独运行
`find / -name doomgeneric_img.c.backup` 并记录标准错误与退出码。原轨迹将
标准错误重定向到 `/dev/null`。旧版 Linux FW 会列出 PID 1 和内核线程，
遍历其 `fdinfo` 和 `map_files` 时因权限不足返回 1。现在[访客初始化](../../../../crates/pvisor-guest/README.md)
对不保留 `CAP_SYS_PTRACE` 的受限进程配置使用 `hidepid=4`。复验须使用新轮次，
检查三端第 140 次调用均返回 0，不增加容器权限或忽略退出状态。
