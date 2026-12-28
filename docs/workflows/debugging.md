# 卡死与异常调试流程

适用于 QEMU 下的卡死、无进度、疑似死锁和异常 trap。构建参数见
[wos](../tools/wos.md)，采样命令和故障注入见[调试工具](../tools/debugging.md)。

## 1. 固定复现条件

记录平台、内核特性、SMP 数、镜像、工作负载、首个异常日志和提交号。
以 RISC-V 决赛盘 `os/sdcard-rv-pub.img` 为例，在仓库根目录预览并启动调试。

```bash
./wos --no-local debug --board qemu-rv --preset competition --smp 8 --dry-run
./wos --no-local debug --board qemu-rv --preset competition --smp 8
```

`debug` 选择 `gdb` 编译配置，启用帧指针，把生成的 ELF 交给
[调试脚本](../../os/scripts/debug/wateros_debug.py)启动 QEMU 快照并自动监测。
`competition` 预设选择决赛盘，换盘可用 `--sdcard`。LoongArch 选择 `--board qemu-la`。

需要手动控制时，在终端一用 Make 的双终端入口启动服务。

```bash
make -C os debug-server ARCH=rv PROFILE=final SMP=8
```

在终端二按需选择连接、单次采样或持续监测。

```bash
make -C os gdb
make -C os snapshot
make -C os watch
```

手动入口用 `ARCH=la` 切换架构。需要保留客体写入时，在镜像副本上使用 Make 的 `WRITE_DISK=1`。

## 2. 捕获可复现现场

不要仅凭一次“无 syscall 进度”判断死锁。确认多个采样周期内 PC、事件序列、timer 或
context switch 都未推进后，保持 QEMU 暂停并保存 `os/debug-reports/<timestamp>-.../`。

至少保留：

- `summary.txt` 与 `snapshot.json`：各 CPU 的 PC/SP/任务状态；
- `events.json`：最近 trap、syscall、IPI、futex 和锁事件；
- `gdb.txt` 与 `serial-tail.txt`：寄存器、栈和串口末尾；
- `metadata.json`：ELF、build ID 与 git 版本，确保符号匹配。

## 3. 定位与验证

1. 用 `wos-cpus`、`wos-tasks`、`wos-events`、`wos-locks` 对比所有 CPU，而非只看当前 hart。
2. 将停滞点按“锁等待、调度/中断、页表/用户拷贝、设备 I/O、用户态计算”分类；记录首个
   不再推进的事件。
3. 从 trap/syscall/调度入口沿实际调用链定位状态所有者，检查锁顺序、跨 CPU 唤醒和资源生命周期。
4. 最小修复后，以相同架构、SMP、镜像和 workload 复跑；至少验证不再停滞且原有功能未回归。

报告应链接到现场目录，并说明复现条件、首个异常、根因、修复提交和复验结果。
