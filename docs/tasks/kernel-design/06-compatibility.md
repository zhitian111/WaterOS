# 第六阶段 · 由镜像提供解释器和测试输入

[阶段索引](README.md) · [启动与换根](../../workflows/initramfs.md) · [用户态回归](../../workflows/kernel-design.md)

## 新增一套比赛运行环境

1. 在磁盘中放入真实的测试脚本、输入、动态加载器和库。通过 ELF 的 `PT_INTERP` 和脚本首行检查路径。
2. 若比赛盘无法调整，在 [挂载脚本](../../../user/initramfs/etc/init.d/mount.sh) 的
   `publish_workload_loaders` 增加必要链接。只有比赛布局使用这组链接，改动留在内存根中。
   完整系统盘换根后应自行提供 `/sbin/init`、解释器和库。
3. 运行次序、工作目录、库搜索路径和缺失输入的提示由
   [用户态调度脚本](../../../user/initramfs/lib/wateros/dispatch.sh) 管理。
   PID 1 从 `/` 开始。VFS 不再根据目录名推断首个任务的 cwd。
4. 将新布局加入临时镜像回归。缺失文件要能暴露错误。UnixBench 的 `sort.src` 由镜像提供，
   路径查询、元数据、整读和分段读取均遵守同一文件系统状态。备用 ext4 后端自检只抽样真实目录。

## 开发接口迁移

[mm-api](../../../os/components/wateros-mm/mm-api/api-v0/src/executable.rs)
保留 `parse_shebang_line` 和 `build_interpreted_argv`。只识别从字节零开始的 `#!`，
首行解释器后的剩余字段组成一个参数。普通文本直接 exec 返回 ENOEXEC，调用方可显式执行 shell。
递归过深返回 ELOOP。删除 `parse_shebang_line_at`、`skip_leading_script_whitespace`、
`is_text_file`、`is_text_script_candidate`、`busybox_path_for_script`、
`remap_interpreter_path` 和 `resolve_script_interpreter`，树内调用已迁移。

[通用 ELF 代码](../../../os/components/wateros-mm/mm-impl/common/src/elf/)
校验解释器长度与结尾 NUL，通过 VFS 解析文件声明的路径。两架构共享整文件读取，
移除了重复读同一路径再猜选版本的旧逻辑。头部、段和入口校验由装载路径负责。
exec 不再根据 QEMU 文件名回读辅助向量。LoongArch 不再按某版 libc 的偏移写入指令。
若旧库在进入内核之前就返回 ENOSYS，需更新用户库，或在诊断程序里直接调用相应 syscall。

## 验证

在 `os/` 分别用 `rv`、`la` 代入 `$a`。已用临时镜像通过以下检查。

```sh
python3 scripts/testing/initramfs_smoke.py --arch "$a" --smp 2
python3 scripts/testing/kernel_design_smoke.py --arch "$a" --case compat
python3 scripts/testing/kernel_design_smoke.py --arch "$a" --smp 8 --case compat --case fd --case mm --case credentials --case lifecycle
```

[compat.c](../../../os/scripts/testing/kernel_design/compat.c) 验证缺失和真实输入、无解释器文本、
解释器缺失、脚本参数和调度接口。动态样本分别来自 RISC-V musl、LoongArch glibc 工具链。
本轮没有官方比赛镜像，无法据此推断旧版本库或完整比赛队列的通过率。
