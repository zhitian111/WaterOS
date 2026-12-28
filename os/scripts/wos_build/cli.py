"""WaterOS 开发入口。无参数进入菜单，plan 和 --dry-run 不执行任何构建。"""
import argparse
import json
from pathlib import Path
import shlex
import subprocess
import sys

from . import config
from .execute import display, execute
from .plan import ACTIONS, BUILD, TEST, make_plan
from .platforms import boards


def names(value):
    return value.replace(",", " ").split()


def parser():
    p = argparse.ArgumentParser(prog="wos", description=__doc__, allow_abbrev=False)
    p.add_argument("command", nargs="?", choices=("plan", "configure", "menu", *ACTIONS))
    p.add_argument("part", nargs="?", help=f"build 选择 {', '.join(BUILD)}，test 选择 {', '.join(TEST)}")
    p.add_argument("--action", choices=ACTIONS, help="plan 要预览的操作，默认 build")
    p.add_argument("--config", type=Path, help="显式 TOML 路径，替代本地配置")
    p.add_argument("--no-local", action="store_true", help="不自动加载 configs/local.toml")
    p.add_argument("--preset", choices=config.presets(), help="使用项目预设，忽略自动加载的本地配置")
    p.add_argument("--save", type=Path, help="将有效配置保存为 TOML")
    p.add_argument("--dry-run", action="store_true", help="仅打印计划")
    p.add_argument("--json", action="store_true", help="仅输出 JSON 计划")
    p.add_argument("--case", action="append", default=[], help="test qemu 可多次指定回归用例")
    def field(flag, key, **kwargs):
        if kwargs.get("action") != argparse.BooleanOptionalAction:
            kwargs.update(choices=config.OPTIONS.get(key), metavar=key.split(".")[-1].upper())
        p.add_argument(flag, dest=key, default=argparse.SUPPRESS, **kwargs)

    p.add_argument("--board", dest="platform.board", choices=boards(), default=argparse.SUPPRESS)
    field("--profile", "kernel.profile", help="release 或 gdb")
    field("--heap", "kernel.heap", help="tlsf 或 linked-list")
    field("--features", "kernel.features", type=names, help="用逗号分隔，替换顶层内核特性")
    field("--faults", "kernel.faults", action=argparse.BooleanOptionalAction)
    field("--packages", "user.packages", type=names, help="逗号分隔的软件包、包组合或 all")
    field("--exclude", "user.exclude", type=names)
    field("--jobs", "user.jobs", type=int)
    field("--format", "filesystem.format", help="auto、ext4 或 disk")
    field("--size", "filesystem.size", help="auto 或 MiB")
    field("--partition", "filesystem.partition", help="gpt 或 mbr")
    field("--extra-image", "filesystem.extra_images", action="append", help="附加裸文件系统，可重复")
    field("--initramfs", "boot.initramfs", help="embedded 或预制 newc 路径")
    field("--mode", "boot.mode", help="auto、shell 或 run")
    field("--program", "boot.program", help="default 或 nanox")
    field("--script", "boot.script", help="客体内绝对路径，配合 --mode run")
    field("--shell", "boot.shell", help="客体 Shell 的绝对路径")
    field("--sdcard", "boot.disk", help="built、none、contest 或现有磁盘路径")
    field("--stage", "boot.profile", help="比赛镜像名 pre 或 final，不改变 Cargo 特性")
    field("--initrd", "boot.initrd", help="QEMU 外部 newc，不替换编译时内嵌归档")
    field("--smp", "qemu.cpus", type=int)
    field("--memory", "qemu.memory", help="例如 8G")
    field("--graphics", "qemu.graphics", help="auto、on 或 off")
    field("--display", "qemu.display", help="auto、gtk、sdl、cocoa 或 none")
    field("--port", "qemu.port", type=int)
    field("--offline", "build.offline", action=argparse.BooleanOptionalAction,
          help="关闭 Cargo、rustup 和用户包下载")
    return p


def replay(settings, action, part):
    """按 CLI 选项名生成可复用的命令，不依赖这台机器保存的 local.toml。"""
    tokens = ["./wos", action]
    if part != "all":
        tokens.append(part)
    tokens.append("--no-local")
    for option in parser()._actions:
        if "." not in option.dest:
            continue
        section, key = option.dest.split(".")
        value = settings[section][key]
        if value == config.DEFAULTS[section][key]:
            continue
        flag = option.option_strings[0]
        if type(value) is bool:
            tokens.append(flag if value else "--no-" + flag[2:])
        elif option.dest == "filesystem.extra_images":
            for path in value:
                tokens += [flag, path]
        else:
            tokens += [flag, ",".join(value) if isinstance(value, list) else str(value)]
    return shlex.join(tokens)


def main():
    try:
        args = parser().parse_args()
        patch = {}
        for name, value in vars(args).items():
            if "." in name:
                section, key = name.split(".")
                patch.setdefault(section, {})[key] = value
        settings = config.load(args.preset, args.config, patch, args.no_local)
        command = args.command or ("menu" if len(sys.argv) == 1 else "plan")
        if command == "menu" or (command == "configure" and len(sys.argv) == 2 and sys.stdin.isatty()):
            if args.json or args.dry_run or args.save or args.action or args.part or args.case:
                raise ValueError("交互模式请直接选择任务、预览与保存")
            from .menu import menu
            return menu(settings)
        if args.save and (command != "configure" or args.json or args.dry_run):
            raise ValueError("仅 configure 可以保存文件，不能同时指定预览")
        if args.action and command != "plan":
            raise ValueError("--action 仅供 plan 使用")
        action = args.action or ("build" if command in ("plan", "configure") else command)
        if command == "plan" and args.part in ACTIONS and not args.action:
            action, args.part = args.part, None
        plan = make_plan(settings, action, args.part or "all", args.case)
        preview = args.json or args.dry_run or command == "plan"
        if args.json:
            print(json.dumps(plan, indent=2, ensure_ascii=False))
        else:
            display(plan)
        if command == "configure" and not preview:
            target = args.save or config.LOCAL
            config.save(settings, target)
            print(f"[wos] 已保存 {target}")
        if not preview and command != "configure":
            execute(plan)
        return 0
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        print(f"[wos] {exc}", file=sys.stderr)
        return 1
    except (KeyboardInterrupt, EOFError):
        print("\n[wos] 已取消", file=sys.stderr)
        return 130
