#!/bin/sh
# 兼容旧入口。只按项目清单处理 Rust，不修改全局默认项或系统软件包。
set -eu
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
exec python3 "$script_dir/environment.py" --rust-only --install "$@"
