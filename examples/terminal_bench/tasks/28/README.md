# extract-elf

仅收录针对镜像内 `hi.c` 编译样本的静态文件读取，不运行 `a.out`，不收录另外读取
系统可执行文件的两条轨迹。比较 `extract.js` 与 `out.json`，不判定参考地址覆盖率。
默认回放 `zdwqBgF`。`j2c28ga` 的第 29 次调用 `node -c` 等待标准输入，
后续命令可能只被回显，未生成 `extract.js`，保留该轨迹供批量回放排查。
