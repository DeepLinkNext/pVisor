# 41 · 构建轨迹回放

默认轨迹 `ZgKh8yT` 保留 144 次调用。`checked-replay.sh` 等待第 140 次
全盘查找结束，检查后四次查询的 Shell 状态和末条查询输出。三份构建产物
一致不代表完整回放一致，也不验证游戏能否运行。

排查 `call_21_8` 时，在同一镜像的新隔离容器内单独运行
`find / -name doomgeneric_img.c.backup` 并记录标准错误与退出码。原轨迹将
标准错误重定向到 `/dev/null`；Linux FW 上遍历 `/proc` 可能因 `fdinfo` 和
`map_files` 访问受限而返回 1。不要为此向容器增加权限或忽略退出状态。
