#!/usr/bin/env python3
"""Build Vim's tiny, terminal-only editor with a private static ncurses."""
import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from tools.download import Source, prepare_sources

SOURCES = {
    "vim": Source(
        "vim.tar.gz",
        "https://github.com/vim/vim/archive/refs/tags/v9.1.1590.tar.gz",
        "3c5d39918f5b01106041ab00d52f30068dd457ab4a52a438d002270440688839",
    ),
    "ncurses": Source(
        "ncurses.tar.gz",
        "https://invisible-island.net/archives/ncurses/ncurses-6.6.tar.gz",
        "355b4cbbed880b0381a04c46617b7656e362585d52e9cf84a67e2009b749ff11",
    ),
}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--context", required=True, type=Path)
    context = json.loads(parser.parse_args().context.read_text())
    root, work = Path(context["user_root"]), Path(context["work_dir"])
    downloads = root / "build/downloads/vim"
    trees = prepare_sources(context, downloads, SOURCES)
    vim, ncurses = trees["vim"], trees["ncurses"]

    cross = context["cross_compile"]
    env = os.environ.copy()
    env.update(CC=f"{cross}gcc", AR=f"{cross}ar", RANLIB=f"{cross}ranlib",
               CFLAGS=" ".join(context["cflags"] + ["-O2"]), LDFLAGS="-static")
    host = f"--host={context['triple']}"
    jobs = f"-j{context['jobs']}"
    prefix = work / "prefix"
    subprocess.run(["./configure", host, f"--prefix={prefix}", "--without-shared",
                    "--without-debug", "--without-ada", "--enable-widec", "--without-cxx-binding"],
                   cwd=ncurses, env=env, check=True)
    subprocess.run(["make", jobs], cwd=ncurses, env=env, check=True)
    # Vim consumes the headers and static archive from this private prefix.
    subprocess.run(["make", "install.libs"], cwd=ncurses, env=env, check=True)

    vim_env = dict(env, CPPFLAGS=f"-I{prefix / 'include/ncursesw'}",
                   LDFLAGS=f"-static -L{prefix / 'lib'}")
    subprocess.run(["./configure", host, "--prefix=/usr", "--with-features=tiny",
                    "--enable-gui=no", "--without-x", "--disable-nls", "--disable-cscope",
                    "--with-tlib=ncursesw"], cwd=vim, env=vim_env, check=True)
    subprocess.run(["make", jobs], cwd=vim, env=vim_env, check=True)
    subprocess.run(["make", "install", f"DESTDIR={context['destdir']}", f"STRIP={cross}strip"],
                   cwd=vim, env=vim_env, check=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
