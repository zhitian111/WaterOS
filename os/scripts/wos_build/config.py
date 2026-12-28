"""配置优先级、类型校验与保存。仅显式保存时写 TOML，不改 Cargo 清单。"""
from copy import deepcopy
import json
import os
from pathlib import Path
import re
import tempfile

from .platforms import CONFIGS, ROOT, board_named, read
from .kernel import HEAPS, MODES

LOCAL = CONFIGS / "local.toml"
DEFAULTS = {
    "platform": {"board": "qemu-rv"},
    "kernel": {"profile": "release", "heap": "tlsf", "features": [], "faults": False},
    "user": {"packages": ["busybox"], "exclude": [], "jobs": 0},
    "filesystem": {"format": "auto", "size": "auto", "partition": "gpt", "extra_images": []},
    "boot": {"initramfs": "embedded", "mode": "auto", "script": "", "shell": "",
             "program": "default", "disk": "built", "profile": "pre", "initrd": ""},
    "qemu": {"cpus": 2, "memory": "8G", "graphics": "auto", "display": "auto", "port": 1234},
    "build": {"offline": False},
}
OPTIONS = {
    "kernel.profile": ("release", "gdb"), "kernel.heap": HEAPS,
    "filesystem.format": ("auto", "ext4", "disk"), "filesystem.partition": ("gpt", "mbr"),
    "boot.mode": MODES, "boot.program": ("default", "nanox"),
    "boot.profile": ("pre", "final"), "qemu.graphics": ("auto", "on", "off"),
    "qemu.display": ("auto", "none", "sdl", "gtk", "cocoa"),
}


def presets():
    return sorted(p.stem for p in (CONFIGS / "presets").glob("*.toml"))


def merge(data, values):
    for section, group in values.items():
        if section not in DEFAULTS or not isinstance(group, dict):
            raise ValueError(f"未知配置表或格式错误 [{section}]")
        for key, value in group.items():
            name = f"{section}.{key}"
            if key not in DEFAULTS[section]:
                raise ValueError(f"未知配置项 {name}")
            if name == "filesystem.size" and type(value) is int:
                value = str(value)
            if type(value) is not type(DEFAULTS[section][key]):
                raise ValueError(f"{name} 类型错误，应为 {type(DEFAULTS[section][key]).__name__}")
            items = value if isinstance(value, list) else [value]
            for item in items:
                if isinstance(value, list) and (not isinstance(item, str) or not item.strip()):
                    raise ValueError(f"{name} 必须为非空字符串组成的数组")
                if isinstance(item, str) and any(ord(c) < 32 for c in item):
                    raise ValueError(f"{name} 不支持控制字符")
            if name in OPTIONS and value not in OPTIONS[name]:
                raise ValueError(f"{name} 无效，可选 {', '.join(OPTIONS[name])}")
            data[section][key] = value


def load(preset=None, config=None, overrides=None, no_local=False):
    data = deepcopy(DEFAULTS)
    if preset:
        if preset not in presets():
            raise ValueError(f"未知预设 {preset}")
        merge(data, read(CONFIGS / "presets" / f"{preset}.toml"))
    if config:
        merge(data, read(Path(config)))
    elif not preset and not no_local and LOCAL.exists():
        merge(data, read(LOCAL))
    merge(data, overrides or {})
    return data


def validate(data):
    merge(deepcopy(DEFAULTS), data)
    board = board_named(data["platform"]["board"])
    fs, qemu, user = data["filesystem"], data["qemu"], data["user"]
    if not 1 <= qemu["cpus"] <= 8 or not 1 <= qemu["port"] <= 65535:
        raise ValueError("QEMU 的核数范围为 1..8，调试端口范围为 1..65535")
    if not re.fullmatch(r"[1-9][0-9]*[MG]", qemu["memory"]):
        raise ValueError("内存格式示例 2048M 或 8G")
    if fs["size"] != "auto" and (
        not re.fullmatch("[1-9][0-9]*", fs["size"]) or int(fs["size"]) < 16
    ):
        raise ValueError("文件系统容量为 auto 或至少 16 MiB 的整数")
    if user["jobs"] < 0 or not user["packages"]:
        raise ValueError("需要至少一个用户包，jobs 为 0（自动）或正整数")
    for name in user["packages"] + user["exclude"]:
        if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.+-]*", name):
            raise ValueError(f"软件包名称无效 {name!r}")
    if fs["format"] == "disk" and board.qemu:
        raise ValueError("QEMU 开发入口挂载裸 EXT4，请选择 auto 或 ext4")
    if not board.qemu and qemu["graphics"] == "on":
        raise ValueError("实体板不使用 QEMU 图形设备")
    return board


def dump(data):
    return "\n\n".join(f"[{group}]\n" + "\n".join(
        f"{key} = {json.dumps(value, ensure_ascii=False)}" for key, value in fields.items()
    ) for group, fields in data.items()) + "\n"


def save(data, path):
    path = Path(path)
    if path.suffix != ".toml" or path.is_symlink():
        raise ValueError("请指定普通 .toml 文件")
    if path.exists() and path.resolve() != LOCAL.resolve():
        raise ValueError(f"自定义配置已存在，请另选文件名 {path}")
    path.parent.mkdir(exist_ok=True, parents=True)
    with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False, encoding="utf-8") as out:
        out.write(dump(data))
    os.replace(out.name, path)
