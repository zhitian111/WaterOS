#!/usr/bin/env python3
"""Build Git with HTTPS clone support and no optional scripting runtimes."""
import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from tools.download import Source, prepare_sources

SOURCES = {
    "git": Source(
        "git.tar.gz",
        "https://github.com/git/git/archive/refs/tags/v2.49.0.tar.gz",
        "1bfeeafc78036e78c7b422219473987a6fa79bfdc1da673fcf20e4901399e09f",
    ),
    "zlib": Source(
        "zlib.tar.gz",
        "https://github.com/madler/zlib/releases/download/v1.3.1/zlib-1.3.1.tar.gz",
        "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23",
    ),
    "openssl": Source(
        "openssl.tar.gz",
        "https://github.com/openssl/openssl/releases/download/openssl-3.3.2/openssl-3.3.2.tar.gz",
        "2e8a40b01979afe8be0bbfb3de5dc1c6709fedb46d6c89c10da114ab5fc3d281",
    ),
    "curl": Source(
        "curl.tar.xz",
        "https://curl.se/download/curl-8.10.1.tar.xz",
        "73a4b0e99596a09fa5924a4fb7e4b995a85fda0d18a2c02ab9cf134bebce04ee",
    ),
}


def run(command: list[str], cwd: Path, env: dict[str, str]) -> None:
    print("[git]", " ".join(command), flush=True)
    subprocess.run(command, cwd=cwd, env=env, check=True)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--context", required=True, type=Path)
    c = json.loads(parser.parse_args().context.read_text())
    root, work = Path(c["user_root"]), Path(c["work_dir"])
    downloads = root / "build/downloads/git"
    trees = prepare_sources(c, downloads, SOURCES)
    cross = c["cross_compile"]
    env = os.environ.copy()
    env.update(CC=cross + "gcc", AR=cross + "ar", RANLIB=cross + "ranlib",
               CFLAGS=" ".join(c["cflags"] + ["-O2"]), CPPFLAGS="", LDFLAGS="-static")
    prefix = work / "prefix"
    prefix.mkdir()
    run(["./configure", "--static", "--prefix=" + str(prefix)], trees["zlib"], env)
    run(["make", "-j" + str(c["jobs"])], trees["zlib"], env)
    run(["make", "install"], trees["zlib"], env)
    ssl_target = "linux64-riscv64" if c["arch"] == "rv" else "linux64-loongarch64"
    run(["./Configure", ssl_target, "no-shared", "no-tests", "no-apps",
         "--prefix=" + str(prefix)], trees["openssl"], env)
    run(["make", "-j" + str(c["jobs"])], trees["openssl"], env)
    run(["make", "install_sw"], trees["openssl"], env)
    curl_env = env.copy()
    curl_env["CPPFLAGS"] = "-I" + str(prefix / "include")
    curl_env["LDFLAGS"] = "-static -L" + str(prefix / "lib")
    run(["./configure", "--host=" + c["triple"], "--prefix=" + str(prefix),
         "--disable-shared", "--enable-static", "--with-openssl=" + str(prefix),
         "--with-zlib=" + str(prefix), "--without-libpsl", "--without-brotli",
         "--without-zstd", "--disable-ldap", "--disable-rtsp", "--disable-dict",
         "--disable-telnet", "--disable-tftp", "--disable-pop3", "--disable-imap",
         "--disable-smtp", "--disable-gopher", "--disable-mqtt", "--disable-manual",
         "--with-ca-bundle=/etc/ssl/certs/ca-certificates.crt"],
        trees["curl"], curl_env)
    run(["make", "-j" + str(c["jobs"])], trees["curl"], curl_env)
    run(["make", "install"], trees["curl"], curl_env)
    git_env = curl_env.copy()
    git_env.update(NO_GETTEXT="YesPlease", NO_PERL="YesPlease", NO_PYTHON="YesPlease",
                   NO_TCLTK="YesPlease", NO_INSTALL_HARDLINKS="YesPlease", CURL_CONFIG="",
                   CURL_LIBCURL="-lcurl -lssl -lcrypto -lz",
                   CURL_CFLAGS="-I" + str(prefix / "include"))
    # Git's Makefile assigns CC, AR and CFLAGS, so the environment is insufficient.
    target_machine = c["triple"].split("-", 1)[0]
    build_args = [f"CC={env['CC']}", f"AR={env['AR']}", f"CFLAGS={env['CFLAGS']}",
                  "uname_S=Linux", f"uname_M={target_machine}",
                  "prefix=/usr", "NO_INSTALL_HARDLINKS=YesPlease", "NO_GETTEXT=YesPlease",
                  "NO_PERL=YesPlease", "NO_PYTHON=YesPlease", "NO_TCLTK=YesPlease",
                  "NO_EXPAT=YesPlease", "LDFLAGS=-static -L" + str(prefix / "lib"),
                  f"CURL_CONFIG={prefix / 'bin/curl-config'}",
                  "CURL_LIBCURL=-lcurl -lssl -lcrypto -lz",
                  "CURL_CFLAGS=-I" + str(prefix / "include")]
    if c["arch"] == "rv":
        # The musl sysroot lacks REG_STARTEND. Use Git's bundled regex implementation.
        build_args.append("NO_REGEX=NeedsStartEnd")
    run(["make", "-j" + str(c["jobs"]), *build_args], trees["git"], git_env)
    run(["make", "install", "DESTDIR=" + str(Path(c["destdir"])), *build_args],
        trees["git"], git_env)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
