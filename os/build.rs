//! `wateros` 内核 crate 的构建脚本：按启用的 board feature 把平台链接脚本与
//! 入口 shim 登记为 `rerun-if-changed`，并向链接器传入 `-T.../link.ld`。
//!
//! 平台 impl 用 `global_asm!` 编入 `_start.S`，入口符号必须与
//! `link.ld` 中的 `ENTRY(...)` 一致；架构 impl 则负责通用 boot 汇编。

/// 只为选中的板级发布一份链接布局。先检查配置，再运行会构建用户态产物的步骤。
fn main() {
    let boards = [
        (cfg!(feature = "qemu-riscv64-opensbi"), "qemu-riscv64-opensbi", "riscv64"),
        (cfg!(feature = "qemu-loongarch64-virt"), "qemu-loongarch64-virt", "loongarch64"),
        (cfg!(feature = "jh7110-visionfive2"), "jh7110-visionfive2", "riscv64"),
        (cfg!(feature = "loongson2k1000la"), "loongson2k1000la", "loongarch64"),
    ];
    let mut selected = boards.into_iter().filter(|(enabled, _, _)| *enabled);
    let (_, board, arch) = selected.next().expect("select one WaterOS board feature");
    assert!(selected.next().is_none(),
            "select only one WaterOS board feature (use --no-default-features for other boards)");
    let target = std::env::var("CARGO_CFG_TARGET_ARCH").expect("target architecture");
    assert_eq!(target, arch, "{board} requires a {arch} target");
    assert_ne!(cfg!(feature = "heap-tlsf"), cfg!(feature = "heap-linked-list"),
               "select exactly one of heap-tlsf or heap-linked-list");

    let platform = "./components/wateros-platform";
    let src = format!("{platform}/platform-impl/impl-{board}/src");
    println!("cargo::rerun-if-changed={platform}/linker/kernel-sections.ld");
    println!("cargo::rerun-if-changed={src}/linker/link.ld");
    println!("cargo::rerun-if-changed={src}/asm/_start.S");
    println!("cargo::rustc-link-arg=-T{src}/linker/link.ld");

    build_initramfs(match arch {
        "riscv64" => "rv",
        "loongarch64" => "la",
        _ => unreachable!("unsupported board architecture"),
    });
}

/// Pack the same early userspace that can also be supplied by a boot loader.
fn build_initramfs(arch: &str) {
    use std::{env, path::PathBuf, process::Command};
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
        "initramfs", "tools/initramfs.py", "tools/userland.py", "tools/packaging_core",
        "configs/architectures.toml", "packages/busybox", "vendor/busybox",
    ] {
        println!("cargo::rerun-if-changed=../user/{path}");
    }
    println!("cargo::rerun-if-env-changed={}_CROSS_COMPILE", arch.to_uppercase());
    println!("cargo::rerun-if-env-changed=WATEROS_USER_CFLAGS");
    let status = Command::new("python3")
        .args(["-B", "../user/tools/initramfs.py", "--arch", arch, "--output"])
        .arg(output)
        .env_remove("MAKEFLAGS")
        .env_remove("MFLAGS")
        .status()
        .expect("python3 is required to build the initial userspace");
    assert!(status.success(), "could not build {arch} initramfs");
}
