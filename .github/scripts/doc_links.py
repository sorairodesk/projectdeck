#!/usr/bin/env python3
"""文書のリンクの検査（CI の format の job で回す）。

リポジトリの Markdown（git が持つ *.md。評価の題材 evals/golden/ は除く）の中の、相対リンクと見出しへのリンク（`#…`）が切れていないかを
確かめる。http(s) などの外のリンクは見ない（ネットにつながず、速く終わるように）。

- `[文字](パス)`・`![文字](パス)` のパスが、リンクを書いたファイルからの相対で存在するか
- `#見出し` が、リンク先のファイルの見出しから GitHub と同じ決まりで作る名前にあるか
- コードの囲み（``` と `）の中は見ない

切れていたら、ファイル・行・リンクと直し方を出して 1 で終わる。

使い方: python3 .github/scripts/doc_links.py [ファイル...]（省くと git が持つ *.md 全部）
"""

from __future__ import annotations

import difflib
import re
import subprocess
import sys
import unicodedata
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[2]

LINK = re.compile(r"!?\[(?:[^\[\]]|\[[^\[\]]*\])*\]\(\s*<?([^)\s>]+)>?(?:\s+\"[^\"]*\")?\s*\)")
HEADING = re.compile(r"^ {0,3}(#{1,6})\s+(.*?)\s*#*\s*$")
FENCE = re.compile(r"^ {0,3}(`{3,}|~{3,})")
# 評価の題材（evals/golden の repo）は、試す側が直す前の壊れた状態を含みうるので見ない。
SKIP = ("evals/golden/",)
SCHEME = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*:")


def tracked_markdown() -> list[Path]:
    out = subprocess.run(
        ["git", "ls-files", "-z", "--", "*.md"],
        cwd=ROOT,
        check=True,
        capture_output=True,
    ).stdout.decode()
    return [ROOT / name for name in out.split("\0") if name and not name.startswith(SKIP)]


def body_lines(text: str):
    """コードの囲みの外の行を (行の番号, 行) で返す。"""
    fence = None
    for number, line in enumerate(text.split("\n"), 1):
        m = FENCE.match(line)
        if m:
            mark = m.group(1)
            if fence is None:
                fence = mark[0] * len(mark)
            elif mark[0] == fence[0] and len(mark) >= len(fence):
                fence = None
            continue
        if fence is None:
            yield number, line


def strip_inline_code(line: str) -> str:
    return re.sub(r"(`+).*?\1", lambda m: " " * len(m.group(0)), line)


def slug(heading: str) -> str:
    """GitHub が見出しに付ける名前（小文字にし、文字・数字・_・-・空白以外を消し、空白を - にする）。"""
    text = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", heading)  # リンクは文字だけ
    text = re.sub(r"<[^>]+>", "", text)  # HTML のタグ
    text = text.replace("`", "").replace("*", "")
    text = text.lower()
    kept = []
    for ch in text:
        cat = unicodedata.category(ch)
        if ch in "-_ " or cat[0] in "LNM" or cat == "Pc":
            kept.append(ch)
    return "".join(kept).replace(" ", "-")


_anchors: dict[Path, list[str]] = {}


def anchors(path: Path) -> list[str]:
    if path not in _anchors:
        seen: dict[str, int] = {}
        names = []
        for _, line in body_lines(path.read_text(encoding="utf-8")):
            m = HEADING.match(line)
            if not m:
                continue
            base = slug(m.group(2))
            n = seen.get(base, 0)
            seen[base] = n + 1
            names.append(base if n == 0 else f"{base}-{n}")
        for _, line in body_lines(path.read_text(encoding="utf-8")):
            for m in re.finditer(r"<a\s+(?:name|id)=\"([^\"]+)\"", line):
                names.append(m.group(1))
        _anchors[path] = names
    return _anchors[path]


def rel(path: Path) -> str:
    return path.relative_to(ROOT).as_posix()


def check(path: Path) -> list[str]:
    problems = []
    text = path.read_text(encoding="utf-8")
    for number, line in body_lines(text):
        for m in LINK.finditer(strip_inline_code(line)):
            target = m.group(1)
            if SCHEME.match(target) or target.startswith("//"):
                continue
            file_part, _, anchor = target.partition("#")
            where = f"{rel(path)}:{number}: リンク {target!r}"
            if file_part.startswith("/"):
                # GitHub ではリポジトリの直下からになるが、ほかの読み手では違うので、相対で書く。
                problems.append(
                    f"{where}\n  / から始まるパスは使わない。{rel(path)} からの相対パスで書く。"
                )
                continue
            dest = (path.parent / unquote(file_part)).resolve() if file_part else path
            if file_part:
                if not dest.exists():
                    hint = f"  {rel(path)} のある場所からの相対パスで書く（例：docs/ の中から README は ../README.md）。"
                    near = difflib.get_close_matches(
                        Path(file_part).name,
                        [p.name for p in (dest.parent.glob("*") if dest.parent.exists() else [])],
                        n=1,
                    )
                    if near:
                        hint += f"同じ場所に {near[0]!r} がある（打ち間違いなら、これに直す）。"
                    problems.append(f"{where}\n  リンク先 {file_part!r} がない。ファイルを移した・消したなら、リンクも直す。\n{hint}")
                    continue
                try:
                    dest.relative_to(ROOT)
                except ValueError:
                    problems.append(f"{where}\n  リポジトリの外を指している。リポジトリの中のファイルを指す。")
                    continue
            if anchor and dest.is_file() and dest.suffix == ".md":
                names = anchors(dest)
                wanted = unquote(anchor)
                if wanted not in names:
                    near = difflib.get_close_matches(wanted, names, n=1, cutoff=0.4)
                    hint = (
                        f"  近い見出しは #{near[0]}。"
                        if near
                        else "  見出しの文字を変えた・消したなら、リンクも直す。"
                    )
                    problems.append(
                        f"{where}\n  {rel(dest)} に見出し #{wanted} がない。"
                        "見出しへのリンクは、見出しを小文字にし、記号（。、（）・：など）を消し、空白を - にしたもの。\n"
                        f"{hint}"
                    )
    return problems


def main(argv: list[str]) -> int:
    files = [Path(a).resolve() for a in argv] if argv else tracked_markdown()
    problems = []
    for path in files:
        problems.extend(check(path))
    if problems:
        print(f"文書のリンクが {len(problems)} 件切れている（.github/scripts/doc_links.py）:\n")
        print("\n\n".join(problems))
        print(
            "\n手元で確かめる: python3 .github/scripts/doc_links.py"
            "（ファイルを渡すと、そのファイルだけ見る）"
        )
        return 1
    print(f"文書のリンク: {len(files)} 個のファイルで、切れたリンクは 0 件")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
