#!/usr/bin/env python3
"""Install the pinned Mozilla CA bundle distributed by curl."""

import argparse
import json
import shutil
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from tools.download import Source

BUNDLE = "cacert-2026-11-05.pem"
BUNDLE_SHA256 = "427c064216761a1e72a8b30f0d954d08cb6e4435a82091fb865afd20c8497285"
SOURCE = Source(BUNDLE, f"https://curl.se/ca/{BUNDLE}", BUNDLE_SHA256)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--context", required=True, type=Path)
    context = json.loads(parser.parse_args().context.read_text(encoding="utf-8"))
    source = SOURCE.fetch(Path(context["user_root"]) / "build/downloads/ca-certificates")
    target = Path(context["destdir"]) / "etc/ssl/certs/ca-certificates.crt"
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, target)


if __name__ == "__main__":
    main()
