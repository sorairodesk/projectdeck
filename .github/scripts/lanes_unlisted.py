#!/usr/bin/env python3
"""区画の表（docs/lanes.md）に載っていないファイルを一覧し、新しく増えたものだけで失敗にする。

使い方（リポジトリの直下で）:

    python3 .github/scripts/lanes_unlisted.py           # 確かめる（CI）
    python3 .github/scripts/lanes_unlisted.py --list    # 載っていないファイルをすべて出す
    python3 .github/scripts/lanes_unlisted.py --write   # 今の一覧で、許すファイルの一覧を書き直す

表の読み方は docs/lanes.md の「読み方」と各表の説明に合わせる。

- 表の行の「範囲」の列にある `...` を範囲として読む。見出しの「範囲（`crates/x/` から）」の
  `crates/x/` を、その表の範囲の頭に付ける。「（リポジトリの直下の）」が続くものと `crates/` で
  始まるものは、リポジトリの直下からの道のりのまま読む。
- `**` で終わる範囲は、そのフォルダの中をすべて含む。
- `x.rs` は、同じ名前のフォルダ `x/` の中も含む。
- deck-web では、`src/x.rs` を書くと対の `src/view/x.rs` も含む。
- deck-service の `tests/api/<名前>.rs` は、`src` の中に同じ名前のファイルが表にあれば含む。

「表にないファイルは core（web.shell）に入る」という決まりは使わない。その決まりはロックのための
既定で、新しいファイルは表に足すことになっているため（docs/lanes.md「読み方」）。

前からある載っていないファイルは .github/lanes-unlisted.txt に並べて許す。新しく足したファイルが表に
なければ失敗にする。直し方は、docs/lanes.md の表に足すこと（許す一覧に足すのは最後の手段）。
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

LANES = Path("docs/lanes.md")
ALLOWED = Path(".github/lanes-unlisted.txt")
ROOT_NOTE = "（リポジトリの直下の）"
WEB_BASE = "crates/deck-web/"
SERVICE_BASE = "crates/deck-service/"

TICK = re.compile(r"`([^`]+)`")


def cells(line: str) -> list[str]:
    return [c.strip() for c in line.strip().strip("|").split("|")]


def ranges(text: str) -> list[str]:
    """表の範囲の列から、リポジトリの直下からの道のりの範囲を取り出す。"""
    out: list[str] = []
    column = None
    base = ""
    for line in text.splitlines():
        if not line.startswith("|"):
            column = None
            continue
        row = cells(line)
        if column is None:
            # 見出しの行。「範囲」の列を探し、頭に付ける道のりを読む。
            column = next((i for i, c in enumerate(row) if c.startswith("範囲")), -1)
            if column >= 0:
                head = TICK.search(row[column])
                base = head.group(1) if head else ""
            continue
        if column < 0 or column >= len(row) or set(row[column]) <= set("-: "):
            continue
        cell = row[column]
        for match in TICK.finditer(cell):
            path = match.group(1)
            rooted = cell[match.end() :].startswith(ROOT_NOTE) or path.startswith("crates/")
            out.append(path if rooted else base + path)
    return out


def covered_by(path: str, entry: str) -> bool:
    if entry.endswith("/**"):
        return path.startswith(entry[:-2])
    if path == entry:
        return True
    if entry.endswith(".rs"):
        return path.startswith(entry[:-3] + "/")
    return False


def expand(entries: list[str]) -> list[str]:
    """読み方の決まりで含まれる範囲を足す。"""
    out = list(entries)
    for entry in entries:
        if entry.startswith(WEB_BASE + "src/") and entry.endswith(".rs"):
            rest = entry[len(WEB_BASE + "src/") :]
            if not rest.startswith("view/"):
                out.append(WEB_BASE + "src/view/" + rest)
    names = {
        Path(e).stem
        for e in entries
        if e.startswith(SERVICE_BASE + "src/") and e.endswith(".rs")
    }
    out += [f"{SERVICE_BASE}tests/api/{name}.rs" for name in sorted(names)]
    return out


def unlisted(files: list[str], entries: list[str]) -> list[str]:
    entries = expand(entries)
    return [f for f in files if not any(covered_by(f, e) for e in entries)]


def tracked() -> list[str]:
    out = subprocess.run(["git", "ls-files"], check=True, capture_output=True, text=True)
    return sorted(line for line in out.stdout.splitlines() if line)


def read_allowed() -> set[str]:
    if not ALLOWED.exists():
        return set()
    lines = ALLOWED.read_text(encoding="utf-8").splitlines()
    return {line.strip() for line in lines if line.strip() and not line.startswith("#")}


def write_allowed(paths: list[str]) -> None:
    head = (
        "# 区画の表（docs/lanes.md）に載っていないが、前からあるので許すファイル。\n"
        "# .github/scripts/lanes_unlisted.py が読む。表に足したら、ここから消す\n"
        "# （--write で書き直せる）。新しいファイルは、ここではなく表に足す。\n"
    )
    ALLOWED.write_text(head + "".join(p + "\n" for p in paths), encoding="utf-8")


def main(args: list[str]) -> int:
    missing = unlisted(tracked(), ranges(LANES.read_text(encoding="utf-8")))
    if "--list" in args:
        print("\n".join(missing))
        return 0
    if "--write" in args:
        write_allowed(missing)
        print(f"{ALLOWED} を書き直しました（{len(missing)} 件）。")
        return 0
    allowed = read_allowed()
    new = [p for p in missing if p not in allowed]
    gone = sorted(allowed - set(missing))
    print(f"区画の表に載っていないファイル: {len(missing)} 件（前からあるもの {len(missing) - len(new)} 件）")
    if gone:
        print(f"\n表に載ったか、なくなったので、{ALLOWED} から消せるもの（失敗にはしません）:")
        for path in gone:
            print(f"  {path}")
    if new:
        print(f"\n新しく足したが、{LANES} の表に載っていないファイル:")
        for path in new:
            print(f"  {path}")
        print(
            f"\n{LANES} の表の、そのファイルが入る区画の範囲に足してください。"
            "\n（どうしても表に載せないものだけ、"
            f"{ALLOWED} に足します。）"
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
