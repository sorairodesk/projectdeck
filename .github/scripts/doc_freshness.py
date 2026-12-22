#!/usr/bin/env python3
"""コードの変更に置いていかれた文書を、git だけで見つけて一覧にする（#250 の1段目）。AI は使わない。

使い方（Python 3.11 以上。リポジトリの中で。履歴が全部要るので、浅い clone では先に `git fetch --unshallow`）:

    python3 .github/scripts/doc_freshness.py                          # 鮮度切れの文書の一覧（Markdown）
    python3 .github/scripts/doc_freshness.py --all                    # 切れていない文書の数字も出す
    python3 .github/scripts/doc_freshness.py --mark docs/cli.md ...   # 確かめ終わった文書の印を進める

見る文書は README.md と docs/*.md（docs/handoff/ のような、その日の記録は見ない）。文書ごとに、最後に
確かめたコミット（印）を docs/freshness.json に持ち、次の2つを数える。

- 消えた・動いた参照: 文書に書いてある道のりのうち、前はリポジトリにあって、今はないもの。1つでもあれば切れ。
- 変わった行数: 文書に書いてあるファイルの、印のあとに増えた行と減った行の合計。LIMIT 行以上なら切れ。

道のりの読み方:

- 文書からの相対（`../deploy/deckctl`）、リポジトリの直下から（`crates/…`）、途中から（`service/cloud.rs`）の順に
  探す。途中からのものは、当てはまるファイルが1つに決まるときだけ数える。フォルダのないファイル名だけのものは、
  直下か同じフォルダにあるものと、1つに決まる `.rs`・`.yml` だけを数える。試験にも同じ名前のファイルがあるときは、
  試験でないほうを指すとみなす。決まらなかったものは、一覧の下に出す。
- URL、`<data_dir>/…`・`$HOME/…`・`/v2/…` のような、リポジトリの外の道のりは数えない。
- リポジトリに1度もなかった道のり（例や打ち間違い）は、消えたとはみなさない。
- 文書（*.md）・フォルダ・試験のファイルは、消えた・動いたかだけを見て、行数は数えない。文書どうしのリンクは
  相手の中身が変わっても古くならず、フォルダは中のどれかがいつも変わっていて切れの印にならず、試験は場所を
  書いているだけで、増えても説明は変わらないため。
- 印のあとに文書へ足した道のりは、足したコミットから数える（書いた時点の中身を見て書いているため）。
- 印を進めた PR の中のコードの変更は数えない。コードと文書を同じ PR で直して印を進めたとき、入ったとたんに
  切れにならないようにするため。その間に develop に入ったほかの変更は数える。

docs/freshness.json の1件:

- `commit`・`date`: 印。`checked` が true なら `--mark` で確かめた印、なければ最初に入れた仮の印。
- `moves_only`: true なら行数を数えない（道のりの表のように、ファイルの中身に触れていない文書）。
- `gone_ok`: なくなったと分かって書いている道のり（「前は〜にあった」など）。消えた一覧に出さない。

印のない文書は、文書を足したコミットから数える。切れた文書があっても終了コードは 0（PR も Actions も落とさない）。
"""

from __future__ import annotations

import argparse
import json
import posixpath
import re
import subprocess
import sys
from dataclasses import dataclass, field
from functools import cached_property, lru_cache
from pathlib import Path

import lanes_unlisted

# 変わった行数がこれ以上なら切れとする。文書が指すファイル（docs/lanes.md の表は除く）の、コミットごとの変更
# 547 件（2026-12-22 まで）は、中央値 8 行、上から 10% が 101 行。大きな直しが1回か、普通の直しが何回かたまった量になる。
LIMIT = 100
MARKS = "docs/freshness.json"
LANES = "docs/lanes.md"
BASE = "origin/develop"

URL = re.compile(r"[A-Za-z][A-Za-z0-9+.-]*://[^\s)>」）]+")
# 前後に `/`・`~`・`$`・`<…>` などが続くものは、道のりの一部だけか、リポジトリの外の道のりなので拾わない。
PATH = re.compile(
    r"(?<![A-Za-z0-9_/~$<>{}*.@:%-])(?:"
    r"(?:[A-Za-z0-9_.@-]+/)*+(?:[A-Za-z0-9_.@-]*[A-Za-z0-9_])?+(?![-<{*$]|\.[<{*])"
    r"|(?:[A-Za-z0-9_.@-]+/)++(?=[<{*]))"
)

# 試験のファイル。文書は「確かめる試験はここ」と場所を書くだけで、試験が増えても説明は古くならない。
TEST = re.compile(r"(^|/)(tests/|tests\.rs$|test_[^/]*\.py$|[^/]*Tests/)")


def tokens(text: str) -> list[str]:
    """本文から、道のりらしい文字の並びを、出てくる順に重なりなく取り出す。"""
    found = (m.group(0) for m in PATH.finditer(URL.sub(" ", text)))
    return list(dict.fromkeys(t for t in found if "/" in t or "." in t))


@dataclass(frozen=True)
class Gone:
    path: str
    moved_to: str | None = None


@dataclass
class Row:
    doc: str
    mark: str
    date: str
    checked: bool
    lost_mark: bool
    lines: int = 0
    changed: list[tuple[int, str]] = field(default_factory=list)
    gone: list[Gone] = field(default_factory=list)
    unclear: list[str] = field(default_factory=list)

    @property
    def stale(self) -> bool:
        return bool(self.gone) or self.lines >= LIMIT


class Repo:
    def __init__(self, root: Path):
        self.root = root

    def git(self, *args: str, check: bool = True) -> str:
        run = subprocess.run(["git", *args], cwd=self.root, capture_output=True, check=False)
        if check and run.returncode:
            sys.exit(f"git {' '.join(args)} が失敗しました:\n{run.stderr.decode(errors='replace')}")
        return run.stdout.decode(errors="replace") if run.returncode == 0 else ""

    @cached_property
    def files(self) -> set[str]:
        return set(filter(None, self.git("ls-tree", "-r", "-z", "--name-only", "HEAD").split("\0")))

    @cached_property
    def dirs(self) -> set[str]:
        return parents(self.files)

    @cached_property
    def removed(self) -> dict[str, str | None]:
        """今はないが、前はあったファイル → 動いた先（消えただけなら None）。新しい履歴を優先する。"""
        out: dict[str, str | None] = {}
        parts = iter(
            self.git("log", "--format=", "--name-status", "--diff-filter=RD", "-M", "-z", "HEAD").split("\0")
        )
        for status in parts:
            status = status.strip()
            if not status:
                continue
            old = next(parts)
            new = next(parts) if status.startswith("R") else None
            if old not in self.files:
                out.setdefault(old, new)
        return out

    @cached_property
    def removed_dirs(self) -> set[str]:
        return parents(set(self.removed)) - self.dirs

    def folder_moved_to(self, path: str) -> str | None:
        """中のファイルがそろって同じフォルダへ動いていれば、その先。"""
        targets = set()
        for old in self.removed:
            if old.startswith(path + "/"):
                tail = old[len(path) :]
                new = self.moved_to(old)
                targets.add(new.removesuffix(tail) + "/" if new and new.endswith(tail) else None)
        return targets.pop() if len(targets) == 1 else None

    def moved_to(self, path: str) -> str | None:
        """何度か動いていれば、今ある所までたどる。"""
        seen = set()
        at: str | None = path
        while at is not None and at not in self.files and at not in seen:
            seen.add(at)
            at = self.removed.get(at)
        return at if at in self.files else None

    @lru_cache(maxsize=None)
    def resolve(self, doc: str, token: str) -> str | Gone | list[str] | None:
        """道のりを、今あるファイル・フォルダ（フォルダは末尾に /）か、消えたものに直す。

        1つに決まらなければ候補の一覧、リポジトリの道のりでなければ None。
        """
        folder = token.endswith("/")
        path = token.rstrip("/")
        near = posixpath.normpath(posixpath.join(posixpath.dirname(doc), path))
        exact = [near] if path.startswith(("./", "../")) else [near, path]
        for at in exact:
            if at in self.files and not folder:
                return at
            if at in self.dirs and (folder or "/" in path):
                return at + "/"
        pool = self.removed_dirs if folder else set(self.removed) | self.removed_dirs
        old = [at for at in exact if at in pool and (folder or "/" in path or at in self.removed)]
        if not old and len(exact) == 2 and ("/" in path or path.endswith((".rs", ".yml"))):
            old = ending(pool, path)
            live = ending(self.dirs if folder else self.files | self.dirs, path)
            code = [p for p in live if not TEST.search(p)]
            # 試験だけが残り、試験でないほうが消えているときは、消えたほうを指していたとみなす。
            if code or not any(not TEST.search(p) for p in old):
                live = code or live
                if len(live) > 1:
                    return live
                if live:
                    return live[0] if live[0] in self.files else live[0] + "/"
            old = [p for p in old if not TEST.search(p)] or old
        if not old:
            return None
        targets = {self.moved_to(at) if at in self.removed else self.folder_moved_to(at) for at in old}
        return Gone(token, targets.pop() if len(targets) == 1 else None)

    def references(self, doc: str, text: str) -> dict[str, str | Gone | list[str]]:
        """文書の中の道のり → 直した先。区画の表は、表の読み方（lanes_unlisted.py）で道のりを補って読む。"""
        found = tokens(text)
        if doc == LANES:
            rest = "\n".join(line for line in text.splitlines() if not line.startswith("|"))
            entries = [e.removesuffix("**") for e in lanes_unlisted.ranges(text)]
            found = tokens(rest) + [e for e in entries if not re.search(r"[*<{]", e)]
        out = {}
        for token in found:
            at = self.resolve(doc, token)
            if at is not None:
                out[token] = at
        return out

    @lru_cache(maxsize=None)
    def numstat(self, base: str, to: str) -> tuple[dict[str, int], dict[str, str]]:
        """base から to までに、ファイルごとに増えた行と減った行の合計と、動いたファイルの 今 → 前 の道のり。

        動いただけの行は数えない。
        """
        lines: dict[str, int] = {}
        before: dict[str, str] = {}
        parts = iter(self.git("diff", "--numstat", "-M", "-z", base, to).split("\0"))
        for part in parts:
            if not part:
                continue
            plus, minus, path = part.split("\t", 2)
            if not path:  # 動いたファイルは、空のあとに 前の道のり・今の道のり が続く
                old = next(parts)
                path = next(parts)
                before[path] = old
            lines[path] = sum(int(n) for n in (plus, minus) if n != "-")
        return lines, before

    def commit(self, name: str) -> str:
        return self.git("rev-parse", "--verify", "--quiet", f"{name}^{{commit}}", check=False).strip()

    @lru_cache(maxsize=None)
    def contains(self, tip: str, commit: str) -> bool:
        return bool(commit) and self.git("merge-base", commit, tip, check=False).strip() == commit

    @lru_cache(maxsize=None)
    def on_develop(self, tip: str) -> str:
        """tip のうち、develop にあるところ。手元に develop がなければ tip のまま。"""
        return self.git("merge-base", tip, BASE, check=False).strip() or self.commit(tip)

    def date(self, commit: str) -> str:
        return self.git("log", "-1", "--format=%cs", commit).strip()

    def docs(self) -> list[str]:
        return sorted(p for p in self.files if p == "README.md" or re.fullmatch(r"docs/[^/]+\.md", p))

    def marks(self) -> dict[str, dict]:
        path = self.root / MARKS
        return json.loads(path.read_text(encoding="utf-8"))["docs"] if path.exists() else {}

    def added_at(self, doc: str) -> str:
        return self.git("log", "--diff-filter=A", "--format=%H", "HEAD", "--", doc).split()[0]

    @cached_property
    def marks_history(self) -> list[tuple[str, dict[str, dict]]]:
        """印の一覧を変えたコミットと、そのときの一覧。新しい順。"""
        out = []
        for commit in self.git("log", "--format=%H", "HEAD", "--", MARKS).split():
            try:
                docs = json.loads(self.git("show", f"{commit}:{MARKS}", check=False))["docs"]
            except (ValueError, KeyError):
                docs = {}
            out.append((commit, docs))
        return out

    def mark_landed(self, doc: str, mark: str) -> str | None:
        """今の印を入れたコミット。まだコミットしていなければ None。"""
        found = None
        for commit, docs in self.marks_history:
            if docs.get(doc, {}).get("commit") != mark:
                break
            found = commit
        return found

    def changed_since(self, since: str, landed: str | None, path: str) -> int:
        """since から HEAD までに path が変わった行数。印を入れた PR（landed）の中の変更は除く。

        landed は develop へ squash で入ったコミットか、まだ入っていない作業の枝のコミット。前者は1つ前まで、
        後者は枝が develop から分かれた所までを数え、そのあとは landed から先を数える。
        """
        if landed is None:
            end = self.on_develop("HEAD")
        elif self.on_develop(landed) == landed:
            end = self.commit(f"{landed}^") or landed
        else:
            end = self.on_develop(landed)
        total = 0
        if self.contains(end, since):
            _, before = self.numstat(end, "HEAD")
            total += self.numstat(since, end)[0].get(before.get(path, path), 0)
        if landed is not None:
            start = since if self.contains(since, landed) else landed
            total += self.numstat(start, "HEAD")[0].get(path, 0)
        return total

    def row(self, doc: str, mark: dict) -> Row:
        commit = self.commit(mark["commit"]) if mark else ""
        known = self.contains("HEAD", commit)
        base = commit if known else self.added_at(doc)
        row = Row(doc, base, self.date(base), known and bool(mark.get("checked")), bool(mark) and not known)
        landed = self.mark_landed(doc, mark["commit"]) if known else None
        then = self.targets_at(doc, base)
        written = self.written_at(doc, base)
        counted: dict[str, int] = {}
        skip = set(mark.get("gone_ok", []))
        text = self.git("show", f"HEAD:{doc}")
        for token, at in self.references(doc, text).items():
            if isinstance(at, Gone):
                if token not in skip:
                    row.gone.append(at)
                continue
            if isinstance(at, list):
                row.unclear.append(token)
                continue
            if mark.get("moves_only") or at.endswith(("/", ".md")) or TEST.search(at):
                continue
            counted[at] = self.changed_since(base if at in then else written.get(at, base), landed, at)
        row.changed = sorted(((n, p) for p, n in counted.items() if n), key=lambda c: (-c[0], c[1]))
        row.lines = sum(n for n, _ in row.changed)
        return row

    def targets_at(self, doc: str, commit: str) -> set[str]:
        """そのコミットの文書が指していたファイル。書き方が変わっても同じと分かるよう、直した先（動いた先）で比べる。"""
        text = self.git("show", f"{commit}:{doc}", check=False)
        found = self.references(doc, text).values()
        return {at.moved_to if isinstance(at, Gone) else at for at in found if isinstance(at, (str, Gone))} - {None}

    def written_at(self, doc: str, base: str) -> dict[str, str]:
        """印のあとに文書が指すようになったファイル → 書いたコミット。"""
        out: dict[str, str] = {}
        for commit in self.git("log", "--reverse", "--format=%H", f"{base}..HEAD", "--", doc).split():
            for at in self.targets_at(doc, commit):
                out.setdefault(at, commit)
        return out

    def rows(self) -> list[Row]:
        marks = self.marks()
        rows = [self.row(doc, marks.get(doc, {})) for doc in self.docs()]
        return sorted(rows, key=lambda r: (-r.lines, -len(r.gone), r.doc))


def parents(paths: set[str]) -> set[str]:
    out = set()
    for path in paths:
        while path := posixpath.dirname(path):
            out.add(path)
    return out


def ending(paths: set[str], tail: str) -> list[str]:
    return sorted(p for p in paths if p.endswith("/" + tail))


def render(rows: list[Row], everything: bool) -> str:
    stale = [r for r in rows if r.stale]
    out = [
        "## コードの変更に置いていかれた文書",
        "",
        f"{len(rows)} 本のうち {len(stale)} 本。消えた・動いた参照があるか、参照先が {LIMIT} 行以上変わった文書です。",
        "",
    ]
    shown = rows if everything else stale
    if shown:
        out += ["| 文書 | 変わった行数 | 消えた・動いた参照 | 大きく変わった参照先 | 印 |", "|---|--:|---|---|---|"]
    for r in shown:
        gone = "<br>".join(
            f"`{g.path}` → " + (f"`{g.moved_to}`" if g.moved_to else "消えた") for g in r.gone
        )
        top = "<br>".join(f"`{p}` {n}" for n, p in r.changed[:3])
        if len(r.changed) > 3:
            top += f"<br>ほか {len(r.changed) - 3} 件"
        kind = "確かめた" if r.checked else "印のコミットが見つからない" if r.lost_mark else "まだ確かめていない"
        out.append(f"| `{r.doc}` | {r.lines} | {gone or 'なし'} | {top or 'なし'} | {r.mark[:9]}（{r.date}、{kind}） |")
    unclear = [f"- `{r.doc}`: " + "、".join(f"`{t}`" for t in r.unclear) for r in rows if r.unclear]
    if unclear:
        out += ["", "どのファイルか1つに決まらず、数えていない道のり:", "", *unclear]
    out += [
        "",
        "直すか、読んで今のコードと合っていると確かめたら、印を進めます:",
        "",
        "```",
        "python3 .github/scripts/doc_freshness.py --mark <文書>",
        "```",
    ]
    return "\n".join(out)


def mark(repo: Repo, docs: list[str]) -> str:
    """印を今のコミットに進める。作業の枝のコミットは squash で消えるので、develop にあるところまで戻す。"""
    known = repo.docs()
    wrong = [d for d in docs if d not in known]
    if wrong:
        sys.exit(f"見る文書ではありません: {'、'.join(wrong)}（README.md と docs/*.md を、直下からの道のりで書く）")
    head = repo.commit("HEAD")
    base = repo.on_develop("HEAD")
    marks = repo.marks()
    for doc in docs:
        marks[doc] = {**marks.get(doc, {}), "commit": base, "date": repo.date(base), "checked": True}
    if marks == repo.marks():
        return f"{len(docs)} 本の印は、もう {base[:9]} です。まだなら {MARKS} をコミットしてください。作業の枝の中の変更は、develop に squash で入ると数えません。"
    save(repo, marks)
    note = "" if base == head else f"（今の枝のうち、{BASE} にあるところまで）"
    return f"{len(docs)} 本の印を {base[:9]} に進めました{note}。{MARKS} をコミットしてください。"


def save(repo: Repo, marks: dict[str, dict]) -> None:
    body = json.dumps({"docs": dict(sorted(marks.items()))}, ensure_ascii=False, indent=2)
    (repo.root / MARKS).write_text(body + "\n", encoding="utf-8")


def main(argv: list[str], root: Path | None = None) -> int:
    parser = argparse.ArgumentParser(description="コードの変更に置いていかれた文書を一覧にする")
    parser.add_argument("--all", action="store_true", help="切れていない文書も出す")
    parser.add_argument("--mark", nargs="+", metavar="文書", help="確かめ終わった文書の印を進める")
    args = parser.parse_args(argv)
    repo = Repo(root or Path(__file__).resolve().parents[2])
    if repo.git("rev-parse", "--is-shallow-repository").strip() == "true":
        sys.exit("履歴が途中までしかありません。先に git fetch --unshallow を実行してください。")
    print(mark(repo, args.mark) if args.mark else render(repo.rows(), args.all))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
