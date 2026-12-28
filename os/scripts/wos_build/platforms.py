"""板卡清单关联裸机目标与用户 ABI。Cargo 和用户包仍各自管理依赖。"""
from dataclasses import dataclass
from pathlib import Path
import tomllib

OS = Path(__file__).resolve().parents[2]
ROOT = OS.parent
USER = ROOT / "user"
CONFIGS = ROOT / "configs"
TARGETS = {"rv": "riscv64gc-unknown-none-elf", "la": "loongarch64-unknown-none"}


def read(path):
    try:
        return tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise ValueError(f"无法读取 {path}，{exc}") from exc


@dataclass(frozen=True)
class Board:
    id: str
    name: str
    arch: str
    feature: str
    runner: str
    layout: str = ""
    boot_size_mb: int = 0
    rustflags: tuple[str, ...] = ()
    build_std: tuple[str, ...] = ()
    user_cflags: tuple[str, ...] = ()

    @property
    def target(self):
        return TARGETS[self.arch]

    @property
    def qemu(self):
        return self.runner == "qemu"


def boards():
    result = {}
    for path in sorted((CONFIGS / "platforms").glob("*.toml")):
        fields = read(path)
        try:
            for key in ("rustflags", "build_std", "user_cflags"):
                if key in fields:
                    fields[key] = tuple(fields[key])
            board = Board(path.stem, **fields)
        except TypeError as exc:
            raise ValueError(f"平台清单错误 {path}，{exc}") from exc
        if (board.arch not in TARGETS or board.runner not in {"qemu", "uboot"}
                or (not board.qemu and (board.layout not in ("vf2", "boot-root")
                                        or board.boot_size_mb <= 0))):
            raise ValueError(f"无效的平台配置 {path}")
        result[board.id] = board
    if not result:
        raise ValueError(f"未找到 {CONFIGS}/platforms/*.toml")
    return result


def board_named(name):
    options = boards()
    if name not in options:
        raise ValueError(f"未知平台 {name}，可选 {', '.join(options)}")
    return options[name]
