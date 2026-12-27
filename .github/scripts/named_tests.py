#!/usr/bin/env python3
"""名前で絞った `cargo test` を走らせる前に、当たる試験が1つ以上あるかを確かめる（#1228）。

`cargo test` は、当たる試験が0件でも成功で終わる。試験のモジュールの名前を変える・移すと、CI は何も確かめないまま
緑になる。同じ絞り方に `--list` を足して数え、0件なら落とし、あればそのまま走らせる。

使い方: python3 .github/scripts/named_tests.py cargo test -p deck-service --test api --locked 名前
"""

from __future__ import annotations

import re
import subprocess
import sys

# `--list` が1件ごとに出す行。`0 tests, 0 benchmarks` のまとめや、測る試験（benchmark）は数えない。
TEST = re.compile(r"^\S.*: test$", re.MULTILINE)


def listing(command: list[str]) -> list[str]:
    """同じ絞り方で、試験を走らせずに名前だけを出すコマンド。"""
    return [*command, "--list"] if "--" in command else [*command, "--", "--list"]


def main(command: list[str]) -> int:
    if command[:2] != ["cargo", "test"]:
        print("::error::使い方: named_tests.py cargo test …", file=sys.stderr)
        return 2
    listed = subprocess.run(listing(command), stdout=subprocess.PIPE, text=True)
    if listed.returncode:
        print(listed.stdout, end="")
        print("::error::試験の一覧を出せない（上の出力を見る）", flush=True)
        return listed.returncode
    found = len(TEST.findall(listed.stdout))
    if not found:
        print(f"::error::当たる試験が0件（{' '.join(command)}）。試験の名前を変えた・移したなら、ワークフローの名前も直す。")
        return 1
    print(f"当たる試験: {found} 件", flush=True)
    return subprocess.run(command).returncode


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
