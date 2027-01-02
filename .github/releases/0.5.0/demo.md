# pVisor 0.5.0 · 技术演示录制脚本

这段技术演示可在 40 秒发布短片之后单独播放。并排展示暂存工作区和宿主项目，再审阅、写回、复测。录制时使用真实 0.5.0 候选制品，隐藏私人路径、账号和历史命令。未实测的结果不要剪成成功画面。

## 录制前

Linux x86_64 需要 KVM；Apple Silicon Mac 需要 Hypervisor.framework。宿主首次拉取镜像需要访问 Docker Hub。不要用正在工作的项目演示。

```bash
command -v pvisor
pvisor --version
pvisor doctor --check-vm && pvisor onboard --demo
```

`onboard --demo` 自动处理临时项目中的 `hello.txt`。成功时最后一步以 `3/3 Verified hello.txt` 开头。这是独立的环境检查，不是下方的 Agent 演示。

## 30 秒实机演示：让 Codex 修复失败的测试

需要宿主 Git、Python 3、Node.js 22.19+、已登录的 Codex 和模型额度。仅委派的命令在离线 VM 中运行，宿主 Codex 仍会联系模型。`pvisor agent codex` 是直接写入模式，不能替代委派命令。

从 pVisor 仓库根目录复制[委派教程](https://deeplinknext.github.io/pVisor/zh/guides/agents/codex/#codex-vm)使用的公开示例。保留上面已确认的 0.5.0 程序，不要切换到教程中的 debug 构建。准备失败就停止。

```bash
src="$PWD/examples/pvisor/09-codex"
demo=$(mktemp -d) && cd "$demo" && git init -q &&
  cp "$src/duration.py" "$src/checks.py" . && pwd
```

先在宿主执行，预期 `95s` 与 `1m 35s` 不符：

```bash
python3 -B -m unittest checks
```

然后在同一项目中发起委派：

```bash
pvisor agent delegate codex "Fix format_duration in duration.py. Leave checks.py unchanged. Run python3 -B -m unittest checks."
```

保留 VM 中的测试输出。在宿主另一终端进入刚才 `pwd` 显示的临时目录，执行 `python3 -B -m unittest checks`，展示原始失败。回到审阅界面，确认 `checks.py` 未被修改，用空格选中 `duration.py`，按回车预览目标和补丁，确认无误后按 `y` 写回。最后在宿主重跑同一测试。若任一阶段结果不符，保留真实输出排查。

| 剪辑时间 | 中文旁白 | English |
| --- | --- | --- |
| 0–5 s | 95 秒应该显示成 1 分 35 秒。现在这个测试失败了。 | The formatter prints 95s. The test expects 1m 35s. |
| 5–14 s | 我把修复和测试委派给独立的虚拟机。 | I delegated the fix and the test run to an isolated VM. |
| 14–21 s | 虚拟机里已经通过，原项目仍然能复现失败。 | The test passes in the VM. My checkout still reproduces the bug. |
| 21–30 s | 我审阅补丁，确认后写回，再在项目里重新跑测试。 | I review the patch, apply it and rerun the tests in my checkout. |

## 附录：无模型账号的 Linux 上手教程

在一个可写的普通目录中使用 Bash。以下命令创建独立的临时目录和容器名。不要加 `--rm`，因为退出后还要审阅。镜像预热可在录制前完成，不能把预热后的时间标为冷启动。

```bash
demo=$(mktemp -d ./pvisor-demo.XXXXXXXX) && cd "$demo" && mkdir project
name="edit-$(basename "$PWD")"
ls -A project
```

**0–8 秒：** 展示两个写入动作。确认目录刚创建且为空。

```bash
pvisor run --name "$name" --network none \
  -v ./project:/work:stage alpine:3.20 \
  sh -ec 'echo useful > /work/result.txt; echo temporary > /work/scratch.txt'
```

**8–15 秒：** 第一条命令没有输出，第二条应显示两项新增。

```bash
ls -A project
pvisor review "$name" --diff
```

**15–22 秒：** 停止其他写入进程。按 `d` 预览，目标必须是刚创建的 `project`，只新增内容为 `useful` 的 `result.txt`。确认无误才按 `y`，否则按 `q` 退出。

```bash
pvisor apply "$name" --interactive --path result.txt
```

**22–30 秒：** 先展示目标内容，再展示暂存区剩下的文件。应看到 `useful` 和唯一待处理的 `scratch.txt`。

```bash
cat project/result.txt
pvisor review "$name" --files
```

只在提示中仍然只有 `scratch.txt` 时输入 `y` 并回车。其他情况直接回车取消。确认丢弃成功后再移除这个演示容器。

```bash
pvisor drop -i "$name"
```

```bash
pvisor rm "$name" && ls -A project
```

最后目录只剩 `result.txt`。保留这个目录供回看。若写回结果不明，保留容器和目录，使用 `pvisor review "$name" --history` 核对批次。

## 备用场景

- **Mac**：使用 [VM 工作区教程](https://deeplinknext.github.io/pVisor/zh/start/first-run/#macos-stage)。用项目外的路径而非容器名完成审阅，不能照搬 Linux `:stage` 挂载。
- **没有虚拟化环境**：可播放素材包里的品牌动画。它不展示真实的 CLI 操作，不能作为运行证明。
