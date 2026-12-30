#!/usr/bin/env python3
"""固定した版の Claude Code を取り込み、実行ファイルの道のりを出す（#206）。

版とハッシュは crates/deck-agent/contract/claude-code.json。ハッシュが違えば何も展開せずに落ちる。
npm の配布物を直に読むので、導入のスクリプトは動かない。鍵もログインも要らない。

使い方: python3 .github/scripts/fetch_claude.py <置き場所のフォルダ>
"""

from __future__ import annotations

import base64
import hashlib
import io
import json
import sys
import tarfile
import urllib.request
from pathlib import Path

PIN = Path(__file__).resolve().parents[2] / "crates/deck-agent/contract/claude-code.json"
# 配布物の中の本体。
MEMBER = "package/claude"


def url(pin: dict) -> str:
    package = pin["package"]
    return f"https://registry.npmjs.org/{package}/-/{package.split('/')[-1]}-{pin['version']}.tgz"


def unpack(archive: bytes, integrity: str, dest: Path) -> Path:
    """ハッシュを確かめてから、本体だけを dest に書く。"""
    seen = "sha512-" + base64.b64encode(hashlib.sha512(archive).digest()).decode()
    if seen != integrity:
        raise ValueError(f"ハッシュが違う（固定 {integrity}、取り込んだもの {seen}）")
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
        member = tar.getmember(MEMBER)
        if not member.isfile():
            raise ValueError(f"{MEMBER} が通常のファイルでない")
        body = tar.extractfile(member).read()
    dest.mkdir(parents=True, exist_ok=True)
    binary = dest / "claude"
    binary.write_bytes(body)
    binary.chmod(0o755)
    return binary


def main(argv: list[str]) -> int:
    if len(argv) != 1:
        print("使い方: fetch_claude.py <置き場所のフォルダ>", file=sys.stderr)
        return 2
    pin = json.loads(PIN.read_text(encoding="utf-8"))
    with urllib.request.urlopen(url(pin), timeout=300) as response:
        archive = response.read()
    print(unpack(archive, pin["integrity"], Path(argv[0]).resolve()))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
