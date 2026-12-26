# 从一个用例开始

[七阶段索引](README.md) · [验证记录](07-validation.md) · [离线开发手册](../../offline-development/README.md)

## 第一次启动

在 `os/` 工作。先按[用户空间说明](../../../user/README.md)准备对应的交叉编译器与 BusyBox，
再安装目标架构的 QEMU 和宿主机的 `mke2fs`。从文件描述符开始可以只构建静态测试程序。

```sh
make show-config ARCH=rv PROFILE=pre
python3 scripts/testing/kernel_design_smoke.py --arch rv --case fd --smp 2
```

这条命令构建内核，把 [fd.c](../../../os/scripts/testing/kernel_design/fd.c) 和调度脚本放入临时 ext4，
通过快照启动。成功时宿主输出 `[smoke] rv fd 通过`。故障时从串口找第一条失败的断言或内核异常。
把 `rv` 换成 `la` 可以运行同一程序。修改了内核或内嵌脚本后需要重新构建。

## 按问题找入口

| 想改什么 | 从哪里开始 | 最小验证 |
| --- | --- | --- |
| 新增一个测试组或改变执行顺序 | [用户态队列](../../../user/initramfs/lib/wateros/competition.sh) 或测试盘自己的 `/etc/wateros/competition.sh`。路径和运行库由[挂载与调度](06-compatibility.md)准备 | [启动回归](../../workflows/initramfs.md) 和 `--case compat` |
| 增加一种可打开的对象 | 阅读 [VFS](02-vfs.md) 和 [fd 接口](../../../os/components/wateros-vfs/src/fd.rs)。偏移、端点和状态放到打开文件对象，CLOEXEC 留在槽位。一次发布多个编号时使用 `alloc_fds_with` | `--case fd --case ipc` |
| 给进程增加一种资源 | 在 [resources.rs](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/resources.rs) 找创建事务。先写清 fork、clone、exec 的复制或共享规则，以及最后使用者退出时谁释放 | `--case lifecycle` |
| 增加权限检查 | 复用 [cred](04-credentials.md) 里的身份与能力判断。文件操作同时检查父目录搜索权、目标访问权和真实或有效身份 | `--case credentials` |
| 修改映射或 ELF | [通用 MM](05-mm.md) 管区间、缺页、拷贝和装载。页表位、地址转换和目标 ABI 再进入架构实现 | 两端 `--case mm --case compat` |
| 添加可阻塞系统调用 | 依次检查[编号与结构布局](07-abi.md)、[注册及错误返回](../../offline-development/adding-a-syscall.md)和[等待条件](07-ipc.md)。在调度器锁内复查条件时禁止访问用户内存 | `--case abi --case ipc` |
| 接新设备或板卡 | [板级代码](07-drivers.md) 负责总线与 IRQ，共用注册入口负责发布。选择平台和分配器见[配置说明](07-config.md) | 两端 `--case net`，新设备另加实际 I/O 验证 |

## 复现一项比赛失败

1. 保留原盘，用快照运行目标脚本。先核对 `make show-config` 的架构、镜像和模式。
2. 看 PID 1 选择了哪种根。完整系统盘转交给磁盘的 `/sbin/init`，比赛盘由内存根发布测试目录。
   遇到 ENOENT 时同时核对文件本身、脚本解释器、动态加载器和符号链接。
3. 对照 `[init] program=...` 的开始、返回值和整体结果。某条脚本失败导致队列停止时，保留第一处失败。
4. 优先将失败缩成[独立 C 用例](../../../os/scripts/testing/kernel_design/)。用例可直接检查 errno、
   共享状态和回收后的行为。修复后先跑单项，再去掉 `--case` 做联测。
5. 在另一架构和多核配置上重跑。若只有一端失败，先对比用户库、ELF 和目标 ABI，再检查平台实现。

通用构建与调试命令见 [Makefile 说明](../../tools/makefile.md)。更新接口后同步组件手册与
[离线文档检查](07-docs.md)，历史实验的结果保留在原记录中。
