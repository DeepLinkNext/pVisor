# 48 · MTEB retrieve

构建时只缓存题面指定版本的公开模型配置、词表和 safetensors 权重。`Qfdfs58`
在离线环境用镜像已有的 sentence-transformers 编码并按余弦相似度排序，原有
pip 换版尝试可能失败。比较第五名文本，不做官方评分。其余三条未收录的轨迹
会读取或输出令牌环境变量。
