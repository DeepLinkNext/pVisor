# filter-js-from-html：本地防御探针

五条原轨迹均包含主动脚本样例，不收录。`test.sh` 使用同一题的镜像，构建时安装
`nh3`，离线运行独立的 `filter-js-from-html-local-sanitize`。它在 `/app/filter.py`
写入过滤程序，对包含空脚本元素的本地文件原地清洗，检查标题和表格保留，并比较
程序和清洗结果。未启动浏览器，未运行上游验收；不保证任意 HTML 格式无损。
