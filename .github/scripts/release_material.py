#!/usr/bin/env python3
"""main へ入れるかを決めるための材料（変わったこと・確かめること）を1枚にまとめる（#252）。

まとめるだけで、入れるかどうかは決めない。main への merge は、これまでどおり利用者が GitHub で行う。

- main にまだない PR と、番号のないコミット。PR の番号は squash の題の終わりの `(#番号)` から引く。
- 変更履歴の下書き。題の頭（`feat`・`fix`・`docs` など）で分け、なければラベルで分ける。題は書き換えない。
- 確かめること：head の検査の結果、PR の本文の「確かめていない」「main の前に」などの行、
  画面・保存の形・設定・`deploy/` を触った PR。
- 公開前の確認：鍵らしい文字列を調べる検査の結果、README とライセンスのファイルがあるか。

読めなかったものは「読めなかった」と出し、終わりの値で分かるようにする。空の一覧は、全部読めたときだけ
「なし」と出す。詳しい読み方は docs/release-material.md。

使い方:
  python3 .github/scripts/release_material.py --head <コミットか枝>          # main に入れる材料（Markdown）
  python3 .github/scripts/release_material.py --base main --head develop --json  # 同じ材料を JSON で

deck-service も、この中身をそのまま組み込んで `--json` で動かす（crates/deck-sources/src/release.rs）。JSON の形と
終わりの値を変えるときは、そちらも直す。

終わりの値（スクリプトから使うとき）:
  0  全部読めた（検査が緑という意味ではない）
  1  材料は出したが、読めなかったものがある
  2  使い方の誤り
  3  比べる2つのコミットか、その差の1ページ目を読めない（材料は出さない）

読むのは GitHub の REST API だけで（`gh api`）、何も書き換えない。リポジトリは `--repo owner/name`、
環境変数 GITHUB_REPOSITORY、git の origin の順に決める。
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time
import unicodedata
from concurrent.futures import ThreadPoolExecutor
from dataclasses import asdict, dataclass, field, replace
from urllib.parse import quote

OK, PARTIAL, ERROR_USAGE, ERROR_GITHUB = 0, 1, 2, 3

# 鍵らしい文字列を調べる検査とみなす名前。
SECRET_CHECK = re.compile(r"secret|gitleaks|trufflehog|秘密", re.IGNORECASE)
PER_PAGE = 100
# GitHub が1つのコミットで返すファイルの上限。これに届いたら、続きがあるかもしれない。
MAX_FILES = 3000
WORKERS = 8
RETRY_WAIT_SECS = 2

# PR の本文の長さの上限（文字と、UTF-8 のバイト）。GitHub は 65536 文字まで。Deck は本文を `gh` の引数で渡し、Linux の
# 引数1つは 128 KiB まで。
PR_BODY_CHARS = 60_000
PR_BODY_BYTES = 120_000

# 変更履歴の見出し（出す順）。
KINDS = {
    "feat": "足したこと",
    "fix": "直したこと",
    "docs": "文書",
    "internal": "中の整理・試験・CI",
    "revert": "取り消したこと",
    "other": "題とラベルから種類が分からないもの",
}
PREFIX_KIND = {
    "feat": "feat",
    "fix": "fix",
    "perf": "fix",
    "docs": "docs",
    "refactor": "internal",
    "test": "internal",
    "chore": "internal",
    "ci": "internal",
    "build": "internal",
    "style": "internal",
    "revert": "revert",
}
# 題で分からないときに見るラベル（前にあるものを先に見る）。
LABEL_KIND = (("bug", "fix"), ("enhancement", "feat"), ("refactor", "internal"), ("chore", "internal"))

# 種類が分からないものを分ける、場所のラベル（前にあるものを先に見る）。
LABEL_PLACE = (
    ("area:deck-web", "画面（Web）"),
    ("area:apple", "iPhone・Mac のアプリ"),
    ("area:deck-cli", "CLI"),
    ("area:deck-service", "サービス"),
)

# 触ったら確かめることが増える場所：(名前, 見出し, 含むもの, 除くもの)。`/` で終わるものはフォルダの中すべて。
AREAS = (
    (
        "web",
        "画面（Web）",
        ("crates/deck-web/", "crates/deck-ui/", "crates/deck-pick/"),
        ("crates/deck-web/tests/", "crates/deck-ui/tests/"),
    ),
    (
        "apple",
        "画面（iPhone・Mac のアプリ。生成した型も含む）",
        ("apps/apple/",),
        ("apps/apple/Tests/", "apps/apple/UITests/", "apps/apple/DeckKit/Tests/", "apps/apple/README.md"),
    ),
    ("schema", "保存の形（`schema.rs`）", ("crates/deck-store/src/sqlite/schema.rs",), ()),
    (
        "settings",
        "設定と、`data_dir` に置くファイル",
        (
            "config.example.json",
            "crates/deck-service/src/config.rs",
            "crates/deck-service/src/agent_config.rs",
            "crates/deck-service/src/harness.rs",
            "crates/deck-service/src/mcp_servers.rs",
            "crates/deck-service/src/mcp/scopes.rs",
            "crates/deck-service/src/service/budget_policy.rs",
            "crates/deck-store/src/data_files.rs",
            "docs/settings.md",
            "docs/agent-config.md",
            "docs/budget-policy.md",
            "docs/claude-accounts.md",
        ),
        (),
    ),
    ("deploy", "`deploy/`", ("deploy/",), ("deploy/tests/",)),
)

PR_AT_END = re.compile(r"\(#(\d+)\)\s*$")
MERGE_TITLE = re.compile(r"^Merge pull request #(\d+) from ")
TITLE_PREFIX = re.compile(r"^([A-Za-z]+)(?:\([^)]*\))?!?[:：]")
CLOSES = r"(?i)\b(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)\b:?[ \t]+"
# 本文のうち、まだ確かめていないこと・main の前にすることを書いた行。main に入ると本番が切り替わるので、
# 「本番の前」も同じ意味で使われている。
TODO_LINE = re.compile(
    r"(?:確かめて|試して)いない|(?:確かめて|試して)いません|未確認|未実施|(?:確認|確かめ)が(?:要る(?!か)|要り|必要)"
    r"|(?:main|本番)`? ?(?:の|[にへ](?:入れる|出す))前"
)
# 行の全体が「ない」と言っている行（「未確認：なし」「確かめていないことは、ありません。」）。行の頭から終わりまでが
# この形のときだけ除く。ほかの項目や但し書きが同じ行にあれば、除かない。
NONE_LINE_MAX = 200
NONE_LINE = re.compile(
    r"^\s*(?:(?:[-*+]|\d+[.)]|#{1,6})\s+)?[*_]*(?:(?:残り|残件)(?:と|・|／|/))?(?:まだ)?"
    r"(?:(?:(?:確かめて|試して)いない|未確認|未実施|(?:確認|確かめ)が(?:要る|必要な))(?:の)?(?:こと|もの|所|点|事項)?"
    r"|(?:main|本番)`? ?(?:の|[にへ](?:入れる|出す))前(?:に(?:確かめる|確認する|する)(?:こと|もの))?)"
    r"[*_]*[ 　]*(?:[：:はもが][、,]?)?[ 　]*[*_]*(?:特に|とくに)?(?:なし|ない|ありません)(?:です)?[*_]*[。.]?[*_]*\s*$"
)
# 試しの Deck・本物の claude・実機・thinkpad で、これから確かめると書いた行（「試しの Deck で本物の claude を通す：要」など）。
# 済んだこと（「確かめた」「通した」）は拾わない。
TRIAL_PLACE = re.compile(r"試しの Deck|本物の `?claude|実機|thinkpad で")
TRIAL_NEED = re.compile(r"手順|確認(?!し|済)|確かめ(?!た|て|まし)|通す")
# 要らないと書いた行（「不要な」のような形容と、「まだ」が続くものは除かない）。
TRIAL_SKIP = re.compile(r"不要(?![なに])(?!.*まだ)")
# 要るとはっきり書いた行。同じ行に別の項目の「不要」があっても出す。
TRIAL_SURE = re.compile(r"(?<![不必重主])要\**(?=[。、（(・ ]|$)|要る(?!か)|必要(?:が|で)?ある|必要で")
# 確かめる場所に触れた行。上の決まりで要るとも要らないとも読めないものは、落とさずに別の欄に出す。
PLACE_MENTION = re.compile(
    r"試しの ?Deck|本物の `?[Cc]laude\b|実機|thinkpad|macOS"
    r"|(?:Mac|iPhone) ?[での][^、。]{0,6}(?:確認|確かめ|ビルド|build|試験|テスト)"
)
# PR のテンプレートの見出し。
TEMPLATE_HEADING = re.compile(r"^#+ 確かめたこと（.*の要否）$")
HEADING = re.compile(r"^\s{0,3}(#{1,6})\s")
# 本文の終わりに付く区切り・署名・`Refs` の行。節をまとめて取るときに除く。
FOOTER = re.compile(r"^\s*(?:-{3,}|_?(?:🤖 )?Generated (?:by|with) .*|(?:Refs|Closes|Fixes) #\d+)\s*$")
# 囲みの始まり。印のあとに ` があるものは、1行で閉じたコードなので囲みではない。
FENCE = re.compile(r"^\s*(?:[-*+]\s+|\d+[.)]\s+)?(`{3,}(?=[^`]*$)|~{3,})")
LIST_ITEM = re.compile(r"^\s*(?:[-*+]|\d+[.)])\s")


class GitHubError(Exception):
    pass


class NotFound(GitHubError):
    pass


@dataclass
class Commit:
    sha: str
    title: str
    message: str
    merge: bool = False


@dataclass
class Change:
    """1つの PR か、PR の番号のない1つのコミット。"""

    title: str
    commits: list[str]
    number: int | None = None
    kind: str = "other"
    labels: list[str] = field(default_factory=list)
    # コミットの文に `Closes` などがあり、main に入ると GitHub が閉じる Issue。
    closes: list[int] = field(default_factory=list)
    # PR の本文だけに書いてある Issue。main 向けでない PR の本文では、GitHub は閉じない。
    closes_in_body: list[int] = field(default_factory=list)
    # 触った場所（AREAS の名前）。None は読めなかった。
    areas: list[str] | None = None
    # 本文の、確かめることの行。None は本文を読めなかった。
    todo: list[str] | None = None
    # 本文の、確かめる場所に触れているが、要るかどうかを読み取れない行。todo と一緒に読めなくなる。
    unsure: list[str] = field(default_factory=list)
    notes: list[str] = field(default_factory=list)


@dataclass
class Checks:
    # 必須の検査の名前 → 結果（success・failure など。running はまだ、missing は見つからない）。
    # 入れる先の枝の決まりから読めた名前だけが並ぶ。
    required: dict[str, str]
    # 必須でない検査のうち、成功していないもの。
    others: dict[str, str]
    # 鍵らしい文字列を調べる検査。空なら、その検査がない。
    secret: dict[str, str]
    # 枝の決まりを読み切れたか。False なら、`required` にない必須の検査があるかもしれない。
    known: bool = True
    # 走った検査の全部。
    ran: dict[str, str] = field(default_factory=dict)


@dataclass
class Material:
    repo: str
    base: str
    base_sha: str
    head: str
    head_sha: str
    total_commits: int
    # base にあって head にないコミットの数。
    behind: int
    prs: list[Change] = field(default_factory=list)
    unnumbered: list[Change] = field(default_factory=list)
    checks: Checks | None = None
    # リポジトリの直下の README とライセンスのファイル名（なければ空）。None は読めなかった。
    readme: list[str] | None = None
    license: list[str] | None = None
    # 「触った所」の場所がリポジトリにあるか。読み切れなかったときは True（節を出す）。
    has_areas: bool = True
    # 読めなかったもの。空のときだけ、材料は欠けていない。
    unread: list[str] = field(default_factory=list)


# ---- GitHub を読む ----


def run_gh(path: str) -> str:
    """`gh api <path>` の出力。読むだけ（GET）。GitHub に触る所はここだけで、試験では差し替える。"""
    try:
        return subprocess.run(
            ["gh", "api", "--method", "GET", path], check=True, capture_output=True, text=True, timeout=60
        ).stdout
    except FileNotFoundError as e:
        raise GitHubError("gh が見つからない") from e
    except subprocess.CalledProcessError as e:
        detail = e.stderr.strip() or str(e)
        kind = NotFound if "HTTP 404" in detail else GitHubError
        raise kind(f"gh api {path}: {detail}") from e
    except subprocess.TimeoutExpired as e:
        raise GitHubError(f"gh api {path}: 時間切れ") from e


def gh_api(path: str):
    """読んだ JSON。何百回も読むので、一時的な失敗は1回だけ読み直す（4xx は読み直しても同じ）。"""
    try:
        out = run_gh(path)
    except GitHubError as e:
        if "HTTP 4" in str(e):
            raise
        time.sleep(RETRY_WAIT_SECS)
        out = run_gh(path)
    try:
        return json.loads(out)
    except ValueError as e:
        raise GitHubError(f"gh api {path}: 返事が JSON でない") from e


def resolve(repo: str, ref: str) -> str:
    return gh_api(f"repos/{repo}/commits/{quote(ref, safe='/')}?per_page=1")["sha"]


def read_commits(repo: str, base_sha: str, head_sha: str) -> tuple[list[Commit], int, int, list[str]]:
    """head にあって base にないコミット（古い順）、その数、base だけのコミットの数、読めなかったもの。

    compare は1回に全部を返さないので、`total_commits` に届くまでページを読む。2ページ目からの失敗では、
    読めた分を返す。
    """
    commits: dict[str, Commit] = {}
    total = behind = 0
    page = 1
    while True:
        path = f"repos/{repo}/compare/{base_sha}...{head_sha}?per_page={PER_PAGE}&page={page}"
        try:
            data = gh_api(path)
        except GitHubError as e:
            if page == 1:
                raise
            missing = f"コミットの一覧の続き（{total} 件のうち {len(commits)} 件まで読めた）: {e}"
            return list(commits.values()), total, behind, [missing]
        if page == 1:
            total, behind = data["total_commits"], data["behind_by"]
        for item in data["commits"]:
            message = item["commit"]["message"]
            commits[item["sha"]] = Commit(
                sha=item["sha"],
                title=message.split("\n", 1)[0].strip(),
                message=message,
                merge=len(item.get("parents", [])) > 1,
            )
        if len(commits) >= total:
            return list(commits.values()), total, behind, []
        if not data["commits"]:
            missing = f"コミットの一覧（GitHub は {total} 件と答えたが、{len(commits)} 件しか返さない）"
            return list(commits.values()), total, behind, [missing]
        page += 1


def read_files(repo: str, sha: str) -> list[str]:
    """コミットが触ったファイル。名前を変えたときは前の名前も含む。"""
    files: list[str] = []
    page = count = 0
    while True:
        page += 1
        batch = gh_api(f"repos/{repo}/commits/{sha}?per_page={PER_PAGE}&page={page}").get("files", [])
        for item in batch:
            files.append(item["filename"])
            if item.get("previous_filename"):
                files.append(item["previous_filename"])
        count += len(batch)
        if len(batch) < PER_PAGE:
            return files
        if count >= MAX_FILES:
            raise GitHubError(f"{sha[:7]} のファイルが {MAX_FILES} 件以上あり、全部は読めない")


def read_required(repo: str, branch: str) -> tuple[list[str], list[str]]:
    """`branch` へ入れるのに必須の検査の名前と、読めなかったもの。ruleset と branch protection の両方を読む。"""
    names: list[str] = []
    unread: list[str] = []
    ref = quote(branch, safe="/")
    try:
        page = 1
        while True:
            rules = gh_api(f"repos/{repo}/rules/branches/{ref}?per_page={PER_PAGE}&page={page}")
            for rule in rules:
                if rule["type"] == "required_status_checks":
                    names += [check["context"] for check in rule["parameters"]["required_status_checks"]]
            if len(rules) < PER_PAGE:
                break
            page += 1
    except GitHubError as e:
        unread.append(f"{branch} の必須の検査（ruleset）: {e}")
    what = f"{branch} の必須の検査（branch protection）"
    try:
        # protection の API は管理者でないと設定があっても 404 になるので、読み取りの権限で返る枝の情報から読む。
        data = gh_api(f"repos/{repo}/branches/{ref}")
        protection = (data.get("protection") or {}).get("required_status_checks")
        if protection is None:
            unread.append(f"{what}: 返事に protection.required_status_checks がない")
        else:
            names += protection.get("contexts", []) + [check["context"] for check in protection.get("checks", [])]
    except GitHubError as e:
        unread.append(f"{what}: {e}")
    return list(dict.fromkeys(names)), unread


def read_checks(repo: str, sha: str, required: list[str], known: bool) -> Checks:
    runs: list[dict] = []
    page = 1
    while True:
        data = gh_api(f"repos/{repo}/commits/{sha}/check-runs?per_page={PER_PAGE}&page={page}")
        runs.extend(data["check_runs"])
        if len(runs) >= data["total_count"]:
            return judge_checks(runs, required, known)
        if not data["check_runs"]:
            raise GitHubError(f"検査が {data['total_count']} 件のうち {len(runs)} 件しか返らない")
        page += 1


# ---- 読んだものから材料を作る（GitHub は読まない） ----


def judge_checks(runs: list[dict], required: list[str], known: bool = True) -> Checks:
    """同じ名前の検査が複数あるとき（push と PR など）は、いちばん悪い結果をその検査の結果にする。"""

    def result(run: dict) -> str:
        return (run.get("conclusion") or "unknown") if run.get("status") == "completed" else "running"

    def rank(value: str) -> int:
        return {"skipped": 0, "neutral": 0, "success": 1, "running": 2}.get(value, 3)

    worst: dict[str, str] = {}
    for run in runs:
        name, value = run["name"], result(run)
        if name not in worst or rank(value) > rank(worst[name]):
            worst[name] = value
    return Checks(
        required={name: worst.get(name, "missing") for name in required},
        others={n: v for n, v in sorted(worst.items()) if n not in required and rank(v) > 1},
        secret={n: v for n, v in sorted(worst.items()) if SECRET_CHECK.search(n)},
        known=known,
        ran=dict(sorted(worst.items())),
    )


def pr_number(title: str) -> int | None:
    m = PR_AT_END.search(title) or MERGE_TITLE.match(title)
    return int(m.group(1)) if m else None


def kind_of(title: str, labels: list[str]) -> str:
    if title.startswith("Revert "):
        return "revert"
    m = TITLE_PREFIX.match(title)
    if m and m.group(1).lower() in PREFIX_KIND:
        return PREFIX_KIND[m.group(1).lower()]
    for label, kind in LABEL_KIND:
        if label in labels:
            return kind
    # `documentation` と `ci` は触ったファイルから自動で付く（.github/labeler.yml）。機能の PR が文書も直すと
    # 付くので、コードの区画（`area:`）のラベルがないときだけ種類とみなす。
    if not any(label.startswith("area:") for label in labels):
        if "ci" in labels:
            return "internal"
        if "documentation" in labels:
            return "docs"
    return "other"


def place_of(change: Change) -> str:
    return next((name for label, name in LABEL_PLACE if label in change.labels), "そのほか")


def strip_comments(body: str) -> str:
    """本文から、画面に出ない HTML のコメントを除く。コードの中の `<!--` と、閉じていないものは残す。"""
    body = body.replace("\r\n", "\n")
    return re.sub(r"(`[^`\n]*`)|<!--.*?-->", lambda m: m.group(1) or "", body, flags=re.DOTALL)


def closing_issues(repo: str, text: str) -> list[int]:
    """`Closes #番号`・`Fixes #番号` などの形で書いてある Issue。"""
    target = rf"(?:#|{re.escape(repo)}#|https://github\.com/{re.escape(repo)}/issues/)(\d+)"
    return sorted({int(n) for n in re.findall(CLOSES + target, text)})


def strip_code(body: str) -> str:
    """コードの囲みを除く（囲みの中の `Fixes #番号` では、GitHub は Issue を閉じない）。"""
    body = re.sub(r"^\s*(`{3,}(?=[^`\n]*$)|~{3,}).*?(?:^\s*\1|\Z)", "", body, flags=re.DOTALL | re.MULTILINE)
    return re.sub(r"`[^`\n]*`", "", body)


def is_todo(line: str) -> bool:
    # NONE_LINE は空白が長く続くと照合が長さの2乗で遅くなるので、長い行には当てずに出す。
    if len(line) <= NONE_LINE_MAX and NONE_LINE.match(line):
        return False
    if TODO_LINE.search(line):
        return True
    if not TRIAL_PLACE.search(line):
        return False
    return bool(TRIAL_SURE.search(line) or (TRIAL_NEED.search(line) and not TRIAL_SKIP.search(line)))


def todo_lines(body: str) -> list[str]:
    """本文の、確かめることの行。見出しならその節を、ほかは続く箇条書きや折り返しを一緒に取る（表は行だけ）。"""
    lines = [line.rstrip() for line in strip_comments(body).split("\n")]
    fenced = in_fence(lines)
    out: list[str] = []
    i = 0
    while i < len(lines):
        start = i
        i += 1
        if not is_todo(lines[start]):
            continue
        if HEADING.match(lines[start]) and not fenced[start]:
            i = end_of_section(lines, fenced, start)
        elif not fenced[start] and not lines[start].lstrip().startswith("|"):
            i = end_of_list(lines, fenced, start)
        out += [line for line in lines[start:i] if line and not FOOTER.match(line)]
    return out


def unsure_lines(body: str) -> list[str]:
    """確かめる場所に触れた行のうち、`todo_lines` にも「不要」にも入らないもの。言い回しの漏れをここで受ける。"""
    known = set(todo_lines(body))
    lines = (line.rstrip() for line in strip_comments(body).split("\n"))
    return [
        line
        for line in lines
        if PLACE_MENTION.search(line)
        and line not in known
        and not TRIAL_SKIP.search(line)
        and not TEMPLATE_HEADING.match(line)
    ]


def in_fence(lines: list[str]) -> list[bool]:
    """行ごとに、コードの囲み（始まりと終わりの行を含む）の中か。中の `#` や `-` は見出しや箇条書きではない。"""
    out, mark = [], None
    for line in lines:
        fence = FENCE.match(line)
        if mark is None:
            mark = fence.group(1) if fence else None
            out.append(mark is not None)
        else:
            out.append(True)
            if line.strip().startswith(mark) and not line.strip().strip(mark[0]):
                mark = None
    return out


def end_of_section(lines: list[str], fenced: list[bool], start: int) -> int:
    """見出しの節の終わり。同じ深さか浅い見出しで終わる。深い見出しは節の中。"""
    depth = len(HEADING.match(lines[start]).group(1))
    for i in range(start + 1, len(lines)):
        following = None if fenced[i] else HEADING.match(lines[i])
        if following and len(following.group(1)) <= depth:
            return i
    return len(lines)


def end_of_list(lines: list[str], fenced: list[bool], start: int) -> int:
    """見つけた行に続くものの終わり。すぐ続く行と、空行のあとの箇条書き・字下げした行・コードの囲みを含む。"""

    def indent(line: str) -> int:
        return len(line) - len(line.lstrip())

    # 箇条書きの項目なら、その項目より深いものだけが中身。
    base = indent(lines[start]) if LIST_ITEM.match(lines[start]) else None
    after_blank = False
    for i in range(start + 1, len(lines)):
        line = lines[i]
        if fenced[i]:
            after_blank = False
            continue
        if not line:
            after_blank = True
            continue
        item = LIST_ITEM.match(line)
        if HEADING.match(line) or (item and base is not None and indent(line) <= base):
            return i
        if after_blank and not item and indent(line) <= (base or 0):
            return i
        after_blank = False
    return len(lines)


def areas_of(files: list[str]) -> list[str]:
    def under(path: str, places: tuple[str, ...]) -> bool:
        return any(path.startswith(p) if p.endswith("/") else path == p for p in places)

    return [name for name, _, inside, outside in AREAS if any(under(f, inside) and not under(f, outside) for f in files)]


# ---- 集める ----


def attempt(what: str, read):
    """読めれば (値, None)、読めなければ (None, 読めなかったものの1行)。PR でない番号（404）はそのまま投げる。"""
    try:
        return read(), None
    except NotFound:
        raise
    except GitHubError as e:
        return None, f"{what}: {e}"


def collect(repo: str, base: str, head: str) -> Material:
    base_sha, head_sha = resolve(repo, base), resolve(repo, head)
    commits, total, behind, unread = read_commits(repo, base_sha, head_sha)
    material = Material(repo, base, base_sha, head, head_sha, total, behind, unread=unread)

    def read_pr(number: int):
        try:
            return attempt(f"#{number} の題・本文・ラベル", lambda: gh_api(f"repos/{repo}/pulls/{number}"))
        except NotFound:
            return "not-a-pr", None

    def read_areas(commit: Commit):
        what = f"{commit.sha[:7]}（{commit.title}）の触ったファイル"
        try:
            return attempt(what, lambda: read_files(repo, commit.sha))
        except NotFound as e:
            return None, f"{what}: {e}"

    numbers = list(dict.fromkeys(n for n in (pr_number(c.title) for c in commits) if n is not None))
    with ThreadPoolExecutor(WORKERS) as pool:
        details = dict(zip(numbers, pool.map(read_pr, numbers)))
        files = dict(zip((c.sha for c in commits), pool.map(read_areas, commits)))
    material.unread += [e for _, e in details.values() if e] + [e for _, e in files.values() if e]

    prs: dict[int, Change] = {}
    for commit in commits:
        number = pr_number(commit.title)
        detail = details[number][0] if number is not None else None
        if number is None or detail == "not-a-pr":
            change = Change(title=commit.title, commits=[], todo=[], kind=kind_of(commit.title, []))
            if commit.merge:
                change.notes.append("マージコミット")
            if number is not None:
                change.notes.append(f"#{number} は PR ではない")
            material.unnumbered.append(change)
        elif number in prs:
            change = prs[number]
        else:
            change = prs[number] = describe_pr(repo, number, commit, detail)
        change.commits.append(commit.sha)
        change.closes = sorted({*change.closes, *closing_issues(repo, commit.message)})
        change.closes_in_body = [n for n in change.closes_in_body if n not in change.closes]
        touched = files[commit.sha][0]
        if touched is None or (change.areas is None and len(change.commits) > 1):
            change.areas = None
        else:
            found = {*(change.areas or []), *areas_of(touched)}
            change.areas = [name for name, *_ in AREAS if name in found]
    material.prs = list(prs.values())

    required, unread_required = read_required(repo, base)
    material.unread += unread_required
    try:
        material.checks = read_checks(repo, head_sha, required, not unread_required)
    except GitHubError as e:
        material.unread.append(f"head の検査の結果: {e}")
    try:
        tree = gh_api(f"repos/{repo}/git/trees/{head_sha}?recursive=1")
        files_in_head = [item["path"] for item in tree["tree"] if item["type"] == "blob"]
        material.has_areas = bool(tree.get("truncated")) or bool(areas_of(files_in_head))
        names = [path for path in files_in_head if "/" not in path]
        material.readme = [n for n in names if re.match(r"readme(\.|$)", n, re.IGNORECASE)]
        material.license = [n for n in names if re.match(r"(licen[sc]e|copying)([.\-]|$)", n, re.IGNORECASE)]
    except GitHubError as e:
        material.unread.append(f"リポジトリの直下のファイルの一覧: {e}")
    return material


def describe_pr(repo: str, number: int, commit: Commit, detail: dict | None) -> Change:
    if detail is None:
        # 題はコミットから分かるので、PR を読めなくても一覧からは落とさない。
        title = PR_AT_END.sub("", commit.title).strip()
        return Change(title=title, commits=[], number=number, kind=kind_of(title, []))
    title, body = detail["title"], detail.get("body") or ""
    labels = [label["name"] for label in detail.get("labels", [])]
    change = Change(
        title=title,
        commits=[],
        number=number,
        kind=kind_of(title, labels),
        labels=labels,
        closes_in_body=closing_issues(repo, f"{title}\n{strip_code(strip_comments(body))}"),
        todo=todo_lines(body),
        unsure=unsure_lines(body),
    )
    if not detail.get("merged_at"):
        change.notes.append("この PR は merge されていない（中身だけが head にある）")
    return change


# ---- 出す ----


CHECK_WORDS = {
    "success": "成功",
    "failure": "失敗",
    "cancelled": "打ち切り",
    "timed_out": "時間切れ",
    "skipped": "飛ばした",
    "running": "まだ終わっていない",
    "missing": "見つからない（前の検査を待っているか、この head では走っていない）",
}


def check_word(value: str) -> str:
    return CHECK_WORDS.get(value, value)


def results(checks: dict[str, str]) -> str:
    return "、".join(f"{name}（{check_word(value)}）" for name, value in checks.items()) or "なし"


def name_of(change: Change) -> str:
    return f"#{change.number}" if change.number else f"`{change.commits[0][:7]}`"


def line_of(change: Change) -> str:
    notes = "".join(f"（{note}）" for note in change.notes)
    return f"- {name_of(change)} {change.title}{notes}"


def closes_of(change: Change) -> str:
    parts = [f"#{n}" for n in change.closes] + [f"#{n}（自動では閉じない）" for n in change.closes_in_body]
    return f" → {'・'.join(parts)}" if parts else ""


def issue_list(numbers: set[int]) -> str:
    return "、".join(f"#{n}" for n in sorted(numbers)) or "なし"


def none_or_unread(unread: list[str]) -> str:
    return f"読めた範囲ではなし（読めなかったもの：{'、'.join(unread)}）" if unread else "なし"


def markdown(m: Material) -> str:
    changes = m.prs + m.unnumbered
    # コミットの一覧が欠けていると、どの節も「なし」とは言えない。
    counted = sum(len(c.commits) for c in changes)
    lost = [f"コミット {m.total_commits - counted} 件"] if counted < m.total_commits else []
    no_body = lost + [name_of(c) for c in changes if c.todo is None]
    no_files = lost + [name_of(c) for c in changes if c.areas is None]

    out = [f"# {m.base} に入れる前の材料（{m.repo}）", ""]
    if m.unread:
        out += [f"**読めなかったものが {len(m.unread)} 件あり、この材料は欠けている。**", ""]
        out += [f"- 読めなかった：{item}" for item in m.unread] + [""]
    out += [
        f"- 入れる先：`{m.base}`（`{m.base_sha[:7]}`）",
        f"- 入れるもの：`{m.head}`（`{m.head_sha[:7]}`）",
        f"- {m.base} にまだないコミット：{m.total_commits} 件（PR {len(m.prs)} 件、番号のないコミット {len(m.unnumbered)} 件"
        + (f"、{lost[0]}は読めなかった）" if lost else "）"),
    ]
    if m.behind:
        out.append(f"- {m.base} にあって、入れるものにないコミット：{m.behind} 件")

    out += ["", "## 確かめること", "", "### 検査", ""]
    if m.checks is None:
        out.append("- 読めなかった")
    else:
        out += [f"- `{name}`（必須）：{check_word(value)}" for name, value in m.checks.required.items()]
        if not m.checks.known and m.checks.required:
            out.append("- 枝の決まりを読み切れなかったので、ほかにも必須の検査があるかもしれない")
        elif not m.checks.required:
            out.append("- 必須の検査は決められていない" if m.checks.known else "- 必須の検査が分からない")
        if m.checks.required or m.checks.known:
            out.append(f"- 必須でない検査で、成功していないもの：{results(m.checks.others)}")
        else:
            out.append(f"- 走った検査：{results(m.checks.ran)}")

    out += ["", "### 本文に「確かめていない」「main の前に」などと書いた PR", ""]
    noted = [c for c in changes if c.todo]
    for change in noted:
        out += [line_of(change), ""] + [f"  > {line}" for line in change.todo or []] + [""]
    if no_body or not noted:
        out.append(f"- {'ほかは' if noted else ''}{none_or_unread(no_body)}")
    out += ["", "### 試しの Deck・実機・Mac に触れているが、要るかどうかを読み取れない行", ""]
    unsure = [c for c in changes if c.unsure]
    for change in unsure:
        out += [line_of(change), ""] + [f"  > {line}" for line in change.unsure] + [""]
    if no_body or not unsure:
        out.append(f"- {'ほかは' if unsure else ''}{none_or_unread(no_body)}")
    if changes:
        out += ["", "書いた人が気づいたことだけなので、この2つの欄にない PR も、確かめ終えたとは限らない。"]

    if m.has_areas or any(c.areas for c in changes):
        out += ["", "### 触った所"]
        for name, heading, *_ in AREAS:
            touched = [c for c in changes if c.areas and name in c.areas]
            out += ["", f"**{heading}**（{len(touched)} 件）", ""] + [line_of(c) for c in touched]
            if no_files or not touched:
                out.append(f"- {'ほかは' if touched else ''}{none_or_unread(no_files)}")

    out += ["", "## 公開前の確認", ""]
    if m.checks is None:
        out.append("- 鍵らしい文字列：読めなかった")
    elif not m.checks.secret:
        out.append("- 鍵らしい文字列：見ていない（調べる検査が CI にない）")
    else:
        out.append(f"- 鍵らしい文字列：{results(m.checks.secret)}")
    for heading, names in (("README", m.readme), ("ライセンスのファイル", m.license)):
        state = "読めなかった" if names is None else "、".join(f"`{n}`" for n in names) or "ない"
        out.append(f"- {heading}：{state}")

    out += ["", "## 変更履歴の下書き"]
    for kind, heading in KINDS.items():
        group = [c for c in changes if c.kind == kind and "マージコミット" not in c.notes]
        if group and kind != "other":
            out += ["", f"### {heading}（{len(group)} 件）", ""] + [line_of(c) for c in group]
        elif group:
            out += ["", f"### {heading}（{len(group)} 件、場所ごと）"]
            for place in [*(name for _, name in LABEL_PLACE), "そのほか"]:
                here = [c for c in group if place_of(c) == place]
                if here:
                    out += ["", f"**{place}**（{len(here)} 件）", ""] + [line_of(c) for c in here]
    if not changes:
        out += ["", f"- {none_or_unread(lost)}"]

    out += ["", f"## {m.base} にまだない PR と、閉じると書いてある Issue", ""]
    by_commit = {n for c in changes for n in c.closes}
    by_body = {n for c in changes for n in c.closes_in_body} - by_commit
    partial = f"（読めた範囲。読めなかったもの：{'、'.join(no_body)}）" if no_body else ""
    out += [
        f"- main に入ると GitHub が閉じる（コミットの文にある）：{issue_list(by_commit)}{partial}",
        f"- 自動では閉じない（PR の本文だけにある。閉じてよければ、main への PR の本文に `Closes` を書く）：{issue_list(by_body)}{partial}",
        "",
    ]
    for change in m.prs:
        unread = "（本文を読めなかった）" if change.todo is None else ""
        out.append(line_of(change) + closes_of(change) + unread)
    if lost or not m.prs:
        out.append(f"- {'ほかは' if m.prs else ''}{none_or_unread(lost)}")
    out += ["", "## 番号のないコミット", ""]
    for change in m.unnumbered:
        out.append(line_of(change) + closes_of(change))
    if lost or not m.unnumbered:
        out.append(f"- {'ほかは' if m.unnumbered else ''}{none_or_unread(lost)}")
    return "\n".join(out) + "\n"


# 写した文のうち、GitHub が人・Issue・HTML として読む文字と、その全角。`&` は文字の番号（`&#64;` など）の頭だけ。
LIVE = (
    # Markdown の打ち消し。残すと、`GH\-12` が GitHub の上では GH-12 に戻る。
    (re.compile(r"\\"), "＼"),
    (re.compile(r"&(?=#?\w+;)"), "＆"),
    (re.compile(r"@"), "＠"),
    (re.compile(r"<"), "＜"),
    (re.compile(r"#(?=\d)"), "＃"),
    (re.compile(r"(?i)(?<![a-z])(GH)-(?=\d)"), r"\1－"),
    (re.compile(r"://"), "：//"),
)


def inert(text: str) -> str:
    """PR の題や本文の写しを、GitHub に出しても何も起きない文にする：人に知らせない、Issue を閉じない、後ろを
    隠さない。コードの中かどうかは見分けない（前の行の書き方しだいで GitHub の見え方とずれるため）。"""
    # 見えない文字を先に除く。あとで除くと、`@` と名前の間に挟んだものが消えて、効く形に戻る。
    text = "".join(c for c in text if c in "\n\t" or unicodedata.category(c) not in ("Cc", "Cf", "Zl", "Zp"))
    for live, dead in LIVE:
        text = live.sub(dead, text)
    return text


def inert_material(m: Material) -> Material:
    """GitHub や人が書いた文を [`inert`] にした写し。スクリプトが自分で書く `#番号` は、リンクのまま残る。"""

    def change(c: Change) -> Change:
        todo = None if c.todo is None else [inert(line) for line in c.todo]
        return replace(c, title=inert(c.title), todo=todo, unsure=[inert(line) for line in c.unsure])

    def named(checks: dict[str, str]) -> dict[str, str]:
        return {inert(name): value for name, value in checks.items()}

    return replace(
        m,
        prs=[change(c) for c in m.prs],
        unnumbered=[change(c) for c in m.unnumbered],
        checks=m.checks
        and replace(
            m.checks,
            required=named(m.checks.required),
            others=named(m.checks.others),
            secret=named(m.checks.secret),
            ran=named(m.checks.ran),
        ),
        unread=[inert(item) for item in m.unread],
    )


def pr_body(m: Material) -> str:
    """main への PR の本文に入れる材料。長すぎれば行の切れ目で切り、切ったと書く。"""
    note = "\n**長いので、ここまでにした。続きは Deck の画面か、このスクリプトで見る。**\n"
    chars, size = PR_BODY_CHARS - len(note), PR_BODY_BYTES - len(note.encode())
    out = []
    for line in markdown(inert_material(m)).splitlines(keepends=True):
        chars, size = chars - len(line), size - len(line.encode())
        if chars < 0 or size < 0:
            return "".join(out) + note
        out.append(line)
    return "".join(out)


def ref_name(text: str) -> str:
    # 空の名前では、1つのコミットではなく一覧の API を読んでしまう。
    if not text.strip():
        raise argparse.ArgumentTypeError("枝かコミットの名前が空")
    return text


def repo_from_git() -> str | None:
    try:
        url = subprocess.run(
            ["git", "remote", "get-url", "origin"], check=True, capture_output=True, text=True
        ).stdout.strip()
    except (FileNotFoundError, subprocess.CalledProcessError):
        return None
    m = re.search(r"[/:]([^/:]+)/([^/]+?)(?:\.git)?/?$", url)
    return f"{m.group(1)}/{m.group(2)}" if m else None


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="main へ入れるかを決めるための材料を1枚にまとめる。")
    parser.add_argument("--base", default="main", type=ref_name, help="入れる先の枝かコミット（既定 main）")
    parser.add_argument("--head", required=True, type=ref_name, help="入れるもの（枝かコミット）")
    parser.add_argument("--repo", help="owner/name（省くと GITHUB_REPOSITORY か git の origin）")
    parser.add_argument("--json", action="store_true", help="Markdown の代わりに JSON で出す")
    try:
        args = parser.parse_args(argv)
    except SystemExit as e:
        return ERROR_USAGE if e.code else 0
    repo = args.repo or os.environ.get("GITHUB_REPOSITORY") or repo_from_git()
    if not repo:
        print("リポジトリが分からない。--repo owner/name を付ける。", file=sys.stderr)
        return ERROR_USAGE
    try:
        material = collect(repo, args.base, args.head)
    except GitHubError as e:
        print(f"GitHub を読めない: {e}", file=sys.stderr)
        return ERROR_GITHUB
    except (KeyError, TypeError) as e:
        # そのまま落ちると終わりの値が 1（材料は出した）と重なる。
        print(f"GitHub の返事の形が思っていたものと違う: {e!r}", file=sys.stderr)
        return ERROR_GITHUB
    if args.json:
        data = {
            "complete": not material.unread,
            **asdict(material),
            "markdown": markdown(material),
            "pr_body": pr_body(material),
        }
        print(json.dumps(data, ensure_ascii=False, indent=2))
    else:
        print(markdown(material), end="")
    if material.unread:
        print(f"読めなかったものが {len(material.unread)} 件ある。", file=sys.stderr)
        return PARTIAL
    return OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
