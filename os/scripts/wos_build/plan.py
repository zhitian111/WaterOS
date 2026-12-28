"""同一份计划用于终端、JSON 和实际执行。只读取声明，不探测工具、不写缓存。"""
from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import sys

from . import config, kernel
from .platforms import ROOT, OS, USER

sys.path.insert(0, str(USER))
from tools import userland

BUILD = ("all", "kernel", "initramfs", "user", "image", "disk")
TEST = ("all", "host", "user", "qemu", "boot")
ACTIONS = ("build", "check", "run", "boot", "debug", "test", "doctor", "setup", "clean")


def location(data, board):
    # 产物地址与镜像配置有关，切换并发度、离线策略或 QEMU 核数不产生新副本。
    identity = {k: deepcopy(data[k]) for k in ("platform", "kernel", "user", "boot", "filesystem")}
    identity["user"].pop("jobs")
    for k in ("disk", "initrd", "profile"):
        identity["boot"].pop(k)
    identity["user_cflags"] = kernel.user_flags(board)
    key = hashlib.sha256(json.dumps(identity, sort_keys=True).encode()).hexdigest()[:16]
    return ROOT / "out" / board.id / key


def select_packages(board, user, nanox):
    requested = userland.parse_package_names(",".join(user["packages"]), board.arch)
    if nanox:
        requested = tuple(dict.fromkeys((*requested, "microwindows")))
    for excluded in user["exclude"]:
        if not (USER / "packages" / excluded / "package.toml").is_file():
            raise ValueError(f"排除列表中的包不存在 {excluded}")
    kept, skipped = userland.exclude_packages(requested, tuple(user["exclude"]), board.arch)
    packages = userland.plan_packages(kept, board.arch)
    installed = [p.name for p in packages.install_order]
    if nanox and "microwindows" not in installed:
        raise ValueError("运行 Nano-X 不能排除 microwindows 或它的依赖")
    return {"selected": list(kept), "excluded": skipped,
            "build": [p.name for p in packages.build_order], "install": installed,
            "optional": {p.name: list(p.optional_dependencies) for p in packages.install_order
                         if p.optional_dependencies}}


def absolute(value):
    return str((ROOT / value).absolute())


def disk_path(boot, board, out):
    disk = boot["disk"]
    if disk == "built":
        return str(out / "rootfs.ext4")
    if disk == "none":
        return "none"
    if disk == "contest":
        suffix = "-pub" if boot["profile"] == "final" else ""
        return str(OS / f"sdcard-{board.arch}{suffix}.img")
    if not disk:
        raise ValueError("请提供磁盘路径或选择 built、none、contest")
    return absolute(disk)


def select_graphics(data, board, notes):
    k, boot, q = data["kernel"], data["boot"], data["qemu"]
    nanox = boot["program"] == "nanox"
    if nanox:
        if not board.qemu or q["graphics"] == "off" or boot["disk"] == "none":
            raise ValueError("Nano-X 需要 QEMU 图形设备和装有 Microwindows 的根文件系统")
        if boot["mode"] == "run":
            raise ValueError("Nano-X 预设需要 shell，不能同时指定客体脚本")
        boot["mode"] = "shell"
        if "user-graphics" not in k["features"]:
            k["features"].append("user-graphics")
        notes.append("Nano-X 需要用户态显示和输入设备。进入串口 Shell 后执行 start-nanox。")
    graphics = bool({"gui", "display-demo", "user-graphics"} & set(k["features"]))
    if q["graphics"] == "off" and graphics:
        raise ValueError("当前内核图形功能要求 QEMU 图形设备")
    graphics = graphics or q["graphics"] == "on"
    return graphics


def staging(board, out):
    build_id = f"{board.id}-{out.name}"
    stage, manifest = userland.install.staging_paths(USER / "build", board.arch, build_id)
    return build_id, stage, manifest


def rootfs_steps(step, outputs, board, data, out, packages, part, disk):
    arch, fs = board.arch, data["filesystem"]
    image, kit = out / "rootfs.ext4", out / "boot"
    build_id, stage, manifest = staging(board, out)
    jobs = job_args(data["user"])
    outputs.update(staging=str(stage), manifest=str(manifest))
    only_stage = part == "user"
    args = ["python3", "-B", "tools/userland.py", "build" if only_stage else "image",
            "--arch", arch, "--packages", ",".join(packages["selected"]), *jobs]
    if not only_stage:
        outputs["rootfs"] = str(image)
        args += ["--output", image, "--image-size-mb", fs["size"]]
        if fs["extra_images"] and not disk:
            raise ValueError("附加文件系统只适用于实体板整盘")
    if disk:
        layout = board.layout
        rel = Path("..") / out.relative_to(ROOT)
        elf = rel / "kernel/wateros"
        if layout == "vf2":
            assets = ["jh7110_bootdir", f"VF2_KERNEL={elf}", f"VF2_BOOT_DIR={rel}/boot"]
        else:
            assets = ["la2k_bootdir", f"LA2K_KERNEL={elf}", f"LA2K_BOOT_DIR={rel}/boot",
                      f"LA2K_DTB_FILE={rel}/loongson2k1000.dtb"]
        step("boot-assets", OS, ["make", *assets])
        outputs.update(boot=str(kit), disk=str(image.with_suffix(".img")))
        args += ["--disk", "--partition-table", fs["partition"], "--boot-dir", kit,
                 "--boot-layout", layout, "--boot-size-mb", str(board.boot_size_mb)]
        limit = 0 if layout == "vf2" else 2
        if fs["partition"] == "mbr" and len(fs["extra_images"]) > limit:
            raise ValueError("附加镜像超过 MBR 主分区上限，请使用 GPT")
        for path in fs["extra_images"]:
            args += ["--filesystem-image", absolute(path)]
    step("rootfs", USER, args, {"WATEROS_USER_BUILD_ID": build_id})


def launch_step(step, action, board, data, out, graphics, notes):
    arch, boot, q = board.arch, data["boot"], data["qemu"]
    kernel_dir = out / "kernel"
    nanox = boot["program"] == "nanox"
    runtime = {"WOS_KERNEL": str(kernel_dir / "wateros"), "WOS_INITRD": absolute(boot["initrd"])
               if boot["initrd"] else "", "WOS_SDCARD": disk_path(boot, board, out),
               "WOS_QEMU_SNAPSHOT": "1", "WOS_WRITE_DISK": "0",
               "WOS_GRAPHICS": str(int(graphics)), "WOS_QEMU_DISPLAY": q["display"],
               "WOS_SMP": str(q["cpus"]), "WOS_QEMU_MEM": q["memory"]}
    if nanox and boot["disk"] != "built":
        notes.append("外部镜像的 Nano-X 安装状态需在客体内核对。")
    if action == "debug":
        args = ["scripts/debug/wateros_debug.py", "run", f"{arch}-{boot['profile']}",
                "--kernel", runtime["WOS_KERNEL"], "--smp", str(q["cpus"]), "--port", str(q["port"])]
    else:
        args = ["scripts/run/qemu_run.py", "--arch", arch, "--profile", boot["profile"]]
    step(action, OS, ["python3", "-B", *args], runtime)


def job_args(user):
    return ["--jobs", str(user["jobs"])] if user["jobs"] else []


def make_plan(settings, action="build", part="all", cases=()):
    data = deepcopy(settings)
    board = config.validate(data)
    arch = board.arch
    if action not in ACTIONS or part not in (TEST if action == "test" else BUILD if action == "build" else ("all",)):
        raise ValueError(f"不支持的操作 {action} {part}")
    if cases and (action != "test" or part not in ("all", "qemu")):
        raise ValueError("--case 仅用于 test 或 test qemu")
    available = {p.stem for p in (OS / "scripts/testing/kernel_design").glob("*.c")}
    if set(cases) - available:
        raise ValueError(f"未知测试用例，可选 {', '.join(sorted(available))}")
    k, boot, q = data["kernel"], data["boot"], data["qemu"]
    user, fs = data["user"], data["filesystem"]
    launching = action in ("run", "debug", "boot")
    guest_test = action == "test" and part in ("all", "boot", "qemu")
    if (launching or guest_test) and not board.qemu:
        raise ValueError("QEMU 运行、调试和客体测试只接受虚拟平台。实体板请选择 build disk 或 test host")
    if action == "build" and part == "disk" and board.qemu:
        raise ValueError("QEMU 使用裸 EXT4，请选择 build image")
    if action == "debug":
        k["profile"] = "gdb"
    notes, steps = [], []
    graphics = select_graphics(data, board, notes)
    archive_key = f"WATEROS_INITRAMFS_{arch.upper()}"
    if boot["initramfs"] == "embedded" and os.environ.get(archive_key):
        boot["initramfs"] = absolute(os.environ[archive_key])
        notes.append(f"使用环境变量 {archive_key} 指定的预制归档")
    out = location(data, board)
    effective_boot = boot
    if guest_test:
        # 测试盘由用例管理，诊断 shell 不能接管 PID 1。
        effective_boot = dict(boot, mode="auto", script="", shell="")
        notes.append("客体回归使用 auto 内核和临时快照盘，不启动预设的 Shell 或工作负载。")
    kernel_dir = out / ("test" if guest_test else "kernel")
    disk = action == "build" and (part == "disk" or (part == "all" and
           (fs["format"] == "disk" or (fs["format"] == "auto" and not board.qemu))))
    need_root = ((action == "build" and part in ("user", "image", "all", "disk"))
                 or (action in ("run", "debug") and boot["disk"] == "built"))
    need_kernel = (action == "build" and (part in ("all", "kernel") or disk)
                   or action in ("check", "run", "debug") or guest_test)
    check = action == "check"
    cmd, env = kernel.cargo(board, "check" if check else "build", k, effective_boot,
                            None if check else kernel_dir)
    if not boot["initramfs"]:
        raise ValueError("内嵌归档要求 embedded 或 newc 路径")
    if boot["initramfs"] != "embedded":
        env[archive_key] = absolute(boot["initramfs"])
    try:
        abi = userland.load_architecture(arch, discover=False)
        packages = select_packages(board, user, boot["program"] == "nanox")
    except userland.UserlandError as exc:
        raise ValueError(str(exc)) from exc
    common = {"WATEROS_USER_CFLAGS": kernel.user_flags(board)}
    if data["build"]["offline"] or os.getenv("WOS_OFFLINE") == "1":
        common.update(CARGO_NET_OFFLINE="true", RUSTUP_AUTO_INSTALL="0", WOS_OFFLINE="1")
        if action == "setup":
            raise ValueError("离线模式不允许安装工具链，请使用 doctor")
    outputs, cleanup = {}, []
    if action == "clean":
        _, stage, manifest = staging(board, out)
        cleanup = [str(stage.parent), str(manifest), str(out)]

    def step(name, cwd, argv, variables=None):
        steps.append({"name": name, "cwd": str(cwd.relative_to(ROOT)),
                      "argv": list(map(str, argv)), "env": {**common, **(variables or {})}})

    if action in ("doctor", "setup"):
        args = ["make", "setup" if action == "setup" else "doctor-build", f"ARCH={arch}"]
        if not board.qemu:
            args.append(f"WOS_BOARD={board.id}")
        step(action, OS, args)
    if action == "test" and part in ("host", "all"):
        step("host", OS, ["make", "test-host"], {"WATEROS_USER_CFLAGS": ""})
    if action == "test" and part in ("user", "all"):
        step("user-tests", USER, ["make", "test"], {"WATEROS_USER_CFLAGS": ""})
    if need_kernel:
        step("kernel", OS, cmd, env)
        if not check:
            outputs["kernel"] = str(kernel_dir / "wateros")
    if action == "build" and part == "initramfs":
        outputs["initramfs"] = str(out / "initramfs.cpio")
        step("initramfs", USER, ["python3", "-B", "tools/initramfs.py", "--arch", arch,
                                  "--output", outputs["initramfs"], *job_args(user)])
    if need_root:
        rootfs_steps(step, outputs, board, data, out, packages, part, disk)
    if launching:
        launch_step(step, action, board, data, out, graphics, notes)
    if guest_test:
        for suite, script in (("qemu", "kernel_design_smoke"), ("boot", "initramfs_smoke")):
            if part in (suite, "all"):
                args = ["python3", "-B", f"scripts/testing/{script}.py", "--arch", arch, "--smp",
                        str(q["cpus"]), "--kernel", outputs["kernel"]]
                if suite == "qemu":
                    for case in cases:
                        args.extend(["--case", case])
                step(suite, OS, args, {"WOS_QEMU_HOSTFWD": ""})
    return {"action": action, "part": part, "config": data, "board": board.name, "arch": arch,
            "kernel_target": board.target, "user_target": abi.triple, "cflags": list(abi.cflags)
            + [flag for flag in board.user_cflags if flag not in abi.cflags],
            "features": cmd[cmd.index("--features") + 1].split(","), "packages": packages,
            "directory": str(out), "outputs": outputs, "cleanup": cleanup, "notes": notes, "steps": steps}
