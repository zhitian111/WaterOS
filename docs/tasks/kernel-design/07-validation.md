# 七阶段整合验证

[接手指南](07-handoff.md) · [阶段索引](README.md) · [运行用例](../../workflows/kernel-design.md)

本轮使用 Rust 1.96.0-nightly（3645249d7）、QEMU 11.1.4。以下命令从 `os/` 运行。
内核代码截至 `5d35f58d`。QEMU 使用临时磁盘和快照。没有使用官方比赛盘。

| 检查 | RISC-V QEMU | LoongArch QEMU |
| --- | --- | --- |
| 普通内核，双核与八核 | 每轮 8 组均通过 | 每轮 8 组均通过 |
| 开启 `self_test` 后启动双核 | 8 组均通过 | 8 组均通过 |
| 外部归档、换根、自定义队列、初赛中途失败、决赛顺序 | 双核和八核分别通过 5 个场景 | 双核和八核分别通过 5 个场景 |
| 无盘交互、Ctrl-C、原始输入与救援终端 | 双核通过 | 双核通过 |
| `pre` 和 `final` 同架构逐字节比较 | 一致，ELF 入口 0x80200000 | 一致，ELF 入口 0x90000000 |

八组是 `abi`、`compat`、`credentials`、`fd`、`ipc`、`lifecycle`、`mm` 和 `net`。
首轮复用刚构建的自检内核。第二轮去掉 `--no-build`，恢复普通 auto 内核。
`net` 只在本机回环地址开临时 UDP 端口。执行脚本会更新本地的 `kernel-*-pre`、`kernel-*-final` 构建产物。

```sh
set -e
export WOS_QEMU_HOSTFWD=''
for a in rv la; do
    make build ARCH="$a" PROFILE=pre MODE=auto EXTRA_FEATURES=self_test
    python3 scripts/testing/kernel_design_smoke.py --arch "$a" --smp 2 --no-build
    python3 scripts/testing/kernel_design_smoke.py --arch "$a" --smp 2
    python3 scripts/testing/kernel_design_smoke.py --arch "$a" --smp 8 --no-build
    for n in 2 8; do
        python3 scripts/testing/initramfs_smoke.py --arch "$a" --smp "$n"
    done
    python3 scripts/testing/operator_smoke.py --arch "$a" --sdcard none --smp 2 --no-build
    make "kernel-$a-final"
    readelf -h -l "kernel-$a-final"
    cmp "kernel-$a-pre" "kernel-$a-final"
done
```

## 构建与主机检查

下列构建检查通过。图形配置只检查编译。实体板只运行目标检查，未烧写、启动或接入实机外设。
2K1000LA 的检查仍有目标特性和第三方代码警告，包括 `isomorphic_drivers` 的 IXGBE 未初始化引用数组警告。
本轮未修改第三方实现。

```sh
cargo check --locked --offline --target riscv64gc-unknown-none-elf
cargo check --locked --offline --target loongarch64-unknown-none --no-default-features --features qemu-loongarch64-virt,heap-tlsf
for a in rv la; do
    make "${a}_check"
    make "${a}_check" EXTRA_FEATURES=self_test,user-graphics
    make "${a}_check" HEAP_ALLOCATOR_FEATURE=heap-linked-list EXTRA_FEATURES=self_test
    make "${a}_check" EXTRA_FEATURES=gui,stall-debug
done
make jh7110_check
make la2k_check
```

主机配置用例 10 项，脚本用例 63 项，用户空间用例 45 项通过。脚本和用户空间计数来自本地工作树。
`make configure` 保留了本地既有配置，重建的 feature 树与版本库一致。
在独立目录中以默认模板验证了重复生成、应用与还原。离线检查覆盖 126 个组件 crate。

```sh
make help
make configure
python3 -B scripts/config/test_features.py
python3 -m unittest discover -s scripts/tests
make -C ../user test
python3 scripts/maintenance/check_offline_docs.py
python3 scripts/maintenance/check_offline_docs.py --content-audit
git diff --check
```

以下组件测试分别通过 9、4、7、22 和 8 项。进程实现涉及 SBI 汇编，无法直接在 x86 上运行完整
task 实现测试。另用独立宿主包引用进程表与地址空间源码，通过 13 项测试，内核路径由上述 QEMU 用例覆盖。

```sh
cargo test --offline --manifest-path components/wateros-mm/Cargo.toml -p wateros-mm-api-v0 --lib
cargo test --offline --manifest-path components/wateros-syscall/Cargo.toml -p wateros-syscall-api-v0 --lib
cargo test --offline --manifest-path components/wateros-vfs/Cargo.toml -p wateros-vfs-api-v0 --lib
cargo test --offline --manifest-path components/wateros-ipc/Cargo.toml -p wateros-ipc-signal-impl-core --lib
cargo test --offline --manifest-path components/wateros-cred/Cargo.toml -p wateros-cred-impl-root --lib
```

## 解释结果时需要保留的边界

- 动态样本覆盖 RISC-V musl 和 LoongArch glibc。旧版 LoongArch musl 如果在用户态直接返回 ENOSYS，需替换对应库。UnixBench 需要镜像提供真实输入。完整比赛队列及其得分需用对应镜像另测。
- 仍只支持线程组主线程提交 exec。多描述符等待每轮只可登记一个等待目标，最多一个 tick 后复查。CPU 用量未拆分内核态与用户态。
- 权限模型只实现部分 Linux 语义，能力掩码限低 32 位。私有调用限制没有实现 Linux seccomp BPF 过滤器。
- 外部 initramfs 支持未压缩的单个 newc 归档。设备初始化没有热拔插和完整硬件回滚。备用 ext4 后端只做组件验证。
