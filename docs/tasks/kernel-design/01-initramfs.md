# 第一阶段 · 早期用户空间

[总计划](README.md) · [操作与外部归档协议](../../workflows/initramfs.md)

## 设计和迁移

1. 将原有 Rust 比赛队列、脚本选择与临时根目录布局迁至用户空间。历史 LTP 排除清单只用于显式的诊断副本工具。
2. 使用静态 BusyBox 与早期脚本生成 newc。内核完整解包后再发布 ramfs，初始化 PID 1 时安装进程状态。
3. 由用户态挂载磁盘并决定是否换根。根卷的读写视图与来源一起发布。换根只允许启动期单线程 PID 1 操作。
4. 保留内嵌归档，允许 QEMU 显式覆盖。移除旧启动器，并让分阶段测试通过脚本参数选择负载。

## 回归

在 QEMU 11.1.4 对 rv 与 la 分别运行以下命令，均在 `os/` 执行。每个架构和核数的五个场景均通过，
涵盖外部无盘归档、自动换根、自定义队列优先、初赛失败停止和决赛顺序。

```sh
for arch in rv la; do
    for smp in 2 8; do
        python3 scripts/testing/initramfs_smoke.py --arch "$arch" --smp "$smp"
    done
    WOS_QEMU_HOSTFWD='' python3 scripts/testing/operator_smoke.py --arch "$arch" --sdcard none --no-build --smp 2
done
```

无盘终端验证覆盖 Ctrl-C、原始输入和救援终端。另在独立 ext4 副本上两次换根，
两架构均能重启后读回数据，通过 `e2fsck -fn`。真实比赛镜像和真机需单独复验。
外部归档页在运行期保持保留，QEMU RV 使用 448 MiB 堆避开外部归档地址。
