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
  python3 .github/scripts/merge_turn.py --label auto-update --update --dispatch ci.yml --base-ci ci.yml
                                                      # ラベルの PR だけを番にし、押したあと CI を走らせる。merge 先の
                                                      # 先頭に CI の実行がなければ起動する（auto-update.yml）

終わりの値（スクリプトから使うとき）:
  0  取り込み直してよい（番が来た・衝突を直す・順番の外）
  1  まだ取り込み直さない（ほかの PR を待つ・その PR は古くない）
  2  使い方の誤り
  3  GitHub を読めない

GitHub の REST API（`gh api`）を読むだけで、書くのは `--update` を付けたときの「Update branch」と、
`--dispatch`・`--base-ci` を付けたときのワークフローの手動の起動だけ。リポジトリは `--repo owner/name`、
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
# --dispatch で、Update branch のコミットができるのを待つ間隔（秒）と回数。
DISPATCH_WAIT_SECS = 5
DISPATCH_TRIES = 24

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
    # PR のブランチの名前（--dispatch で CI を走らせる先）。
    branch: str = ""
    # --label のラベルが付いているか（--label がなければ全部 True）。
    labeled: bool = True


def is_wip(title: str) -> bool:
    title = title.strip().lower()
    return title == "wip" or title.startswith(WIP_PREFIXES)


def order_key(pr: Pr) -> tuple[bool, int]:
    return (not pr.priority, pr.number)


def decide(prs: list[Pr], now: dt.datetime) -> tuple[int | None, list[str]]:
    """番の PR の番号（いなければ None）と、順番の説明の行を返す。prs は対象の PR（どれも自動マージ待ち）。

    labeled でない PR（--label のラベルが付いていない）は、待つ相手には数えるが、番にはしない。
    """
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
            elif not pr.labeled:
                lines.append(f"{head}: 古い。ラベルがないので、ここでは取り込み直さない（レーンが自分の番に取り込む）")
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
    # ワークフローの起動（dispatches）などは、本文のない 204 を返す。
    return json.loads(out) if out.strip() else None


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


def load(repo: str, base: str, label: str | None = None) -> tuple[list[Pr], dict[int, str]]:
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
            pr = read_pr(repo, number, item["title"], PRIORITY_LABEL in labels)
            pr.branch = (item.get("head") or {}).get("ref", "")
            pr.labeled = label is None or label.lower() in labels
            prs.append(pr)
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
    parser.add_argument("--label", help="このラベルの付いた PR だけを番にする（ほかの PR は待つ相手にだけ数える）")
    parser.add_argument(
        "--base-ci",
        metavar="WORKFLOW",
        help="merge 先の先頭にこのワークフローの実行がなければ、merge 先で手動で起動する（bot の merge では push の CI が走らないため）",
    )
    parser.add_argument(
        "--dispatch",
        metavar="WORKFLOW",
        help="--update で押したあと、新しい head ができたら、その PR のブランチでこのワークフローを手動で起動する",
    )
    try:
        args = parser.parse_args(argv)
    except SystemExit as e:
        return ERROR_USAGE if e.code else 0
    repo = args.repo or os.environ.get("GITHUB_REPOSITORY") or repo_from_git()
    if not repo:
        print("リポジトリが分からない。--repo owner/name を付ける。", file=sys.stderr)
        return ERROR_USAGE
    base_code = TURN
    if args.base_ci:
        base_code = ensure_base_ci(repo, args.base, args.base_ci)
    try:
        prs, outside = load(repo, args.base, args.label)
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
        return max(update(repo, turn, prs, args.dispatch, args.label), base_code)
    return max(code, base_code)


def update(
    repo: str, turn: int | None, prs: list[Pr], dispatch: str | None = None, label: str | None = None
) -> int:
    """番の PR に「Update branch」を押す。押した・押す PR がないなら 0、押せなければ 3。

    dispatch があれば、押したあと新しい head ができるのを待ち、その PR のブランチでそのワークフローを起動する。
    GITHUB_TOKEN で作ったコミットの push では CI が走らない（workflow_dispatch だけは走る）ため。
    label があって GitHub が押すのを断ったら（ワークフローの変更を取り込むときなど）、その PR からラベルを外して
    レーンに知らせ、0 を返す。外さないと、毎回同じ PR が番になって、ほかのラベルの PR が進まない。
    """
    if turn is None:
        print("Update branch：番の PR がないので押さない。")
        return TURN
    mine = next(pr for pr in prs if pr.number == turn)
    head = mine.head
    # 押したあとしばらくは、GitHub の mergeable_state が古い（behind）ままのことがある。前の実行が押した
    # あとにもう1度番になっても、押さない（押すと断られて、取り込み済みの PR からラベルを外してしまう）。
    try:
        if up_to_date(repo, turn):
            print(f"Update branch：#{turn} はもう取り込み済み。押さない。")
            return TURN
    except GitHubError as e:
        print(f"#{turn} が取り込み済みか分からない: {e}", file=sys.stderr)
        return ERROR_GITHUB
    try:
        # head が読んだときと違えば（その間に push があれば）GitHub が断る。
        gh_api(f"repos/{repo}/pulls/{turn}/update-branch", "-X", "PUT", "-f", f"expected_head_sha={head}")
    except GitHubError as e:
        print(f"Update branch：#{turn} に押せない: {e}", file=sys.stderr)
        try:
            if up_to_date(repo, turn):
                # 読んだあとに、別の実行かレーンが取り込んでいた。外すものはない。
                print(f"#{turn} はもう取り込み済みだった。ラベルはそのまま。")
                return TURN
        except GitHubError as e2:
            print(f"#{turn} が取り込み済みか分からない: {e2}", file=sys.stderr)
            return ERROR_GITHUB
        if label:
            return give_back(repo, turn, label, str(e))
        return ERROR_GITHUB
    print(f"Update branch：#{turn} に押した（書いているレーンは push の前に取り込み直す）。")
    if dispatch:
        return run_workflow(repo, turn, mine.branch, head, dispatch)
    return TURN


def ensure_base_ci(repo: str, base: str, workflow: str) -> int:
    """merge 先の先頭に workflow の実行がなければ、merge 先で起動する（#682）。

    自動マージを GITHUB_TOKEN で有効にした PR は github-actions[bot] が merge し、その push ではワークフローが
    起動しない。そのままだと merge 先で CI が走らず、依存のビルド結果のキャッシュも保存されない。
    workflow_dispatch は GITHUB_TOKEN からでも起動できる。起動したかは、その先頭の commit の実行の有無で見る
    （同じ先頭に2度起動しない）。
    """
    try:
        head = gh_api(f"repos/{repo}/branches/{base}")["commit"]["sha"]
        runs = gh_api(f"repos/{repo}/actions/workflows/{workflow}/runs?head_sha={head}&per_page=1")
    except GitHubError as e:
        print(f"{base} の先頭の {workflow} を確かめられない: {e}", file=sys.stderr)
        return ERROR_GITHUB
    if (runs or {}).get("total_count", 0) > 0:
        print(f"{base} の先頭（{head[:7]}）には {workflow} の実行がある。")
        return TURN
    try:
        gh_api(f"repos/{repo}/actions/workflows/{workflow}/dispatches", "-X", "POST", "-f", f"ref={base}")
    except GitHubError as e:
        print(f"{workflow} を {base} で起動できない: {e}", file=sys.stderr)
        return ERROR_GITHUB
    print(f"{base} の先頭（{head[:7]}）に {workflow} の実行がないので起動した。")
    return TURN


def up_to_date(repo: str, number: int) -> bool:
    """PR の head が、merge 先の今の先頭を含んでいるか（取り込み済みか）。"""
    detail = gh_api(f"repos/{repo}/pulls/{number}")
    base, head = detail["base"]["ref"], detail["head"]["sha"]
    compare = gh_api(f"repos/{repo}/compare/{base}...{head}")
    return compare.get("behind_by", 1) == 0


def give_back(repo: str, number: int, label: str, reason: str) -> int:
    """押せなかった PR からラベルを外し、レーンが自分で取り込み直すよう PR に書く。"""
    body = (
        f"`{label}` で develop に追いつかせようとしましたが、GitHub に断られたのでラベルを外しました。"
        "develop を取り込んで push してください（ワークフローのファイルの変更を取り込むときは、"
        "GitHub Actions からは取り込めません）。\n\n"
        f"断られた理由: {reason[:300]}"
    )
    try:
        gh_api(f"repos/{repo}/issues/{number}/labels/{label}", "-X", "DELETE")
        gh_api(f"repos/{repo}/issues/{number}/comments", "-X", "POST", "-f", f"body={body}")
    except GitHubError as e:
        print(f"#{number} のラベルを外せない: {e}", file=sys.stderr)
        return ERROR_GITHUB
    print(f"#{number} から {label} を外した（レーンが自分で取り込み直す）。")
    return TURN


def run_workflow(repo: str, number: int, branch: str, old_head: str, workflow: str) -> int:
    """Update branch のコミットができたら、その PR のブランチで workflow を起動する。"""
    new_head = old_head
    for _ in range(DISPATCH_TRIES):
        time.sleep(DISPATCH_WAIT_SECS)
        try:
            new_head = gh_api(f"repos/{repo}/pulls/{number}")["head"]["sha"]
        except GitHubError as e:
            print(f"#{number} を読み直せない: {e}", file=sys.stderr)
            return ERROR_GITHUB
        if new_head != old_head:
            break
    if new_head == old_head:
        print(f"#{number} の head が変わらない（取り込みがまだ）。{workflow} は起動しない。", file=sys.stderr)
        return ERROR_GITHUB
    try:
        gh_api(f"repos/{repo}/actions/workflows/{workflow}/dispatches", "-X", "POST", "-f", f"ref={branch}")
    except GitHubError as e:
        print(f"{workflow} を {branch} で起動できない: {e}", file=sys.stderr)
        return ERROR_GITHUB
    print(f"{workflow} を {branch}（{new_head[:7]}）で起動した。")
    return TURN


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
