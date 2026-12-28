"""面向串口和普通终端的逐项配置器。菜单只编辑数据，不组装编译命令。"""
from copy import deepcopy
from pathlib import Path
import subprocess

from . import config, kernel
from .execute import display, execute
from .plan import make_plan, userland
from .platforms import USER, boards, board_named, read

SECTIONS = {
    "kernel": ("内核", {"profile": "编译配置", "heap": "堆", "features": "附加特性",
                      "faults": "GDB 故障注入"}),
    "user": ("用户空间", {"packages": "软件包", "exclude": "排除包", "jobs": "并发度（0 自动）"}),
    "filesystem": ("文件系统", {"format": "镜像格式", "size": "大小（MiB 或 auto）",
                             "partition": "分区表", "extra_images": "附加裸分区路径"}),
    "boot": ("启动", {"mode": "模式", "script": "客体脚本", "shell": "客体 Shell",
                     "program": "运行需求", "disk": "磁盘（built / none / contest / 路径）",
                     "profile": "比赛盘", "initramfs": "内嵌归档（embedded / 路径）",
                     "initrd": "外部 newc 路径"}),
    "qemu": ("模拟器", {"cpus": "CPU 数", "memory": "内存", "graphics": "图形设备",
                      "display": "显示后端", "port": "调试端口"}),
    "build": ("构建选项", {"offline": "离线模式"}),
}


def pick(title, options, names=()):
    print(f"\n  {title}")
    for i, value in enumerate(options, 1):
        print(f"  {i:2}  {value}")
    v = input("  选编号或名称，回车返回 › ").strip()
    if not v:
        return None
    if v.isdecimal() and 1 <= int(v) <= len(options):
        return options[int(v) - 1]
    if v in names:
        return options[names.index(v)]
    if v in options:
        return v
    raise ValueError("选项无效")


def labels(section, key, board):
    if (section, key) == ("kernel", "features"):
        return kernel.extra_features()
    if section == "user" and key in ("packages", "exclude"):
        supported = [p.parent.name for p in sorted((USER / "packages").glob("*/package.toml"))
                     if board.arch in read(p)["package"]["architectures"]]
        return (["all"] if key == "packages" else []) + supported
    return []


def edit(data, section):
    title, fields = SECTIONS[section]
    values = data[section]
    while True:
        keys = list(fields)
        choices = [f"{fields[k]}    {values[k]}" for k in keys]
        item = pick(title, choices)
        if item is None:
            return
        key = keys[choices.index(item)]
        old = values[key]
        opts = config.OPTIONS.get(f"{section}.{key}")
        if opts:
            value = pick(fields[key], list(opts))
            if value is not None:
                values[key] = value
        elif type(old) is bool:
            values[key] = not old
        elif isinstance(old, list):
            options = labels(section, key, boards()[data["platform"]["board"]])
            if options:
                print("  " + "  ".join(f"{i}.{name}" for i, name in enumerate(options, 1)))
            v = input("  多选用逗号分隔，可输入名称或编号。输入 - 清空，回车保留 › ").strip()
            if v:
                items = [] if v == "-" else [x.strip() for x in v.split(",")]
                values[key] = [options[int(x)-1] if x.isdecimal() and 1 <= int(x) <= len(options)
                               else x for x in items]
        else:
            v = input(f"  {fields[key]}（回车保留，- 清空） › ").strip()
            if v:
                values[key] = int(v) if type(old) is int else "" if v == "-" else v


def menu(settings):
    from .cli import replay
    data = deepcopy(settings)
    board_named(data["platform"]["board"])
    targets = boards()
    while True:
        board = targets[data["platform"]["board"]]
        print(f"\n  WaterOS    {board.name}    /    {board.arch}")
        print("  1  平台     2  加载预设（保留平台）")
        for i, (section, (title, _)) in enumerate(SECTIONS.items(), 3):
            summary = "  ".join(f"{k}={v}" for k, v in data[section].items()
                                if v != "" and v != [])
            print(f"  {i}  {title}    {summary}")
        print("  l 加载 TOML    s 保存    p 预览    b 构建    c 检查    t 测试")
        print("  r 运行    d 调试    e 环境检查    q 退出")
        key = input("  › ").strip().lower()
        try:
            if key == "q":
                return 0
            if key == "1":
                names = [f"{name}  {v.name}" for name, v in targets.items()]
                selected = pick("平台", names, list(targets))
                if selected:
                    data["platform"]["board"] = selected.split()[0]
            elif key == "2":
                value = pick("预设", config.presets())
                if value:
                    data = config.load(value, overrides={"platform": data["platform"]})
            elif key in "345678" and len(key) == 1:
                edit(data, list(SECTIONS)[int(key)-3])
            elif key == "l":
                loaded = config.load(config=input("  文件路径 › ").strip() or config.LOCAL)
                config.validate(loaded)
                data = loaded
            elif key == "s":
                make_plan(data)
                path = Path(input(f"  保存位置（回车更新 {config.LOCAL.name}） › ").strip() or config.LOCAL)
                config.save(data, path)
                print("  已保存", path)
            elif key in ("p", "b", "c", "t", "r", "d", "e"):
                action = {"p": "build", "b": "build", "c": "check", "t": "test",
                          "r": "run", "d": "debug", "e": "doctor"}[key]
                part = "all"
                if key in ("b", "t"):
                    parts = list(configured_targets(action, board.qemu))
                    part = pick("选择任务", parts)
                    if part is None:
                        continue
                plan = make_plan(data, action, part)
                display(plan)
                print("\n  重放命令    " + replay(data, action, part))
                if key != "p" and input("  现在执行？[y/N] › ").strip().lower() in ("y", "yes"):
                    execute(plan)
            elif key:
                print("  未知选项")
        except (ValueError, OSError, subprocess.CalledProcessError) as exc:
            print(f"  [wos] {exc}")


def configured_targets(action, qemu):
    from .plan import BUILD, TEST
    if action == "build":
        return [p for p in BUILD if not (qemu and p == "disk")]
    return TEST if qemu else ("host", "user")
