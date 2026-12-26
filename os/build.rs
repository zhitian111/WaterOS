//! `wateros` 内核 crate 的构建脚本：按启用的 board feature 把平台链接脚本与
//! 入口 shim 登记为 `rerun-if-changed`，并向链接器传入 `-T.../link.ld`。
//!
//! 平台 impl 用 `global_asm!` 编入 `_start.S`，入口符号必须与
//! `link.ld` 中的 `ENTRY(...)` 一致；架构 impl 则负责通用 boot 汇编。

/// 按启用的 board feature 向 Cargo 声明重链条件并传入链接脚本。
///
/// 构建脚本只能通过标准输出中的 `cargo::` 指令影响当前编译：
/// `rerun-if-changed` 保证链接脚本或入口汇编变化时重新执行，
/// `rustc-link-arg` 则把板级链接脚本传给最终链接步骤。两个架构分支
/// 由 feature 条件编译，未选中的平台不会把另一架构的入口符号或内存
/// 布局带入链接；若同时启用互斥平台，最终链接可能出现重复入口或布局
/// 冲突，应由顶层 feature 配置在更早阶段拒绝。
fn main() {
    build_initramfs();
    // 公共段布局始终参与依赖追踪；它与板级脚本共同决定内核各段的地址。
    println!("cargo::rerun-if-changed=./components/wateros-platform/linker/kernel-sections.ld");

    // RISC-V 的 `_start.S` 必须和对应 link.ld 一起重新链接，否则入口符号
    // 或栈/段地址变化不会反映到最终内核镜像中。
    #[cfg(feature = "qemu-riscv64-opensbi")]
    println!("cargo::rerun-if-changed=./components/wateros-platform/platform-impl/\
              impl-qemu-riscv64-opensbi/src/linker/link.ld");
    #[cfg(feature = "qemu-riscv64-opensbi")]
    println!("cargo::rerun-if-changed=./components/wateros-platform/platform-impl/\
              impl-qemu-riscv64-opensbi/src/asm/_start.S");
    #[cfg(feature = "qemu-riscv64-opensbi")]
    println!("cargo::rustc-link-arg=-T./components/wateros-platform/platform-impl/\
              impl-qemu-riscv64-opensbi/src/linker/link.ld");

    #[cfg(feature = "jh7110-visionfive2")]
    println!("cargo::rerun-if-changed=./components/wateros-platform/platform-impl/\
              impl-jh7110-visionfive2/src/linker/link.ld");
    #[cfg(feature = "jh7110-visionfive2")]
    println!("cargo::rerun-if-changed=./components/wateros-platform/platform-impl/\
              impl-jh7110-visionfive2/src/asm/_start.S");
    #[cfg(feature = "jh7110-visionfive2")]
    println!("cargo::rustc-link-arg=-T./components/wateros-platform/platform-impl/\
              impl-jh7110-visionfive2/src/linker/link.ld");

    // LoongArch 使用独立的入口汇编和链接布局；保持与 RISC-V 分支隔离，
    // 避免把不兼容的 ISA 指令或入口符号传给错误的目标架构。
    #[cfg(feature = "qemu-loongarch64-virt")]
    println!("cargo::rerun-if-changed=./components/wateros-platform/platform-impl/\
              impl-qemu-loongarch64-virt/src/linker/link.ld");
    #[cfg(feature = "qemu-loongarch64-virt")]
    println!("cargo::rerun-if-changed=./components/wateros-platform/platform-impl/\
              impl-qemu-loongarch64-virt/src/asm/_start.S");
    #[cfg(feature = "qemu-loongarch64-virt")]
    println!("cargo::rustc-link-arg=-T./components/wateros-platform/platform-impl/\
              impl-qemu-loongarch64-virt/src/linker/link.ld");

    #[cfg(feature = "loongson2k1000la")]
    println!("cargo::rerun-if-changed=./components/wateros-platform/platform-impl/\
              impl-loongson2k1000la/src/linker/link.ld");
    #[cfg(feature = "loongson2k1000la")]
    println!("cargo::rerun-if-changed=./components/wateros-platform/platform-impl/\
              impl-loongson2k1000la/src/asm/_start.S");
    #[cfg(feature = "loongson2k1000la")]
    println!("cargo::rustc-link-arg=-T./components/wateros-platform/platform-impl/\
              impl-loongson2k1000la/src/linker/link.ld");
}

/// Pack the same early userspace that can also be supplied by a boot loader.
fn build_initramfs() {
    use std::{env, path::PathBuf, process::Command};
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("riscv64") => "rv",
        Ok("loongarch64") => "la",
        other => panic!("unsupported kernel architecture: {other:?}"),
    };
    // Offline judges may have Rust targets but no Linux cross compiler.
    // Never pick up a stale artifact from user/build/ implicitly.
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("initramfs.cpio");
    let key = format!("WATEROS_INITRAMFS_{}", arch.to_uppercase());
    println!("cargo::rerun-if-env-changed={key}");
    if let Some(archive) = env::var_os(&key) {
        let path = PathBuf::from(archive);
        println!("cargo::rerun-if-changed={}", path.display());
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|err| panic!("{key} cannot read {}: {err}", path.display()));
        assert!(bytes.starts_with(b"070701"), "{key} requires an uncompressed newc archive");
        std::fs::write(output, bytes).expect("embed prebuilt initramfs");
        return;
    }
    for path in [
        "initramfs", "tools/initramfs.py", "tools/userland.py",
        "configs/architectures.toml", "packages/busybox", "vendor/busybox",
    ] {
        println!("cargo::rerun-if-changed=../user/{path}");
    }
    println!("cargo::rerun-if-env-changed={}_CROSS_COMPILE", arch.to_uppercase());
    let status = Command::new("python3")
        .args(["../user/tools/initramfs.py", "--arch", arch, "--output"])
        .arg(output)
        .env_remove("MAKEFLAGS")
        .env_remove("MFLAGS")
        .status()
        .expect("python3 is required to build the initial userspace");
    assert!(status.success(), "could not build {arch} initramfs");
}
