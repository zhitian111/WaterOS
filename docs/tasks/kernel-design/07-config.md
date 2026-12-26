# 阶段 7 · 平台配置与 feature 传播

四块板的公共依赖以前各写一遍。MM 后端在普通构建中开启了自检，而 `runtime/self_test` 又强制选择 TLSF，
使指定链表堆的自检构建同时启用两套分配器。配置脚本还会把子组件独立构建时的默认项反向传到根，
导致默认 RISC-V 配置意外选中第二个板级、可选 GUI 和自检。

## 构建契约

[内核清单](../../../os/Cargo.toml) 的 `[dependencies]` 规定四板共用的服务，以及块缓存、IPC、VFS 读卷、
平台控制台和 syscall 实现。GUI 仍按需引入。板级 feature 决定平台、驱动、MM 后端、运行时架构和日志级别。
[构建脚本](../../../os/build.rs) 在打包 initramfs 前检查板级唯一性、目标架构与堆后端，
只向链接器传入对应板的 `link.ld`。

|板级 feature|MM 后端|堆选择|日志上限|
|---|---|---|---|
|`qemu-riscv64-opensbi`|Sv39|默认 Cargo 配置或 Makefile 显式指定|Error|
|`qemu-loongarch64-virt`|LoongArch64|Makefile 或 Cargo 显式指定|Error|
|`jh7110-visionfive2`|Sv39|板级自带 TLSF|Info|
|`loongson2k1000la`|LoongArch64 高地址别名|板级自带 TLSF|Info|

普通 Cargo 默认启用 RISC-V QEMU 和 `heap-tlsf`。关闭默认项后，QEMU 需要选择 `heap-tlsf` 或
`heap-linked-list`。`self_test` 只启用自检能力，沿 [runtime](../../../os/components/wateros-runtime/Cargo.toml)
复用当前堆。两个 MM 后端由 [MM 清单](../../../os/components/wateros-mm/Cargo.toml) 保留为现有依赖，
自检时通过 MM 聚合层开启，内核按当前架构调用。生产配置不再选中后端自检。

## 迁移旧配置

- 去掉顶层 `vfs-bridge` 和 `impl-sv39`。VFS 是共用依赖，RISC-V profile 直接开启 `mm/impl-sv39`。
  MM 子包里没有消费者的同名 QEMU 空开关也已删除。
- 去掉空的 `bringup-ltp-glibc-only`、`bringup-ltp-musl-only`。比赛队列由
  [初始用户空间](01-initramfs.md) 选择，历史测试报告中保留原命令。
- [配置生成](../../../os/scripts/config/export-feature-tree.bash) 使用相对路径重建
  [feature 清单](../../../os/feature-tree.txt)，保留已有 `config.conf`。
  如需新模板，先把原配置备份到其它路径。新模板只显式勾选顶层默认项。
- [解析工具](../../../os/scripts/source/feature_tools.py) 使用 Python 3.11 自带的 `tomllib`。
  多处出现的同名组件按包合并。显式选择子组件时，只有唯一可确定的传播入口能转换成顶层参数。
  旧名称、歧义和无法传播的选择会报错。Cargo 构建使用清单和 Makefile 选项，配置模板不自动参与构建。
- [默认项编辑](../../../os/scripts/source/feature_defaults.py) 仅处理明确选择且实际变化的根或组件清单，
  不写 vendor。重复应用保留第一份 `.wosbak`，还原不需要 `config.conf`，恢复后移除用过的备份。
  还原会用备份整体替换对应清单，期间如有手工编辑请先另行保存。`apply_features_la` 仍需要自行准备
  `config-loongarch64.conf`。
- 编辑器脚本向指定 OS 工作区上一级的 `.cursor/settings.json` 写入明确的 features 并关闭默认项，
  保留其它键。无法解析的原设置不会被覆盖。

## 回归

以下命令从 `os/` 运行。配置回归在临时目录中生成、应用和还原测试配置，实际源码不做批量改写。
测试使用 `cargo tree --offline --locked`，需要本地已缓存两套堆的依赖。10 项测试通过，
包括四板选择、备用堆、自检、无效板级和架构、组件回溯、备份恢复及编辑器设置。
生成配置前后原有 `config.conf` 的 SHA-256 一致。

```bash
python3 -B scripts/config/test_features.py
cargo check --offline --target riscv64gc-unknown-none-elf
make jh7110_check
make la2k_check
```

两种 QEMU 的 release 构建和下列三组扩展检查均通过。实体板只做目标检查，本阶段未在实体硬件上运行。

```bash
for arch in rv la; do
    if [ "$arch" = rv ]; then
        target=riscv64gc-unknown-none-elf
        board=qemu-riscv64-opensbi
    else
        target=loongarch64-unknown-none
        board=qemu-loongarch64-virt
    fi
    cargo build --offline --release --target "$target" --no-default-features --features "$board,heap-tlsf"
    for flags in heap-tlsf,user-graphics,self_test heap-linked-list,self_test heap-tlsf,gui,stall-debug; do
        cargo check --offline --release --target "$target" --no-default-features --features "$board,$flags"
    done
done
```
