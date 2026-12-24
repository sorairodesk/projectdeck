#!/usr/bin/env python3
"""PR の今の様子を見て、自動マージ（squash）を有効にする・本文を付け直す・外す・何もしない、を決めて行う。

auto-merge.yml から呼ぶ。ワークフローが走り出すまで何分も待つことがあるので、出来事に書かれた様子ではなく、
GitHub から読み直した今の様子で決める。merge のコミットの本文は、いつも渡す（squash_message.py）。

- まだ入れないと宣言された（`hold` ラベル・題の `WIP:`）か、Deck が引き戻した（`merge:held` ラベル）：
  有効なら外す。
- `--head` の head から動いた：何もしない（Deck が確かめたのは、その head だけ）。
- Draft：何もしない。
- 有効でない：有効にする出来事（ENABLES）のときだけ有効にする。push や有効化の知らせのあとに外されて
  いたら、人か Deck が外したものなので、入れ直さない。
- 有効：本文がない・署名の行が残っている・push で中身が変わったときに、付け直す。

使い方: python3 .github/scripts/auto_merge.py <PR の番号> --action <pull_request の action>
終わりの値：0 できた・することがない、2 使い方の誤り、3 GitHub を読めない・書けない。
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import tempfile
import time

from squash_message import body, commits_of, is_signature, read

OK, ERROR_USAGE, ERROR_GITHUB = 0, 2, 3
NONE, ENABLE, REWRITE, DISABLE = "none", "enable", "rewrite", "disable"

# 「まだ入れない」のラベル：作者の宣言と、Deck の引き戻し（deck-service の merge_queue/withdraw.rs）。
HOLD_LABELS = {"hold", "merge:held"}
# 題の頭の「まだ入れない」。auto-merge.yml の if と、deck-service の `is_wip_title` と同じ。
WIP_PREFIXES = ("wip:", "wip：", "wip ", "[wip]", "【wip】")
# 有効でない PR を有効にする出来事。
ENABLES = {"opened", "reopened", "ready_for_review", "unlabeled", "edited"}
# 付け直せないと自動マージが外れたまま残るので、少しやり直す（回数と、間の秒）。
TRIES, WAIT_SECS = 3, 5


def held(pr: dict) -> bool:
    title = (pr.get("title") or "").strip().lower()
    labels = {label["name"].lower() for label in pr.get("labels") or []}
    return bool(HOLD_LABELS & labels) or title == "wip" or title.startswith(WIP_PREFIXES)


def decide(pr: dict, action: str, text: str) -> str:
    """今の様子 pr と出来事 action から、することを決める。text は今のコミットから作った本文。"""
    auto = pr.get("auto_merge")
    if pr.get("merged") or pr.get("state") != "open":
        return NONE
    if held(pr):
        return DISABLE if auto else NONE
    if pr.get("draft"):
        return NONE
    if not auto:
        return ENABLE if action in ENABLES else NONE
    now = (auto.get("commit_message") or "").replace("\r\n", "\n").strip()
    if not now or any(is_signature(line) for line in now.split("\n")):
        return REWRITE
    return REWRITE if action == "synchronize" and now != text.strip() else NONE


def enable(url: str, text: str, head: str) -> None:
    with tempfile.NamedTemporaryFile("w", suffix=".md", encoding="utf-8") as f:
        f.write(text)
        f.flush()
        for left in reversed(range(TRIES)):
            try:
                only = ["--match-head-commit", head] if head else []
                read(["gh", "pr", "merge", "--auto", "--squash", *only, "--body-file", f.name, url])
                return
            except RuntimeError as e:
                if not left:
                    raise
                print(f"有効にできない。やり直す: {e}", file=sys.stderr)
                time.sleep(WAIT_SECS)


def run(repo: str, number: int, action: str, head: str = "") -> str:
    pr = json.loads(read(["gh", "api", f"repos/{repo}/pulls/{number}"]))
    if head and pr["head"]["sha"] != head:
        return NONE
    text = body(commits_of(repo, number), number)
    what = decide(pr, action, text)
    url = pr["html_url"]
    # 有効なままでは本文を変えられないので、付け直すときもいったん外す。
    if what in (DISABLE, REWRITE):
        read(["gh", "pr", "merge", "--disable-auto", url])
    if what in (ENABLE, REWRITE):
        enable(url, text, head)
    return what


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="PR の今の様子を見て、自動マージを整える。")
    parser.add_argument("pr", type=int, help="PR の番号")
    parser.add_argument("--action", required=True, help="pull_request の出来事の action")
    parser.add_argument("--head", default="", help="この head のときだけ有効にする")
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY"), help="owner/name")
    try:
        args = parser.parse_args(argv)
    except SystemExit as e:
        return ERROR_USAGE if e.code else OK
    if not args.repo:
        print("リポジトリが分からない。--repo owner/name を付ける。", file=sys.stderr)
        return ERROR_USAGE
    try:
        what = run(args.repo, args.pr, args.action, args.head)
    except (RuntimeError, ValueError) as e:
        print(f"::error::#{args.pr} の自動マージを整えられない。外れたままなら、`hold` ラベルを付けて外すと有効に戻る: {e}")
        return ERROR_GITHUB
    said = {NONE: "することはない", ENABLE: "有効にした", REWRITE: "本文を付け直した", DISABLE: "外した（まだ入れないの宣言）"}
    print(f"#{args.pr}（{args.action}）: {said[what]}")
    return OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
