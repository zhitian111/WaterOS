# 启动、SMP 与用户态 bring-up 手册

本文用于判断内核停在启动日志的哪一层、初始化函数为何必须处在当前顺序，以及 `make run/shell` 最终会启动什么用户程序。入口源码是 [`src/main.rs`](../../os/src/main.rs)，[`src/user_bringup_bus.rs`](../../os/src/user_bringup_bus.rs) 安装初始根和服务，[`src/user_init.rs`](../../os/src/user_init.rs) 发布首个用户任务。

## 1. QEMU 配置维度

| 维度       | 可选值                               | 决定什么                             | 不决定什么                           |
| ---------- | ------------------------------------ | ------------------------------------ | ------------------------------------ |
| `ARCH`     | `rv` / `la`                          | Rust target、平台 feature、QEMU 类型 | 用户态测试队列                       |
| `PROFILE`  | `pre` / `final`                      | 默认镜像与产物名                     | Cargo feature、`auto/shell/run` 模式 |
| `MODE`     | `auto` / `shell` / `run`             | 编译期 `operator-*` feature          | QEMU bootargs                        |
| `INITRD` | 空或未压缩 newc 路径 | 本次引导使用内嵌或外部归档 | 磁盘设备和镜像内容 |
| `SDCARD` | 默认、镜像路径或 `none` | 挂到 QEMU 的块设备 | 内嵌归档 |
| 根镜像内容 | 系统 init、自定义队列或测试目录 | auto 模式选择换根、测试或终端      | 内核编译 feature                     |

`MODE` 由 [`Makefile`](../../os/Makefile) 转成 `operator-shell` 或 `operator-run` feature。`SCRIPT` 与 `GUEST_SHELL` 通过构建环境进入 `option_env!`，修改后必须重新构建。auto 模式不按 `PROFILE` 猜测试队列，而是在根文件系统挂载后检查镜像标志。复现前先保存：

```sh
make show-config ARCH=rv PROFILE=final MODE=auto
```

## 2. 通用启动阶段

```text
架构汇编入口
  -> wateros_kernel_main
  -> console / logo / klog / runtime logging
  -> 平台早期初始化（见下文两架构顺序）
       init_when_boot(dtb) 调用 platform::init_when_boot(dtb) 和 driver::init_when_boot()
       进入下一阶段前 heap 和 arch 已就绪
  -> init_after_boot
       -> platform::init_after_boot()
       -> probe_and_init_timebase(dtb)
       -> task::init()
       -> task::set_timekeeper_cpu(bsp)
       -> trap_handler::init()
       -> boot_initrd::probe(dtb, efi)
       -> mm::init_after_boot(dtb, memory_end, initrd)
       -> boot_initrd::publish（有外部归档时）
       -> task::register_idle_maintenance_hook(mm::idle_maintenance)
  -> 发布并等待 AP online
  -> init_services_after_boot
       -> device_irq::init()
       -> driver::machine().init_after_boot()
       -> 启用设备 IRQ，安装驱动等待回调
       -> RTC -> wall clock
       -> network::stack::init() -> network_poller_task
       -> fs::init_when_boot() -> fs::init_after_boot()
       -> 可选 self_test
  -> bringup_user_and_optional_services
       -> user_bringup_bus::run() 安装根，创建 user_init::launch 内核任务
  -> 启用 timer 和软件中断、设首个 timer、开全局中断、task::run_first_task()
```

不能随意交换的边界：

- 日志初始化前不能依赖常规日志宏；heap 初始化前不能使用会分配的路径。
- `task::init()` 必须早于需要创建内核任务的网络、GUI 和 PID 1。
- trap handler 必须在开中断和进入用户态前注册。
- MM 需要平台提供物理内存终点；用户 ELF 装载又依赖 MM 和已挂载的根文件系统。
- AP 只有在 BSP 完成共享全局状态后才能加入调度，否则会观察到半初始化状态。
- `user_bringup_bus::run()` 只安排启动任务。`start_init_process` 最后的 `task::start_user_task` 才发布 PID 1。

## 3. RISC-V BSP/AP 链路

RISC-V 的入口是 `qemu_riscv64_opensbi::wateros_kernel_main(cpu_raw, dtb_pa, ...)`。

1. 入口根据 hart 编号识别 CPU 并屏蔽固件遗留中断。
2. `BSP_HART.compare_exchange` 选出唯一 BSP；其余 hart 等待 `AP_BOOT_READY`。
3. BSP 清 BSS，初始化当前 CPU、console 与日志。RV 先执行 `init_when_boot`，再初始化 heap 和 arch，随后进入 `init_after_boot`。
4. BSP 以 `Release` 发布 `AP_BOOT_READY`，再通过 SBI HSM 请求启动其他 hart。
5. AP 以 `Acquire` 观察标志，初始化 CPU、IPI、内核页表和中断，登记 online 后进入调度器。
6. BSP 有限自旋等待 `online_cpu_mask` 覆盖请求的 AP；超时 panic，不带残缺 SMP 进入用户态。

| 最后日志                                     | 第一检查点                               |
| -------------------------------------------- | ---------------------------------------- |
| `AP entered Rust` 后停止                     | AP 的 arch/paging/IPI 初始化             |
| `hart_start accepted` 后 `AP online timeout` | `task::set_cpu_online`、OpenSBI HSM      |
| 所有 AP online 后无用户输出                  | 服务初始化返回值、内存根和 PID 1 发布 |

## 4. LoongArch BSP/AP 差异

LoongArch 入口传递 EFI 参数，DTB 由平台查找。BSP 在 console 和日志就绪后初始化 heap、当前 CPU、arch 与 IPI，再从平台启动信息取得 DTB，执行 `init_when_boot` 并据此建立 configured CPU mask。AP 必须从平台 `_start` 进入，以读取 CPU 编号。

通用逻辑应放进 `init_when_boot`、`init_after_boot` 或 `init_services_after_boot`；只有 CPU 启动运输、页表切换等差异才留在架构模块。至少同时执行：

```sh
make check ARCH=rv PROFILE=pre
make check ARCH=la PROFILE=pre
```

## 5. 服务初始化失败语义

`init_services_after_boot()` 在 IRQ 控制器或机器驱动初始化失败时返回 `false`，
此时不会发布 PID 1。缺少块设备可走内存根。RTC 失败时保留无 wall-clock 状态，网络失败时不创建 poller。
文件系统和用户态仍可继续启动。

`network_poller_task` 关闭本地中断后推进协议栈，恢复中断后再等待设备事件或协议超时。
没有可用网络 IRQ 时回退到一个 tick 的超时。持有网络栈锁期间不能阻塞调度。

## 6. 初始根与 PID 1

1. QEMU 的 `-initrd` 由 `INITRD=路径` 传入。[boot_initrd::probe](../../os/src/boot_initrd.rs) 在建页表前读取
   DTB `/chosen` 的 `linux,initrd-start` 和 `linux,initrd-end`。两者都缺失时 LA 还会查询 EFI。
   只有完全未提供归档才选择内嵌版本。缺一端、越界、覆盖内核或 DTB 均报错。MM 排除对应物理页，当前实现永久保留外部归档。
2. 构建时 `WATEROS_INITRAMFS_RV` 或 `WATEROS_INITRAMFS_LA` 可指定预制内嵌归档。
   [initramfs::mount](../../os/src/initramfs/mod.rs) 优先取 `boot_initrd::archive`，
   先完整解析未压缩 newc，再调用 `install_ramfs_root`。显式提供的损坏归档会中止引导。
3. `user_bringup_bus::run` 注册 procfs 数据源、启用交互控制台与输入，创建 `user_init::launch` 内核任务。
   后者把 `WATEROS_MODE`、`WATEROS_ROOT_DEVICES`、`WATEROS_SCRIPT`、`WATEROS_SHELL` 放入环境并装载 `/init`。
4. 初始装载期间临时屏蔽本地中断。`start_init_process` 准备用户栈、断言 PID 为 1，设置凭证、挂载空间、cwd、exe、
   argv、envp、auxv 和前台进程组，最后发布。内核任务 `wait_for_task_exit` 只监视 PID 1，意外退出触发 panic。

## 7. 模式与换根

[`/init`](../../user/initramfs/init) 在 PID 1 中加载 [etc/init.sh](../../user/initramfs/etc/init.sh)。
[mount.sh](../../user/initramfs/etc/init.d/mount.sh) 挂载 proc 和 sysfs，按 `WATEROS_ROOT_DEVICES` 尝试 ext4。

| 状态 | 默认脚本的行为 |
| --- | --- |
| 无块设备 | 保留内存根，auto 进入交互 shell。可用 `make run SDCARD=none` 隔离存储问题 |
| 列有设备但全都挂载失败 | 初始化失败，进入救援终端。排查设备列表、文件系统类型和介质 |
| `/newroot/sbin/init` 可执行 | 移动 proc、sys 挂载。auto 执行 `switch_root /newroot /sbin/init`，保留 PID 1，由盘内 init 接管 |
| 已挂载的盘没有可执行 init | 将 glibc、musl、root 目录按存在情况 bind 到内存根，由 `publish_workload_loaders` 建立 `/busybox` 和动态装载器链接 |

未换根的路径执行初始根的 BusyBox `/sbin/init`。`MODE=shell` 和 `MODE=run` 也走这条路径。
操作员指定的路径应在该挂载布局下可见，完整磁盘的文件仍在 `/newroot` 下。

## 8. 自动评测队列

只有 `auto:workload` 进入 [competition.sh](../../user/initramfs/lib/wateros/competition.sh) 的 `run_queue`。
优先执行盘内 `/newroot/etc/wateros/competition.sh`。否则先确认已有的 libc 目录可读取，
检测到 `/glibc/cagent_testcode.sh` 时先运行 cagent、再运行 buildstorm。
其余情况依次展开 `/glibc/*_testcode.sh` 和 `/musl/*_testcode.sh`，无匹配项报错。
动态库路径和工作目录由 [dispatch.sh](../../user/initramfs/lib/wateros/dispatch.sh) 处理。
制作归档和单项调试见[启动流程](../workflows/initramfs.md)。

## 9. 单个用户程序生命周期

BusyBox init 根据 [inittab](../../user/initramfs/etc/inittab) 启动
[dispatch.sh](../../user/initramfs/lib/wateros/dispatch.sh)，回收孤儿进程。
内置队列等待每项命令，遇到非零结果时停止。run 或队列结束会输出最终退出码、sync 并请求关机。交互 shell 退出会进入救援脚本。

## 10. 常见启动问题

### QEMU host forwarding rule 无法建立

默认把宿主 `127.0.0.1:2222` 转发到 guest 22。该错误发生在 QEMU 启动内核之前，不是 VMA、驱动或网络栈错误。先找占用者：

```sh
lsof -nP -iTCP:2222 -sTCP:LISTEN
```

不需要 SSH 时禁用转发：

```sh
WOS_QEMU_HOSTFWD= make run ARCH=rv PROFILE=final
```

需要 SSH 时换空闲端口：

```sh
WOS_QEMU_HOSTFWD=tcp:127.0.0.1:2223-:22 make run ARCH=rv PROFILE=final
```

### 构建成功但无内核日志

先检查 QEMU 是否真正启动、kernel/image 路径和架构，再检查极早 console 与链接入口。此阶段还未进入 VFS 或用户态，不应从 syscall 排查。

### 有根挂载日志但无 shell/测试

先找 `[init] WaterOS pid=1`，再区分 `switching root`、`dispatch` 和 `rescue shell`。
若没有第一行，检查归档、解释器和首个用户栈。若已换根，检查磁盘 init、inittab 和 getty。

### 用户命令结束后不进入下一项

先检查 `[init] program=... exit_code=...`，非零时内置队列预期停止。若脚本仍在等待，核对线程组是否全部 `Exited`、`exit_group` 能否中断阻塞调用，以及父进程 wait 能否通过 `reap_waited_child` 消费退出记录。详见[资源生命周期](data-structure-lifetimes.md)。

## 11. 最小回归

```sh
make check ARCH=rv PROFILE=pre
make check ARCH=la PROFILE=pre
make show-config ARCH=rv PROFILE=final MODE=shell
make test-boot ARCH=rv SMP=1
make test-boot ARCH=la SMP=2
WOS_QEMU_HOSTFWD= make shell ARCH=rv SDCARD=none SMP=8
```

需要自动队列时再用匹配镜像运行 `MODE=auto`。SMP=1 验证基本顺序，SMP=8 验证发布屏障、per-CPU 初始化和就绪队列；两者不能互相替代。
