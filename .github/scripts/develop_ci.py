#!/usr/bin/env python3
"""develop の先頭に検査を付け、赤くなったら、入ったばかりの PR に知らせる。

develop は「merge の前に最新を取り込む」を求めない（2026-12-22 から）。別々には通る PR が合わさって
壊れたときに見つけるのは、develop に入ったあとの検査だけなので、それが抜けないようにする。

- `ensure`：GITHUB_TOKEN が有効にした自動マージは github-actions[bot] が merge し、その push では
  ワークフローが起動しない（#682）。develop の先頭に検査の実行がなければ、workflow_dispatch（GITHUB_TOKEN
  からでも起動できる）で起動する。`ci.yml` はいつも、画面の検査は、前の実行から画面が変わったときだけ。
- `report`：develop の検査が落ちたとき、その前に終わった実行が緑なら、そのあいだに入った PR に
  コメントを書く。前も赤なら、もう知らせてあるので書かない。Issue は立てない（docs/security.md の
  「Issue 管理の処理は GitHub Actions に置かない」）。

使い方:
  python3 .github/scripts/develop_ci.py ensure                    # 抜けている検査を develop で起動する
  python3 .github/scripts/develop_ci.py ensure --after-pr 123     # #123 が merge されるのを少し待ってから
  python3 .github/scripts/develop_ci.py report --workflow ci.yml --run-id 456

終わりの値：0 できた・することがない、2 使い方の誤り、3 GitHub を読めない・書けない。
リポジトリは `--repo owner/name` か環境変数 GITHUB_REPOSITORY で決める。標準ライブラリと `gh` だけで動く。
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time

OK, ERROR_USAGE, ERROR_GITHUB = 0, 2, 3

# develop で起動する検査と、起動する条件（前の実行からこの道のりが変わったとき。None はいつも）。
# Apple は入れていない：macOS のランナーが使えないあいだ、終わらない実行が残るため。
# 道のりは、それぞれのワークフローの push の paths と同じ（試験で確かめている）。
CHECKS: dict[str, tuple[str, ...] | None] = {
    "ci.yml": None,
    "a11y-browser.yml": (
        "crates/deck-web/",
        "crates/deck-api/",
        "crates/deck-service/examples/",
        ".github/workflows/a11y-browser.yml",
    ),
    "wasm-size.yml": (
        "crates/deck-web/",
        "crates/deck-api/",
        "crates/deck-pick/",
        "Cargo.toml",
        "Cargo.lock",
        ".github/workflows/wasm-size.yml",
    ),
}
# 落ちていても、赤とは数えない job。audit は新しい脆弱性の公表でも落ち、coverage は unit-tests と同じ試験。
NOT_RED = {"audit", "coverage"}
# GITHUB_TOKEN が有効にした自動マージで、merge した人になる名前。
BOT = "github-actions[bot]"
# --after-pr で merge を待つ間隔（秒）と回数。
MERGE_WAIT_SECS = 5
MERGE_TRIES = 8
# 必須の検査を待っている（blocked）と、この回数続けて返ったら、もう待たない。
BLOCKED_TRIES = 3
# compare が返すファイルの上限。これに届いたら、全部は見えていないとみなす。
COMPARE_FILES_MAX = 300
# 1度に知らせる PR の上限。
REPORT_MAX = 50
# 同じ commit で続けて止められた実行がこの数になったら、起動し直さない（人が止めたか、時間切れを繰り返している）。
CANCELLED_MAX = 2


class GitHubError(Exception):
    pass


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


def branch_runs(repo: str, base: str, workflow: str) -> list[dict]:
    """base の上で動いた実行（新しい順）。base から main への PR の実行は、base の検査ではないので外す。"""
    runs = gh_api(f"repos/{repo}/actions/workflows/{workflow}/runs?branch={base}&per_page=50")
    return [run for run in (runs or {}).get("workflow_runs", []) if run.get("event") != "pull_request"]


def wait_merged(repo: str, number: int) -> bool:
    """PR が github-actions[bot] に merge されたか。自動マージを待っているあいだだけ、少し待つ。

    人が merge した（人が有効にした自動マージを含む）push では、ワークフローがふつうに起動する。ここでも
    起動すると二重になるので、False にする。

    必須の検査がまだなら、すぐには入らないので、待つのをやめる。待つあいだ、auto-merge.yml では同じ PR の
    次の実行（自動マージを外す `hold`）も待たせるため。検査が通ったあとは、ci.yml の after-merge が見る。
    そこでは通った直後に読むので、まだ blocked と返ることを見込んで、1度ではやめない。
    """
    blocked = 0
    for attempt in range(MERGE_TRIES):
        if attempt:
            time.sleep(MERGE_WAIT_SECS)
        pr = gh_api(f"repos/{repo}/pulls/{number}")
        if pr.get("merged"):
            return (pr.get("merged_by") or {}).get("login") == BOT
        if pr.get("state") != "open" or not pr.get("auto_merge"):
            return False
        blocked = blocked + 1 if pr.get("mergeable_state") == "blocked" else 0
        if blocked >= BLOCKED_TRIES:
            return False
    return False


def touched(repo: str, old: str, new: str, paths: tuple[str, ...]) -> bool:
    """old から new までに paths が変わったか。分からないときは、変わったとみなす。"""
    try:
        files = gh_api(f"repos/{repo}/compare/{old}...{new}").get("files") or []
    except GitHubError as e:
        print(f"{old[:7]} からの変更を読めないので、変わったとみなす: {e}", file=sys.stderr)
        return True
    if len(files) >= COMPARE_FILES_MAX:
        return True
    names = [name for f in files for name in (f["filename"], f.get("previous_filename")) if name]
    return any(name.startswith(paths) for name in names)


def pr_touched(repo: str, number: int, paths: tuple[str, ...]) -> bool:
    """PR が paths を変えたか。分からないときは、変えたとみなす。"""
    try:
        files = gh_api(f"repos/{repo}/pulls/{number}/files?per_page=100") or []
    except GitHubError as e:
        print(f"#{number} の変更を読めないので、関わるとみなす: {e}", file=sys.stderr)
        return True
    names = [name for f in files for name in (f["filename"], f.get("previous_filename")) if name]
    return len(files) >= 100 or any(name.startswith(paths) for name in names)


def ensure(repo: str, base: str) -> int:
    """base の先頭に、抜けている検査を起動する。1つ失敗しても、ほかは続ける。"""
    try:
        head = gh_api(f"repos/{repo}/branches/{base}")["commit"]["sha"]
    except GitHubError as e:
        print(f"{base} の先頭を読めない: {e}", file=sys.stderr)
        return ERROR_GITHUB
    code = OK
    for workflow, paths in CHECKS.items():
        try:
            runs = branch_runs(repo, base, workflow)
            # 止められた実行は何も確かめていないので、あるとは数えない。
            if any(run["head_sha"] == head and run.get("conclusion") != "cancelled" for run in runs):
                print(f"{workflow}: {base} の先頭（{head[:7]}）に実行がある。")
                continue
            if sum(run["head_sha"] == head for run in runs) >= CANCELLED_MAX:
                print(f"{workflow}: {base} の先頭（{head[:7]}）の実行が続けて止められている。起動し直さない。")
                continue
            before = next((run["head_sha"] for run in runs if run.get("conclusion") != "cancelled"), None)
            if paths and before and not touched(repo, before, head, paths):
                print(f"{workflow}: 前の実行（{before[:7]}）から、見るものが変わっていない。")
                continue
            gh_api(f"repos/{repo}/actions/workflows/{workflow}/dispatches", "-X", "POST", "-f", f"ref={base}")
            print(f"{workflow}: {base} の先頭（{head[:7]}）に実行がないので起動した。")
        except GitHubError as e:
            print(f"{workflow}: {base} で確かめられない・起動できない: {e}", file=sys.stderr)
            code = ERROR_GITHUB
    return code


def merged_numbers(messages: list[str]) -> list[int]:
    """squash merge のコミットの題（`題 (#12)`）と merge commit の題から、PR の番号を読む（新しい順）。"""
    numbers = []
    for message in messages:
        title = message.split("\n", 1)[0].strip()
        found = re.search(r"\(#(\d+)\)$", title) or re.match(r"Merge pull request #(\d+) ", title)
        if found and int(found.group(1)) not in numbers:
            numbers.append(int(found.group(1)))
    return numbers


def was_red(repo: str, run: dict) -> bool:
    """終わった実行が、知らせる検査で落ちていたか。audit だけの失敗は赤と数えない（数えると、直すまでほかの壊れを知らせない）。"""
    if run["conclusion"] == "success":
        return False
    jobs = gh_api(f"repos/{repo}/actions/runs/{run['id']}/jobs?per_page=100").get("jobs") or []
    if run["conclusion"] == "cancelled":
        # 時間切れなら develop-red が動いて知らせている。人が止めた・待ちのまま置き換わった実行では動かない。
        return any(job["name"] == "develop-red" and job.get("conclusion") == "success" for job in jobs)
    return any(job.get("conclusion") == "failure" and job["name"] not in NOT_RED for job in jobs)


def report(repo: str, base: str, workflow: str, run_id: int) -> int:
    """落ちた実行の前に終わった実行が緑なら、そのあいだに入った PR にコメントを書く。"""
    try:
        run = gh_api(f"repos/{repo}/actions/runs/{run_id}")
        older = [
            r
            for r in branch_runs(repo, base, workflow)
            if r["run_number"] < run["run_number"] and r.get("conclusion") in ("success", "failure", "cancelled")
        ]
        # 止められただけの実行は何も確かめていないので、さらに前を見る。
        before = None
        for one in older:
            if was_red(repo, one):
                print(f"前の実行（{one['html_url']}）も落ちている。もう知らせてあるので書かない。")
                return OK
            if one["conclusion"] != "cancelled":
                before = one
                break
        if before is None:
            print("比べる前の実行がない。知らせない。")
            return OK
        compared = gh_api(f"repos/{repo}/compare/{before['head_sha']}...{run['head_sha']}")
        messages = [c["commit"]["message"] for c in reversed(compared.get("commits") or [])]
        found = merged_numbers(messages)
        # 見る所が決まっている検査では、そこを変えた PR だけに知らせる。
        paths = CHECKS.get(workflow)
        related = [n for n in found if not paths or pr_touched(repo, n, paths)]
        numbers = related[:REPORT_MAX]
        if len(related) > REPORT_MAX:
            print(f"多すぎるので、{'、'.join(f'#{n}' for n in related[REPORT_MAX:])} には知らせない。")
        if not numbers:
            print("緑だった所からのあいだに入った PR がない（外の理由かもしれない）。知らせない。")
            return OK
        listed = "、".join(f"#{n}" for n in found)
        body = (
            f"{base} の検査（{run['name']}）が赤くなりました：{run['html_url']}\n\n"
            f"その前に確かめて緑だったのは `{before['head_sha'][:7]}` で、そのあとに入ったのは {listed} です。"
            "原因と決まったわけではありません。自分の変更が原因なら、ほかの作業より先に直しの PR を出してください。"
        )
    except GitHubError as e:
        print(f"知らせられない: {e}", file=sys.stderr)
        return ERROR_GITHUB
    code = OK
    for number in numbers:
        try:
            gh_api(f"repos/{repo}/issues/{number}/comments", "-X", "POST", "-f", f"body={body}")
            print(f"#{number} に知らせた。")
        except GitHubError as e:
            print(f"#{number} に知らせられない: {e}", file=sys.stderr)
            code = ERROR_GITHUB
    return code


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="develop の先頭に検査を付け、赤くなったら知らせる。")
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY"), help="owner/name")
    parser.add_argument("--base", default="develop", help="見るブランチ（既定 develop）")
    commands = parser.add_subparsers(dest="command", required=True)
    start = commands.add_parser("ensure", help="抜けている検査を起動する")
    start.add_argument("--after-pr", type=int, metavar="番号", help="この PR を bot が merge したときだけ行う（少し待つ）")
    red = commands.add_parser("report", help="落ちた実行を、入ったばかりの PR に知らせる")
    red.add_argument("--workflow", required=True, help="落ちた検査のファイル名")
    red.add_argument("--run-id", required=True, type=int)
    try:
        args = parser.parse_args(argv)
    except SystemExit as e:
        return ERROR_USAGE if e.code else OK
    if not args.repo:
        print("リポジトリが分からない。--repo owner/name を付ける。", file=sys.stderr)
        return ERROR_USAGE
    if args.command == "report":
        return report(args.repo, args.base, args.workflow, args.run_id)
    if args.after_pr is not None:
        try:
            if not wait_merged(args.repo, args.after_pr):
                print(f"#{args.after_pr} は bot が merge していない（まだか、人が merge した）。することはない。")
                return OK
        except GitHubError as e:
            print(f"#{args.after_pr} を読めない: {e}", file=sys.stderr)
            return ERROR_GITHUB
    return ensure(args.repo, args.base)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
