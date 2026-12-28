#!/usr/bin/env python3
"""squash merge のコミットの本文を作る。PR のコミットの説明を並べ、エージェントの署名の行を除く。

本文を渡さずに squash merge すると、GitHub が PR のコミットの作者を `Co-authored-by:` として足す。クラウドの
セッションのコミットは作者が Claude なので、develop のコミットに `Co-authored-by: Claude …` が付く。本文を
渡せば足されない。人の `Co-authored-by:` は残す。

使い方:
  python3 .github/scripts/squash_message.py <PR の番号>       # 本文を標準出力に出す
  python3 .github/scripts/squash_message.py --check <commit>  # そのコミットに署名の行が残っていないか

終わりの値：0 できた・残っていない、1 残っている、2 使い方の誤り、3 GitHub・git を読めない。
リポジトリは `--repo owner/name` か環境変数 GITHUB_REPOSITORY で決める。
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys

OK, FOUND, ERROR_USAGE, ERROR_READ = 0, 1, 2, 3

# 除く行。文の中に出てくる名前や、Claude という名前の人の行を除かないよう、行の終わりまで形を決める。
SIGNATURES = [
    re.compile(p, re.IGNORECASE)
    for p in (
        r"^[\W_]*(co-authored|signed-off)-by:.*<[^<>@\s]*@anthropic\.com>\s*$",
        r"^[\W_]*generated (with|by) \[?claude( code)?\]?(\s?\(\S*\))?[\W_]*$",
        r"^[\W_]*((claude-)?session:\s*)?(\[[^\]]*\]\()?https://claude\.ai/(code|chat|share)/\S*\s*$",
    )
]
CO_AUTHOR = re.compile(r"^co-authored-by:\s*\S", re.IGNORECASE)


def is_signature(line: str) -> bool:
    return any(pattern.search(line) for pattern in SIGNATURES)


def clean(message: str) -> str:
    """署名の行を除き、空いた行を詰める。署名の前の区切り（`---`）だけが残ったら、それも除く。"""
    lines = message.replace("\r\n", "\n").split("\n")
    kept = [line.rstrip() for line in lines if not is_signature(line)]
    if len(kept) < len(lines):
        while kept and kept[-1] in ("", "---"):
            kept.pop()
    return re.sub(r"\n{3,}", "\n\n", "\n".join(kept)).strip()


def body(commits: list[dict], number: int) -> str:
    """PR のコミット（古い順）から本文を作る。1つなら説明だけ、複数なら GitHub と同じく題を `* ` で並べる。

    空の本文を渡すと、渡さないのと同じ扱いになって GitHub が作者を足すかもしれないので、空にはしない。
    """
    messages, people = [], []
    for commit in commits:
        if len(commit.get("parents") or []) > 1:
            continue
        lines = clean(commit["commit"]["message"]).split("\n")
        # 人の Co-authored-by は、本文の最後にないと GitHub が読まないので、集めて最後に置く。
        people += [line for line in lines if CO_AUTHOR.match(line) and line not in people]
        message = "\n".join(line for line in lines if not CO_AUTHOR.match(line)).strip()
        if message:
            messages.append(message)
    if len(messages) == 1:
        text = messages[0].partition("\n")[2].strip()
    else:
        text = "\n\n".join(f"* {m}" for m in messages)
    text = "\n\n".join(part for part in (text, "\n".join(people)) if part)
    return text or f"PR #{number}"


def read(command: list[str]) -> str:
    try:
        return subprocess.run(command, check=True, capture_output=True, text=True, timeout=60).stdout
    except subprocess.CalledProcessError as e:
        raise RuntimeError(e.stderr.strip() or str(e)) from e
    except (FileNotFoundError, subprocess.TimeoutExpired) as e:
        raise RuntimeError(str(e)) from e


def commits_of(repo: str, number: int) -> list[dict]:
    """PR のコミット。GitHub が返すのは 250 個まで。"""
    found: list[dict] = []
    for page in (1, 2, 3):
        batch = json.loads(read(["gh", "api", f"repos/{repo}/pulls/{number}/commits?per_page=100&page={page}"]))
        found.extend(batch)
        if len(batch) < 100:
            break
    return found


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="squash merge の本文を、署名の行を除いて作る。")
    parser.add_argument("pr", nargs="?", type=int, help="PR の番号")
    parser.add_argument("--check", metavar="COMMIT", help="このコミットに署名の行が残っていないかを見る")
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY"), help="owner/name")
    try:
        args = parser.parse_args(argv)
    except SystemExit as e:
        return ERROR_USAGE if e.code else OK
    if (args.pr is None) == (args.check is None):
        print("PR の番号か --check のどちらか1つを渡す。", file=sys.stderr)
        return ERROR_USAGE
    try:
        if args.check:
            left = [line for line in read(["git", "log", "-1", "--format=%B", args.check]).split("\n") if is_signature(line)]
            for line in left:
                print(line.strip())
            return FOUND if left else OK
        if not args.repo:
            print("リポジトリが分からない。--repo owner/name を付ける。", file=sys.stderr)
            return ERROR_USAGE
        print(body(commits_of(args.repo, args.pr), args.pr))
    except (RuntimeError, ValueError) as e:
        print(f"読めない: {e}", file=sys.stderr)
        return ERROR_READ
    return OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
