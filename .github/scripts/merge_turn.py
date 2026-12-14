#!/usr/bin/env python3
"""自動マージを待つ PR のうち、merge 先を取り込み直す（追いつかせる）番がどの PR かを答える。

develop は「merge の前に最新に追いつく」を求めるので、1本 merge されるたびにほかの PR は古く（behind）
なる。各自が一斉に取り込み直すと、先に CI が終わった1本だけが入り、残りはまた古くなって CI を無駄に
回す。そこで、取り込み直してよいのは一度に1本だけにする。決め方は Deck の追いつかせ（#476、
`crates/deck-service/src/service/merge_queue/catch_up.rs`）と同じ。

- 対象：merge 先が develop（`--base`）で、自動マージが有効で、Draft でも fork でもなく、`hold` ラベルも
  `WIP:` の題もない PR。`merge:priority` ラベルの PR を先に、その中は古い番号から見る。
- 対象の中に、今 merge できる PR・検査が走っている PR・GitHub がまだ計算中の PR・取り込み直した直後で
  検査がまだ見えない PR があれば、それが入るのを待つ（誰の番でもない）。ただし30分たっても動かない
  PR は止まったとみなして飛ばす。
- なければ、古くなった PR のうち検査が落ちていない最も古い番号の1本が「番」。
- merge 先と衝突している PR は順番の外。番を待たずに取り込んで直す。

本番の Deck で #476 が動いていれば、Deck が代わりに追いつかせるので、このスクリプトは要らない。

使い方:
  python3 .github/scripts/merge_turn.py <PR の番号>   # その PR が取り込み直してよいか
  python3 .github/scripts/merge_turn.py               # 今の順番を見るだけ
  python3 .github/scripts/merge_turn.py --update      # 番の PR に「Update branch」を押す（Deck の追いつかせの代わり）

終わりの値（スクリプトから使うとき）:
  0  取り込み直してよい（番が来た・衝突を直す・順番の外）
  1  まだ取り込み直さない（ほかの PR を待つ・その PR は古くない）
  2  使い方の誤り
  3  GitHub を読めない

GitHub の REST API（`gh api`）を読むだけで、書くのは `--update` を付けたときの「Update branch」だけ。リポジトリは `--repo owner/name`、
環境変数 GITHUB_REPOSITORY、git の origin の順に決める。
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import re
import subprocess
import sys
import time
from dataclasses import dataclass

HOLD_LABEL = "hold"
PRIORITY_LABEL = "merge:priority"
WIP_PREFIXES = ("wip:", "wip：", "wip ", "[wip]", "【wip】")
# 失敗とみなす検査の結果（Deck の追いつかせと同じ）。
FAILED = {"failure", "timed_out", "cancelled", "startup_failure", "action_required"}
# 取り込み直した直後は検査がまだ見えないので、この間はその PR を待つ（秒）。
GRACE_SECS = 300
# 待つ PR がこれより長く動かなければ、止まったとみなして飛ばす（秒）。
STUCK_SECS = 1800

TURN, WAIT, ERROR_USAGE, ERROR_GITHUB = 0, 1, 2, 3


class GitHubError(Exception):
    pass


@dataclass
class Pr:
    number: int
    title: str
    # GitHub の mergeable_state（behind・clean・blocked・dirty・unknown など）。
    state: str
    # 検査：まだ終わっていないものがある／落ちたものがある／1つもない。
    running: bool = False
    failed: bool = False
    no_checks: bool = False
    # 待ち始めの目安（終わった検査の最後の時刻か、走っている検査の始まり、head のコミットの時刻）。
    since: dt.datetime | None = None
    priority: bool = False
    head: str = ""


def is_wip(title: str) -> bool:
    title = title.strip().lower()
    return title == "wip" or title.startswith(WIP_PREFIXES)


def order_key(pr: Pr) -> tuple[bool, int]:
    return (not pr.priority, pr.number)


def decide(prs: list[Pr], now: dt.datetime) -> tuple[int | None, list[str]]:
    """番の PR の番号（いなければ None）と、順番の説明の行を返す。prs は対象の PR（どれも自動マージ待ち）。"""
    lines = []
    turn = None
    waiting = None

    def stuck(pr: Pr) -> bool:
        # 検査がまだ見えない PR は、取り込み直した直後の GRACE_SECS だけ待つ。ほかは STUCK_SECS まで待つ。
        limit = GRACE_SECS if pr.no_checks else STUCK_SECS
        return pr.since is not None and (now - pr.since).total_seconds() >= limit

    for pr in sorted(prs, key=order_key):
        mark = "（先に扱う）" if pr.priority else ""
        head = f"#{pr.number}{mark} {pr.title}"
        if pr.state in ("clean", "unstable", "has_hooks"):
            if stuck(pr):
                lines.append(f"{head}: merge できるのに30分以上入らない。止まったとみなして飛ばす")
            else:
                lines.append(f"{head}: merge できる。自動マージで入るのを待つ")
                waiting = waiting or pr
        elif pr.state == "dirty":
            lines.append(f"{head}: develop と衝突している。番を待たずに取り込んで直す")
        elif pr.state == "behind":
            if pr.failed:
                lines.append(f"{head}: 古いが、検査が落ちているので飛ばす（直して push すれば戻る）")
            elif turn is None:
                lines.append(f"{head}: 古い。取り込み直す候補")
                turn = pr
            else:
                lines.append(f"{head}: 古い。前の PR のあとで取り込み直す")
        elif pr.state == "blocked":
            if pr.running or pr.no_checks:
                what = "検査が走っている" if pr.running else "検査がまだ見えない"
                if stuck(pr):
                    lines.append(f"{head}: {what}まま長く動かない。止まったとみなして飛ばす")
                else:
                    lines.append(f"{head}: {what}。終わって入るのを待つ")
                    waiting = waiting or pr
            elif pr.failed:
                lines.append(f"{head}: 検査が落ちているので飛ばす")
            else:
                lines.append(f"{head}: 検査は通ったが merge できない（レビューなど）。飛ばす")
        else:
            if stuck(pr):
                lines.append(f"{head}: GitHub の計算が30分以上終わらない。飛ばす")
            else:
                lines.append(f"{head}: GitHub がまだ計算している。待つ")
                waiting = waiting or pr
    if waiting is not None:
        return None, lines + [f"→ #{waiting.number} が入るのを待つ。今はどの PR も取り込み直さない"]
    if turn is not None:
        return turn.number, lines + [f"→ #{turn.number} の番"]
    return None, lines + ["→ 取り込み直す PR はない"]


def gh_api(path: str, *extra: str):
    try:
        out = subprocess.run(
            ["gh", "api", *extra, path], check=True, capture_output=True, text=True, timeout=60
        ).stdout
    except FileNotFoundError as e:
        raise GitHubError("gh が見つからない") from e
    except subprocess.CalledProcessError as e:
        raise GitHubError(f"gh api {path}: {e.stderr.strip() or e}") from e
    except subprocess.TimeoutExpired as e:
        raise GitHubError(f"gh api {path}: 時間切れ") from e
    return json.loads(out)


def parse_time(text: str | None) -> dt.datetime | None:
    if not text:
        return None
    return dt.datetime.fromisoformat(text.replace("Z", "+00:00"))


def repo_from_git() -> str | None:
    try:
        url = subprocess.run(
            ["git", "remote", "get-url", "origin"], check=True, capture_output=True, text=True
        ).stdout.strip()
    except (FileNotFoundError, subprocess.CalledProcessError):
        return None
    m = re.search(r"[/:]([^/:]+)/([^/]+?)(?:\.git)?/?$", url)
    return f"{m.group(1)}/{m.group(2)}" if m else None


def load(repo: str, base: str) -> tuple[list[Pr], dict[int, str]]:
    """対象の PR と、対象の外の開いている PR（番号 → 外れた理由）。"""
    listed = []
    page = 1
    while True:
        batch = gh_api(f"repos/{repo}/pulls?state=open&base={base}&per_page=100&page={page}")
        listed.extend(batch)
        if len(batch) < 100:
            break
        page += 1
    prs, outside = [], {}
    for item in listed:
        number = item["number"]
        labels = {label["name"].lower() for label in item.get("labels", [])}
        head_repo = (item.get("head") or {}).get("repo") or {}
        if item.get("draft"):
            outside[number] = "Draft"
        elif not item.get("auto_merge"):
            outside[number] = "自動マージを待っていない"
        elif head_repo.get("full_name", "").lower() != repo.lower():
            outside[number] = "fork からの PR"
        elif HOLD_LABEL in labels:
            outside[number] = "`hold` ラベルが付いている"
        elif is_wip(item.get("title", "")):
            outside[number] = "題が WIP で始まる"
        else:
            prs.append(read_pr(repo, number, item["title"], PRIORITY_LABEL in labels))
    return prs, outside


def read_pr(repo: str, number: int, title: str, priority: bool) -> Pr:
    detail = gh_api(f"repos/{repo}/pulls/{number}")
    if detail.get("mergeable_state") in (None, "unknown"):
        # GitHub は聞かれてから計算するので、少し待って1回だけ読み直す。
        time.sleep(3)
        detail = gh_api(f"repos/{repo}/pulls/{number}")
    pr = Pr(
        number=number,
        title=title,
        state=detail.get("mergeable_state") or "unknown",
        priority=priority,
    )
    sha = detail["head"]["sha"]
    pr.head = sha
    if pr.state == "dirty":
        return pr
    runs = gh_api(f"repos/{repo}/commits/{sha}/check-runs?per_page=100").get("check_runs", [])
    pr.running = any(run.get("status") != "completed" for run in runs)
    pr.failed = any(run.get("conclusion") in FAILED for run in runs)
    pr.no_checks = not runs
    if pr.running:
        started = [parse_time(r.get("started_at")) for r in runs if r.get("status") != "completed"]
        pr.since = min((t for t in started if t), default=None)
    elif runs:
        done = [parse_time(r.get("completed_at")) for r in runs]
        pr.since = max((t for t in done if t), default=None)
    if pr.no_checks or pr.since is None:
        commit = gh_api(f"repos/{repo}/commits/{sha}")
        pr.since = parse_time(commit["commit"]["committer"]["date"])
    return pr


def answer(target: int | None, turn: int | None, prs: list[Pr], outside: dict[int, str]) -> tuple[int, str]:
    if target is None:
        return TURN if turn is not None else WAIT, ""
    if target in outside:
        return TURN, f"#{target} は順番の外（{outside[target]}）。いつ取り込み直してもよい。"
    mine = next((pr for pr in prs if pr.number == target), None)
    if mine is None:
        return ERROR_USAGE, f"#{target} は開いている PR の中にない（merge 先が違うか、もう閉じた）。"
    if mine.state == "dirty":
        return TURN, f"#{target} は develop と衝突している。番を待たずに develop を取り込んで直す。"
    if turn == target:
        return TURN, f"#{target} の番。develop を取り込んで push してよい。"
    if mine.state != "behind":
        return WAIT, f"#{target} は古くないので、取り込み直さなくてよい（自動マージで入るのを待つ）。"
    if mine.failed:
        return WAIT, f"#{target} は検査が落ちている。取り込み直す前に、落ちた検査を直して push する。"
    return WAIT, f"#{target} の番ではない。取り込み直さずに待つ（数分おいて、もう一度このスクリプトで確かめる）。"


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="自動マージを待つ PR のうち、取り込み直す番の PR を答える。")
    parser.add_argument("pr", nargs="?", type=int, help="確かめる PR の番号")
    parser.add_argument("--repo", help="owner/name（省くと GITHUB_REPOSITORY か git の origin）")
    parser.add_argument("--base", default="develop", help="merge 先のブランチ（既定 develop）")
    parser.add_argument(
        "--update",
        action="store_true",
        help="番の PR に GitHub の「Update branch」を押す（その PR のブランチに merge 先を取り込むコミットを足す）",
    )
    try:
        args = parser.parse_args(argv)
    except SystemExit as e:
        return ERROR_USAGE if e.code else 0
    repo = args.repo or os.environ.get("GITHUB_REPOSITORY") or repo_from_git()
    if not repo:
        print("リポジトリが分からない。--repo owner/name を付ける。", file=sys.stderr)
        return ERROR_USAGE
    try:
        prs, outside = load(repo, args.base)
    except GitHubError as e:
        print(f"GitHub を読めない: {e}", file=sys.stderr)
        return ERROR_GITHUB
    turn, lines = decide(prs, dt.datetime.now(dt.timezone.utc))
    print(f"{repo} の {args.base} への自動マージ待ち（{len(prs)} 本）:")
    for line in lines:
        print(f"  {line}")
    code, message = answer(args.pr, turn, prs, outside)
    if message:
        print(message)
    if args.update:
        return update(repo, turn, prs)
    return code


def update(repo: str, turn: int | None, prs: list[Pr]) -> int:
    """番の PR に「Update branch」を押す。押した・押す PR がないなら 0、押せなければ 3。"""
    if turn is None:
        print("Update branch：番の PR がないので押さない。")
        return TURN
    head = next(pr.head for pr in prs if pr.number == turn)
    try:
        # head が読んだときと違えば（その間に push があれば）GitHub が断る。
        gh_api(f"repos/{repo}/pulls/{turn}/update-branch", "-X", "PUT", "-f", f"expected_head_sha={head}")
    except GitHubError as e:
        print(f"Update branch：#{turn} に押せない: {e}", file=sys.stderr)
        return ERROR_GITHUB
    print(f"Update branch：#{turn} に押した（書いているレーンは push の前に取り込み直す）。")
    return TURN


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
