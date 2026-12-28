"""只执行已解析的 argv。相同配置共用锁，互异配置共享 Cargo 和包缓存。"""
import fcntl
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess

from .kernel import build_env
from .platforms import ROOT, USER


def display(plan):
    print(f"WaterOS   {plan['board']}   ·   {plan['action']} {plan['part']}")
    print("  内核   ", plan["kernel_target"], "  ", ", ".join(plan["features"]))
    print("  用户态 ", plan["user_target"], " ".join(plan["cflags"]))
    print("  构建包 ", " → ".join(plan["packages"]["build"]))
    print("  安装包 ", ", ".join(plan["packages"]["install"]))
    for package, blockers in plan["packages"]["excluded"].items():
        print(f"  排除    {package}  因为 {', '.join(blockers)}")
    for note in plan["notes"]:
        print("  ·", note)
    print("  目录   ", plan["directory"])
    for path in plan["cleanup"]:
        print("  清理   ", path)
    for i, step in enumerate(plan["steps"], 1):
        env = [f"{key}={value}" for key, value in step["env"].items() if value]
        print(f"  {i}. [{step['cwd']}] {shlex.join([*env, *step['argv']])}")


def run_steps(plan):
    for step in plan["steps"]:
        if "WOS_KERNEL" in step["env"]:
            for key in ("WOS_KERNEL", "WOS_SDCARD", "WOS_INITRD"):
                path = step["env"][key]
                if not path or (key == "WOS_SDCARD" and path == "none"):
                    continue
                if not Path(path).is_file():
                    raise ValueError(f"{key} 文件不存在 {path}，请检查路径或先运行同配置的 build")
        print(f"[wos] {step['name']}  {shlex.join(step['argv'])}", flush=True)
        env = {**os.environ, **build_env(step["env"])}
        # 防止父 Make 将命令行变量再次传播给板级打包和客体测试。
        for key in ("MAKEFLAGS", "MAKEOVERRIDES", "MFLAGS", "WOS_BOARD"):
            env.pop(key, None)
        subprocess.run(step["argv"], cwd=ROOT / step["cwd"], env=env, check=True)


def execute(plan):
    action = plan["action"]
    if not plan["outputs"] and action not in ("clean", "boot"):
        return run_steps(plan)
    out = Path(plan["directory"])
    if out.resolve() != out or out.parent.parent != ROOT / "out":
        raise ValueError("拒绝通过符号链接写入或清理产物")
    if action == "clean" and not out.exists():
        print(f"[wos] 当前配置没有产物 {out}")
        return
    if action == "boot" and not out.exists():
        raise ValueError(f"未找到 {out}，请先运行同配置的 build")
    out.parent.mkdir(parents=True, exist_ok=True)
    with (out.parent / f".{out.name}.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        marker = out / ".wos"
        if out.exists() and (marker.is_symlink() or not marker.is_file() or marker.read_text() != out.name):
            raise ValueError(f"拒绝覆盖非 wos 管理的目录 {out}")
        if action == "boot":
            return run_steps(plan)
        if action == "clean" and not out.exists():
            return
        paths = list(map(Path, plan["cleanup"] or plan["outputs"].values()))
        for path in [*paths, out / "plan.json"]:
            if path.resolve() != path or not (
                path.is_relative_to(out) or path.is_relative_to(USER / "build")
            ):
                raise ValueError(f"拒绝操作非受管路径 {path}")
        if action == "clean":
            for path in paths:
                if path.is_dir():
                    shutil.rmtree(path)
                else:
                    path.unlink(missing_ok=True)
            print(f"[wos] 已清理 {out}，保留共享编译和包缓存")
            return
        out.mkdir(exist_ok=True)
        marker.write_text(out.name)
        (out / "plan.json").write_text(json.dumps(plan, indent=2, ensure_ascii=False) + "\n")
        run_steps(plan)
        for kind, path in plan["outputs"].items():
            if not Path(path).exists():
                raise ValueError(f"{kind} 缺少预期产物 {path}")
            print(f"[wos] {kind}  {path}")
