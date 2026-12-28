#!/usr/bin/env python3
"""Build a statically linked GNU bash for the target architecture."""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from tools.download import Source, prepare_sources

SOURCES = {
    "bash": Source(
        "bash-5.2.37.tar.gz",
        "https://ftp.gnu.org/gnu/bash/bash-5.2.37.tar.gz",
        "9599b22ecd1d5787ad7d3b7bf0c59f312b3396d1e281175dd1f8a4014da621ff",
    ),
}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--context", required=True, type=Path)
    context = json.loads(parser.parse_args().context.read_text(encoding="utf-8"))
    downloads = Path(context["user_root"]) / "build/downloads"
    work = prepare_sources(context, downloads, SOURCES)["bash"]
    cross = context["cross_compile"]
    env = os.environ.copy()
    env.update(CC=f"{cross}gcc", AR=f"{cross}ar", RANLIB=f"{cross}ranlib",
               CFLAGS=" ".join(context["cflags"] + ["-O2", "-std=gnu89"]), LDFLAGS="-static")
    if context["arch"] == "la":
        # Bash assumes "yes" when its configure probe cannot run on the host.
        # Static glibc also defines getenv, so this target needs the libc version.
        env["bash_cv_getenv_redef"] = "no"
    destination = Path(context["destdir"])
    (destination / "usr").mkdir(parents=True, exist_ok=True)
    subprocess.run(["./configure", f"--host={context['triple']}", "--prefix=/usr",
                    "--disable-nls", "--without-bash-malloc", "--disable-readline",
                    "--enable-static-link"], cwd=work, env=env, check=True)
    # GCC 15 defaults reject empty parameter lists in Bash's K&R host helpers.
    subprocess.run(["make", f"-j{context['jobs']}", "CC_FOR_BUILD=gcc -std=gnu89"],
                   cwd=work, env=env, check=True)
    subprocess.run(["make", "install", f"DESTDIR={destination}"], cwd=work, env=env, check=True)
    (destination / "usr/bin/bash").chmod(0o755)
    (destination / "bin").mkdir(exist_ok=True)
    (destination / "bin/bash").symlink_to("../usr/bin/bash")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
