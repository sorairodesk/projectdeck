"""release_material.py の試験（CI の format の job で回す）。`gh` の返事は偽物に替え、GitHub は読まない。"""

import io
import json
import re
import sys
import time
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import release_material  # noqa: E402
from release_material import (  # noqa: E402
    ERROR_GITHUB,
    ERROR_USAGE,
    OK,
    PARTIAL,
    GitHubError,
    NotFound,
    areas_of,
    closing_issues,
    collect,
    inert,
    judge_checks,
    kind_of,
    main,
    markdown,
    pr_body,
    pr_number,
    todo_lines,
    unsure_lines,
)

REPO = "o/r"
BASE, HEAD = "b" * 40, "f" * 40


def run(name: str, conclusion: str | None = "success", status: str = "completed") -> dict:
    return {"name": name, "status": status, "conclusion": conclusion}


class FakeGitHub:
    """`gh api <path>` の偽物。commits は (題, 触ったファイル) の並びで、古い順。"""

    def __init__(self, commits, prs=None, runs=None, root=("README.md",), required=("test", "format")):
        self.commits = [
            {
                "sha": f"{i:040x}",
                "commit": {"message": message},
                "parents": [{}],
                "files": [{"filename": f} for f in files],
            }
            for i, (message, files) in enumerate(commits, start=1)
        ]
        self.prs = prs or {}
        self.runs = [run("test"), run("format")] if runs is None else runs
        self.root = root
        # main の ruleset が求める検査と、branch protection が求める検査（None は設定なし）。
        self.required = required
        self.protection: list[str] | None = None
        self.total = len(self.commits)
        self.behind = 0
        # この形の道のりは、いつも失敗する。
        self.broken: list[str] = []
        self.calls: list[str] = []

    def __call__(self, path: str) -> str:
        self.calls.append(path)
        if any(re.search(pattern, path) for pattern in self.broken):
            raise GitHubError(f"gh api {path}: HTTP 502")
        return json.dumps(self.answer(path))

    def answer(self, path: str):
        def page(items: list) -> list:
            size = int(re.search(r"per_page=(\d+)", path).group(1))
            n = int((re.search(r"[?&]page=(\d+)", path) or [None, 1])[1])
            return items[(n - 1) * size : n * size]

        path_only = path.split("?")[0].removeprefix(f"repos/{REPO}/")
        if path_only == "rules/branches/main":
            checks = [{"context": name} for name in self.required]
            rules = [{"type": "required_status_checks", "parameters": {"required_status_checks": checks}}]
            return page([{"type": "pull_request"}, *(rules if checks else [])])
        if path_only == "branches/main":
            names = self.protection or []
            checks = {"contexts": names, "checks": [{"context": name} for name in names]}
            return {"protection": {"enabled": self.protection is not None, "required_status_checks": checks}}
        if path_only == "commits/main":
            return {"sha": BASE}
        if path_only in ("commits/develop", f"commits/{HEAD}"):
            return {"sha": HEAD}
        if path_only == f"compare/{BASE}...{HEAD}":
            return {"total_commits": self.total, "behind_by": self.behind, "commits": page(self.commits)}
        if path_only == f"commits/{HEAD}/check-runs":
            return {"total_count": len(self.runs), "check_runs": page(self.runs)}
        if path_only == f"git/trees/{HEAD}":
            return {"tree": [{"path": name, "type": "blob"} for name in self.root]}
        if m := re.fullmatch(r"commits/(\w{40})", path_only):
            commit = next(c for c in self.commits if c["sha"] == m.group(1))
            return {**commit, "files": page(commit["files"])}
        if m := re.fullmatch(r"pulls/(\d+)", path_only):
            if int(m.group(1)) not in self.prs:
                raise NotFound(f"gh api {path}: HTTP 404")
            return self.prs[int(m.group(1))]
        raise AssertionError(f"知らない道のり: {path}")


def pr(title: str, body: str = "", labels=(), merged: bool = True) -> dict:
    return {
        "title": title,
        "body": body,
        "labels": [{"name": name} for name in labels],
        "merged_at": "2026-12-20T00:00:00Z" if merged else None,
    }


class WithFake(unittest.TestCase):
    def use(self, fake: FakeGitHub) -> FakeGitHub:
        for target in (
            mock.patch.object(release_material, "run_gh", fake),
            mock.patch.object(release_material.time, "sleep"),
        ):
            target.start()
            self.addCleanup(target.stop)
        return fake

    def run_main(self, *extra: str) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = main(["--repo", REPO, "--head", "develop", *extra])
        return code, out.getvalue(), err.getvalue()


class Collect(WithFake):
    def test_more_than_250_commits_are_all_read(self):
        self.use(FakeGitHub([(f"変更 {n} (#{n})", []) for n in range(1, 262)], {n: pr(f"変更 {n}") for n in range(1, 262)}))
        m = collect(REPO, "main", "develop")
        self.assertEqual([c.number for c in m.prs], list(range(1, 262)))
        self.assertEqual((m.total_commits, m.unread), (261, []))

    def test_commits_without_a_number_are_listed_apart(self):
        fake = FakeGitHub(
            [("feat: 足す (#1)", []), ("fix: 直に入れた", ["deploy/deckctl"]), ("docs: 番号は Issue (#9)", [])],
            {1: pr("feat: 足す")},
        )
        self.use(fake)
        m = collect(REPO, "main", "develop")
        self.assertEqual([c.number for c in m.prs], [1])
        self.assertEqual([c.title for c in m.unnumbered], ["fix: 直に入れた", "docs: 番号は Issue (#9)"])
        self.assertEqual(m.unnumbered[1].notes, ["#9 は PR ではない"])
        self.assertEqual(m.unread, [])
        # 触った所と変更履歴からも落とさない。
        text = markdown(m)
        self.assertIn("**`deploy/`**（1 件）\n\n- `0000000` fix: 直に入れた", text)
        self.assertIn("### 直したこと（1 件）\n\n- `0000000` fix: 直に入れた", text)

    def test_two_commits_of_one_pr_are_one_line(self):
        fake = FakeGitHub([("前半 (#1)", ["deploy/x"]), ("後半 (#1)", ["config.example.json"])], {1: pr("題")})
        self.use(fake)
        m = collect(REPO, "main", "develop")
        self.assertEqual(len(m.prs), 1)
        self.assertEqual((len(m.prs[0].commits), m.prs[0].areas), (2, ["settings", "deploy"]))

    def test_areas_are_unread_when_one_of_two_commits_is(self):
        for broken in (1, 2):
            fake = self.use(FakeGitHub([("前半 (#1)", ["deploy/x"]), ("後半 (#1)", ["deploy/x"])], {1: pr("題")}))
            fake.broken = [rf"commits/{broken:040x}\?"]
            self.assertIsNone(collect(REPO, "main", "develop").prs[0].areas)

    def test_merge_commit_is_not_in_the_changelog(self):
        fake = FakeGitHub([("Merge branch 'develop'", [])])
        fake.commits[0]["parents"] = [{}, {}]
        self.use(fake)
        text = markdown(collect(REPO, "main", "develop"))
        self.assertEqual(text.count("Merge branch 'develop'（マージコミット）"), 1)

    def test_unmerged_pr_is_marked(self):
        self.use(FakeGitHub([("写し (#1)", [])], {1: pr("写し", merged=False)}))
        self.assertIn("merge されていない", markdown(collect(REPO, "main", "develop")))

    def test_all_files_of_a_big_commit_are_read(self):
        files = [f"crates/deck-api/src/{n}.rs" for n in range(150)] + ["crates/deck-store/src/sqlite/schema.rs"]
        self.use(FakeGitHub([("大きい (#1)", files)], {1: pr("大きい")}))
        self.assertEqual(collect(REPO, "main", "develop").prs[0].areas, ["schema"])

    def test_old_name_of_a_renamed_file_counts(self):
        fake = self.use(FakeGitHub([("移す (#1)", ["tools/deckctl"])], {1: pr("移す")}))
        fake.commits[0]["files"][0]["previous_filename"] = "deploy/deckctl"
        self.assertEqual(collect(REPO, "main", "develop").prs[0].areas, ["deploy"])

    def test_title_and_closes_come_from_the_pr_and_the_commit(self):
        fake = FakeGitHub([("古い題 (Fixes #7) (#1)", [])], {1: pr("今の題 [`x`]", "Closes #8\n\nRefs #9")})
        self.use(fake)
        change = collect(REPO, "main", "develop").prs[0]
        self.assertEqual((change.title, change.closes, change.closes_in_body), ("今の題 [`x`]", [7], [8]))
        # main 向けでない PR の本文の Closes は GitHub が無視するので、閉じると言わない。
        out = self.run_main()[1]
        self.assertIn("GitHub が閉じる（コミットの文にある）：#7\n", out)
        self.assertIn("に `Closes` を書く）：#8\n", out)
        self.assertIn("- #1 今の題 [`x`] → #7・#8（自動では閉じない）", out)

    def test_only_reads(self):
        with mock.patch.object(release_material.subprocess, "run") as sub:
            sub.return_value.stdout = "{}"
            release_material.gh_api("repos/o/r")
        self.assertEqual(sub.call_args.args[0], ["gh", "api", "--method", "GET", "repos/o/r"])


class Unread(WithFake):
    """読めなかったものを「なし」や「問題なし」と出さない。"""

    def test_compare_fails_halfway(self):
        fake = self.use(FakeGitHub([(f"変更 (#{n})", []) for n in range(1, 151)], {n: pr("変更") for n in range(1, 151)}))
        fake.broken = [r"compare/.*page=2$"]
        code, out, err = self.run_main()
        self.assertEqual(code, PARTIAL)
        self.assertIn("**読めなかったものが 1 件あり、この材料は欠けている。**", out)
        self.assertIn("コミットの一覧の続き（150 件のうち 100 件まで読めた）", out)
        self.assertIn("150 件（PR 100 件、番号のないコミット 0 件、コミット 50 件は読めなかった）", out)
        self.assertNotIn("- なし", out)
        self.assertIn("読めなかったものが 1 件", err)

    def test_fewer_commits_than_github_says(self):
        fake = self.use(FakeGitHub([("変更 (#1)", [])], {1: pr("変更")}))
        fake.total = 5
        m = collect(REPO, "main", "develop")
        self.assertIn("5 件と答えたが、1 件しか返さない", m.unread[0])

    def test_nothing_is_printed_when_the_list_cannot_be_read(self):
        fake = self.use(FakeGitHub([("変更 (#1)", [])], {1: pr("変更")}))
        for broken in (r"compare/", r"commits/main", r"commits/develop"):
            fake.broken = [broken]
            code, out, err = self.run_main()
            self.assertEqual((code, out), (ERROR_GITHUB, ""), broken)
            self.assertIn("GitHub を読めない", err)

    def test_answer_in_another_shape_is_not_partial(self):
        fake = self.use(FakeGitHub([]))
        with mock.patch.object(fake, "answer", return_value={}):
            code, out, err = self.run_main()
        self.assertEqual((code, out), (ERROR_GITHUB, ""))
        self.assertIn("返事の形", err)

    def test_pr_that_cannot_be_read_stays_in_the_list(self):
        fake = self.use(FakeGitHub([("feat: 足す (#1)", []), ("fix: 直す (#2)", [])], {1: pr("feat: 足す"), 2: pr("fix: 直す")}))
        fake.broken = [r"pulls/2$"]
        code, out, _ = self.run_main()
        self.assertEqual(code, PARTIAL)
        self.assertIn("- #2 fix: 直す（本文を読めなかった）", out)
        self.assertEqual(out.count("読めた範囲ではなし（読めなかったもの：#2）"), 2)

    def test_files_that_cannot_be_read(self):
        fake = self.use(FakeGitHub([("feat: 足す (#1)", [])], {1: pr("feat: 足す")}, root=("README.md", "deploy/x")))
        fake.broken = [rf"commits/{1:040x}\?"]
        code, out, _ = self.run_main()
        self.assertEqual(code, PARTIAL)
        self.assertEqual(out.count("- 読めた範囲ではなし（読めなかったもの：#1）"), len(release_material.AREAS))

    def test_too_many_files(self):
        self.use(FakeGitHub([("大きい (#1)", ["a"] * 3000)], {1: pr("大きい")}))
        self.assertIn("3000 件以上あり", collect(REPO, "main", "develop").unread[0])

    def test_fewer_checks_than_github_says(self):
        fake = self.use(FakeGitHub([]))
        with mock.patch.object(fake, "answer", wraps=fake.answer) as answer:
            real = fake.answer._mock_wraps
            answer.side_effect = lambda p: {**real(p), "total_count": 9} if "check-runs" in p else real(p)
            m = collect(REPO, "main", "develop")
        self.assertIsNone(m.checks)
        self.assertIn("9 件のうち 2 件", m.unread[0])

    def test_not_found_is_told_apart_from_other_errors(self):
        for stderr, kind in (("gh: Not Found (HTTP 404)", NotFound), ("gh: Forbidden (HTTP 403)", GitHubError)):
            error = release_material.subprocess.CalledProcessError(1, "gh", stderr=stderr)
            with mock.patch.object(release_material.subprocess, "run", side_effect=error):
                with self.assertRaises(GitHubError) as raised:
                    release_material.gh_api("repos/o/r")
            self.assertIs(type(raised.exception), kind)

    def test_checks_and_root_files_that_cannot_be_read(self):
        fake = self.use(FakeGitHub([]))
        fake.broken = [r"check-runs", r"git/trees"]
        code, out, _ = self.run_main()
        self.assertEqual(code, PARTIAL)
        self.assertIn("### 検査\n\n- 読めなかった", out)
        self.assertIn("- 鍵らしい文字列：読めなかった", out)
        self.assertIn("- README：読めなかった", out)
        self.assertIn("- ライセンスのファイル：読めなかった", out)

    def test_one_transient_failure_is_retried(self):
        fake = self.use(FakeGitHub([("feat: 足す (#1)", [])], {1: pr("feat: 足す")}))
        failed = []

        def flaky(path: str) -> str:
            if "pulls/1" in path and not failed:
                failed.append(path)
                raise GitHubError("HTTP 502")
            return fake(path)

        with mock.patch.object(release_material, "run_gh", flaky):
            self.assertEqual(self.run_main()[0], OK)
        self.assertEqual(len(failed), 1)


class Checks(WithFake):
    def test_worst_result_of_the_same_name(self):
        checks = judge_checks([run("test", "failure"), run("test"), run("format"), run("axe", "failure"), run("hold", "skipped")], ["test", "format"])
        self.assertEqual(checks.required, {"test": "failure", "format": "success"})
        self.assertEqual(checks.others, {"axe": "failure"})

    def test_running_and_missing_are_not_success(self):
        checks = judge_checks([run("test", None, "in_progress"), run("test")], ["test", "format"])
        self.assertEqual(checks.required, {"test": "running", "format": "missing"})

    def test_a_run_without_a_result_is_not_success(self):
        self.assertEqual(judge_checks([run("test", None), run("test")], ["test", "format"]).required["test"], "unknown")

    def test_running_is_shown_and_is_not_an_error(self):
        self.use(FakeGitHub([], runs=[run("test", None, "queued"), run("format")]))
        code, out, _ = self.run_main()
        self.assertEqual(code, OK)
        self.assertIn("- `test`（必須）：まだ終わっていない", out)

    def test_more_checks_than_one_page(self):
        self.use(FakeGitHub([], runs=[run(f"n{i}") for i in range(120)] + [run("test"), run("format", "failure")]))
        checks = collect(REPO, "main", "develop").checks
        self.assertEqual(checks.required, {"test": "success", "format": "failure"})

    def test_secret_scan(self):
        self.use(FakeGitHub([]))
        self.assertIn("- 鍵らしい文字列：見ていない（調べる検査が CI にない）", self.run_main()[1])
        self.use(FakeGitHub([], runs=[run("gitleaks", "failure")]))
        self.assertIn("- 鍵らしい文字列：gitleaks（失敗）", self.run_main()[1])


class Required(WithFake):
    def checks_text(self, fake: FakeGitHub) -> str:
        self.use(fake)
        return self.run_main()[1].split("### 検査\n\n")[1].split("\n\n")[0]

    def test_names_come_from_the_rules_and_the_protection(self):
        fake = FakeGitHub([], runs=[run("build"), run("lint", "failure")], required=("build",))
        fake.protection = ["build", "lint"]
        self.assertEqual(
            self.checks_text(fake),
            "- `build`（必須）：成功\n- `lint`（必須）：失敗\n- 必須でない検査で、成功していないもの：なし",
        )

    def test_no_required_check_is_not_unknown(self):
        text = self.checks_text(FakeGitHub([], runs=[run("build", "failure")], required=()))
        self.assertEqual(text, "- 必須の検査は決められていない\n- 必須でない検査で、成功していないもの：build（失敗）")

    def test_unreadable_rules_show_only_what_ran(self):
        fake = FakeGitHub([], runs=[run("build"), run("lint", "failure")])
        fake.broken = [r"rules/branches", r"branches/main$"]
        self.use(fake)
        code, out, _ = self.run_main()
        self.assertEqual(code, PARTIAL)
        self.assertIn("- 必須の検査が分からない\n- 走った検査：build（成功）、lint（失敗）\n", out)
        self.assertNotIn("見つからない", out)

    def test_one_unreadable_side_is_not_none(self):
        fake = FakeGitHub([], required=())
        fake.broken = [r"branches/main$"]
        self.assertIn("- 必須の検査が分からない", self.checks_text(fake))
        fake = FakeGitHub([])
        fake.broken = [r"branches/main$"]
        self.assertIn("ほかにも必須の検査があるかもしれない", self.checks_text(fake))

    def read_with_branch(self, answer) -> tuple[list[str], list[str]]:
        """ruleset は空で、枝の情報の返事が `answer`（文字列なら 404 の文）のときに読めるもの。"""

        def fake(path: str) -> str:
            if "rules/branches" in path:
                return json.dumps([])
            self.assertEqual(path, f"repos/{REPO}/branches/main")
            if isinstance(answer, str):
                raise NotFound(f"gh api {path}: gh: {answer} (HTTP 404)")
            return json.dumps(answer)

        with mock.patch.object(release_material, "run_gh", fake):
            return release_material.read_required(REPO, "main")

    def test_a_branch_that_cannot_be_read_is_unknown(self):
        for answer in ("Not Found", "Branch not found", {}, {"protection": {"enabled": False}}):
            with self.subTest(answer=answer):
                names, unread = self.read_with_branch(answer)
                self.assertEqual((names, len(unread)), ([], 1))

    def test_names_come_from_the_branch(self):
        for contexts in ([], ["build"]):
            with self.subTest(contexts=contexts):
                checks = {"contexts": contexts, "checks": [{"context": name} for name in contexts]}
                protection = {"enabled": bool(contexts), "required_status_checks": checks}
                self.assertEqual(self.read_with_branch({"protection": protection}), (contexts, []))

    def test_touched_places_are_left_out_of_a_repository_without_them(self):
        self.use(FakeGitHub([("足す (#1)", ["src/a"])], {1: pr("足す")}))
        self.assertNotIn("### 触った所", self.run_main()[1])
        self.use(FakeGitHub([], root=("README.md", "crates/deck-web/src/a.rs")))
        self.assertIn("### 触った所", self.run_main()[1])


class Output(WithFake):
    def test_nothing_to_release(self):
        self.use(FakeGitHub([], root=("README.md", "LICENSE")))
        code, out, _ = self.run_main()
        self.assertEqual(code, OK)
        self.assertIn("main にまだないコミット：0 件", out)
        self.assertIn("## 変更履歴の下書き\n\n- なし", out)
        self.assertIn("- ライセンスのファイル：`LICENSE`", out)

    def test_json(self):
        self.use(FakeGitHub([("feat: 足す (#1)", ["deploy/x"])], {1: pr("feat: 足す", "main の前に見る")}))
        code, out, _ = self.run_main("--json")
        data = json.loads(out)
        self.assertEqual(code, OK)
        self.assertEqual((data["complete"], data["head_sha"], data["license"]), (True, HEAD, []))
        self.assertEqual(data["prs"][0]["todo"], ["main の前に見る"])
        self.assertEqual((data["prs"][0]["kind"], data["prs"][0]["areas"]), ("feat", ["deploy"]))
        # deck-service が読む2つ（crates/deck-sources/src/release.rs）。
        self.assertEqual(data["markdown"], self.run_main()[1])
        self.assertIn("- #1 feat: 足す", data["pr_body"])

    def test_copied_text_does_nothing_on_github(self):
        for line, want in (
            ("Closes #12 と fixes: o/r#3", "Closes ＃12 と fixes: o/r＃3"),
            ("closes gh-5", "closes gh－5"),
            ("resolved https://github.com/o/r/issues/4", "resolved https：//github.com/o/r/issues/4"),
            # 日本語・/・閉じ忘れた ` の直後と、コードの中。
            ("さん@someone、cc/@org/team、` 閉じ忘れ `@a", "さん＠someone、cc/＠org/team、` 閉じ忘れ `＠a"),
            ("\\`Closes #1\\` と `Closes #2`", "＼`Closes ＃1＼` と `Closes ＃2`"),
            ("Closes GH\\-12、https:\\/\\/github.com、日本語GH-12、high-5", "Closes GH＼-12、https:＼/＼/github.com、日本語GH－12、high-5"),
            # 見えない文字を挟んだもの、文字の番号で書いたもの、後ろを隠すもの。
            ("@\u200bsomeone Clo\u200bses #12 #\u200b13", "＠someone Closes ＃12 ＃13"),
            ("&#64;someone Closes &#35;12 A&B", "＆＃64;someone Closes ＆＃35;12 A&B"),
            ("題 <!-- 隠す", "題 ＜!-- 隠す"),
        ):
            self.assertEqual(inert(line), want)

    def test_pr_body_keeps_only_its_own_links(self):
        body = "macOS は未確認。cc @someone\n実機は Closes #12"
        self.use(FakeGitHub([("fix: 直す Closes #9 (#1)", [])], {1: pr("fix: 直す Closes #9", body)}))
        out = pr_body(collect(REPO, "main", "develop"))
        self.assertIn("- #1 fix: 直す Closes ＃9", out)
        self.assertIn("  > 実機は Closes ＃12", out)
        self.assertNotIn("@", out)
        self.assertNotRegex(out, r"(?i)(close|fix|resolve)[sd]?:?\s+#")

    def test_pr_body_is_cut_at_a_line(self):
        titles = [(f"fix: {'長' * 100} (#{n})", []) for n in range(1, 91)]
        self.use(FakeGitHub(titles, {n: pr(f"fix: {'長' * 100}") for n in range(1, 91)}))
        material = collect(REPO, "main", "develop")
        with mock.patch.object(release_material, "PR_BODY_BYTES", 20_000):
            body = pr_body(material)
        self.assertLessEqual(len(body.encode()), 20_000)
        self.assertTrue(body.endswith("で見る。**\n"))
        self.assertIn(f"- #1 fix: {'長' * 100}\n", body)
        self.assertEqual(pr_body(material), markdown(material))

    def test_json_says_when_it_is_incomplete(self):
        fake = self.use(FakeGitHub([]))
        fake.broken = [r"check-runs"]
        code, out, _ = self.run_main("--json")
        data = json.loads(out)
        self.assertEqual((code, data["complete"], data["checks"]), (PARTIAL, False, None))

    def test_unsure_lines_have_their_own_section(self):
        self.use(FakeGitHub([("足す (#1)", [])], {1: pr("足す", "deckctl は実機では動かしていません。")}))
        out = self.run_main()[1]
        self.assertIn("要るかどうかを読み取れない行\n\n- #1 足す\n\n  > deckctl は実機では動かしていません。", out)
        self.assertIn("などと書いた PR\n\n- なし", out)

    def test_unknown_kind_is_grouped_by_place(self):
        fake = FakeGitHub([("看板を直す (#1)", []), ("何か (#2)", [])], {1: pr("看板を直す", labels=["area:deck-web"]), 2: pr("何か")})
        self.use(fake)
        out = self.run_main()[1]
        self.assertIn("**画面（Web）**（1 件）\n\n- #1 看板を直す", out)
        self.assertIn("**そのほか**（1 件）\n\n- #2 何か", out)

    def test_usage(self):
        with redirect_stderr(io.StringIO()):
            self.assertEqual(main([]), ERROR_USAGE)
            self.assertEqual(main(["--head", ""]), ERROR_USAGE)

    def test_commits_only_in_base_are_counted(self):
        self.use(FakeGitHub([])).behind = 3
        self.assertIn("main にあって、入れるものにないコミット：3 件", self.run_main()[1])


class Reading(unittest.TestCase):
    def test_pr_number(self):
        self.assertEqual(pr_number("直す (#95) (#729)"), 729)
        self.assertEqual(pr_number("Merge pull request #641 from o/develop"), 641)
        self.assertIsNone(pr_number("直す（#95）"))
        self.assertIsNone(pr_number("直す (#95) の続き"))

    def test_kind(self):
        for title, labels, kind in (
            ("feat: x", [], "feat"),
            ("fix(web)!: x", ["enhancement"], "fix"),
            ("docs：x", [], "docs"),
            ("CI: x", [], "internal"),
            ('Revert "feat: x (#1)"', [], "revert"),
            ("Apple: x", ["bug"], "fix"),
            ("x", ["documentation"], "docs"),
            ("x", ["ci", "documentation"], "internal"),
            ("x", ["documentation", "ci", "area:deck-web"], "other"),
        ):
            self.assertEqual(kind_of(title, labels), kind, title)

    def test_closing_issues(self):
        self.assertEqual(closing_issues(REPO, "Closes #1、fixes: #2\nResolves o/r#3 Refs #4 Closes other/x#5"), [1, 2, 3])
        self.assertEqual(closing_issues(REPO, "closed https://github.com/o/r/issues/6"), [6])
        self.assertEqual(closing_issues(REPO, "Closes なし（#7 は残す）"), [])

    def test_closes_in_code_or_comment_does_not_count(self):
        body = "<!-- Closes #1 -->\n`Fixes #2`\n```\nFixes #3\n```\nFixes #4"
        change = release_material.describe_pr(REPO, 9, None, pr("題", body))
        self.assertEqual(change.closes_in_body, [4])

    def test_todo_lines(self):
        body = "\n".join(
            [
                "<!-- main の前に書く -->",
                "- 手元で確かめていました。",
                "- main の前に見てもらう所：",
                "  - 看板",
                "  - 設定",
                "- 別の話",
                "macOS は**未確認**。",
                "ブラウザでは確かめていません",
                "## まだ確かめていないこと",
                "",
                "### 端末",
                "1. 実機",
                "---",
                "_Generated by x_",
                "## How",
                "main に入れる前に Preview",
            ]
        )
        self.assertEqual(
            todo_lines(body),
            [
                "- main の前に見てもらう所：",
                "  - 看板",
                "  - 設定",
                "macOS は**未確認**。",
                "ブラウザでは確かめていません",
                "## まだ確かめていないこと",
                "### 端末",
                "1. 実機",
                "main に入れる前に Preview",
            ],
        )

    def test_lines_that_say_there_is_nothing_are_not_todo(self):
        for line in (
            "未確認：なし",
            "残りと未確認: なし",
            "確かめていないことは、ありません。",
            "- 未確認の点はない。",
            "- **未確認**：なし",
            "## 未確認：なし",
            "main の前に確かめること：特になし",
        ):
            body = f"{line}\n\n- 関係のない箇条書き"
            self.assertEqual((todo_lines(body), unsure_lines(body)), ([], []), line)
        self.assertEqual(todo_lines("- 未確認：なし\n  - 関係のない箇条書き"), [])

    def test_lines_with_something_left_are_still_todo(self):
        for line in (
            "未確認：macOS",
            "A は未確認。B はなし",
            "未確認：なし（macOS は別）",
            "未確認：A。ほかはない",
            "確かめていないことは、ありませんか",
            "macOS の未確認はない",
        ):
            self.assertEqual(todo_lines(line), [line])

    def test_a_very_long_line_is_not_matched_against_none(self):
        line = "未確認" + "　" * 8000 + "x"
        start = time.monotonic()
        self.assertEqual(todo_lines(line), [line])
        self.assertLess(time.monotonic() - start, 1)

    def test_todo_section_with_a_code_block(self):
        body = "## main の前に確かめること\n1. 開く\n```sh\n# 記録\njournalctl\n```\n2. 届く\n## How\nx"
        self.assertEqual(todo_lines(body), body.split("\n")[:-2])

    def test_todo_list_with_wrapped_items_and_code(self):
        body = "main の前に確かめること：\n\n- 高さ\n  （閉じたカード）\n- コマンド\n\n  ```\n- x\n  ```\n\n- 知らせ\n\n次の段落"
        self.assertEqual(todo_lines(body), [line for line in body.split("\n")[:-1] if line])
        body = "- main の前に：\n\n  続きの段落\n  1. 開く\n- 別の項目"
        self.assertEqual(todo_lines(body), ["- main の前に：", "  続きの段落", "  1. 開く"])

    def test_todo_keeps_what_follows_without_a_colon(self):
        for body in (
            "- main の前に、看板の高さと\n  通知の並びを見る",
            "- main の前に確かめること\n  - 看板",
            "本番の前に1回通します。次を足します。\n\n- 選ぶ\n- 再開する",
        ):
            self.assertEqual(todo_lines(body), [line for line in body.split("\n") if line])

    def test_todo_in_a_table_takes_only_that_row(self):
        self.assertEqual(todo_lines("| a | b |\n| 1 | 未確認 |\n| 2 | 済み |"), ["| 1 | 未確認 |"])

    def test_todo_with_hash_in_code_of_a_list(self):
        body = "main の前に：\n- 開く\n```sh\n# 記録\n```\n- 届く"
        self.assertEqual(todo_lines(body), body.split("\n"))
        body = "## 本番の前に\n````\n```\n# x\n```\n````\n- 届く"
        self.assertEqual(todo_lines(body), body.split("\n"))

    def test_todo_on_the_trial_deck(self):
        for line in (
            "- 試しの Deck で本物の claude を通す：**要**。起動の形が変わるため。",
            "- 実機: 要",
            "## 本物の claude での確かめ（develop のあと、別の仕事）",
            "### thinkpad の試しの Deck で本物の claude を通す手順",
            "- 本物の `claude` での確認は一覧へ",
            "## thinkpad での確かめ（本物の ntfy）",
            "- 実機：Mac か iPhone のアプリで、前の名前で保存した企画の表示を見る必要がある。",
            "- 偽の claude：不要。試しの Deck で本物の claude を通す：**要**。起動の引数を変えたため。",
            "- 実機：画面は変えていないので不要。Duet と Muse のチャットからの確認は要。",
            "- 実機：Mac は不要、iPhone は要。",
            "- 試しの Deck での確認：要（本番の設定の変更は不要）",
            "- 実機で不要な通知が出ないことを確認する",
            "手順（thinkpad で）：",
            "- 実機で通す",
            "- 試しの Deck で本物の claude を通す確認：この PR には不要。有効にする前には必要で、まだ行っていない。",
        ):
            self.assertEqual(todo_lines(line), [line])
        for line in (
            "## 確かめたこと（偽の claude・試しの Deck・実機の要否）",
            "- 試しの Deck で本物の claude を通す：不要（文書だけ）",
            "- 試しの Deck で本物の claude を通して確かめた",
            "- 実機で確認した",
            "- 実機で確認済み",
            "- 実機で確かめました",
            "- 実機の要点は重要。",
            "- 実機では動かない",
            "- 偽の claude で確認する",
        ):
            self.assertEqual(todo_lines(line), [], line)

    def test_lines_that_cannot_be_judged_are_not_dropped(self):
        for line in (
            "- 本物の claude での基準取りはまだ（本人の許可待ち）。",
            "deckctl は実機（thinkpad）では動かしていません。",
            "## 変えた画面（Mac での確認は別のタスク）",
            "入ったら Mac の build と test が要る",
            "実機：要です",
            "- 試しの Deck で本物の claude を通して確かめた",
        ):
            self.assertEqual((todo_lines(line), unsure_lines(line)), ([], [line]))
        for line in (
            "## 確かめたこと（偽の claude・試しの Deck・実機の要否）",
            "- 試しの Deck で本物の claude を通す：不要（文書だけ）",
            "- iPhone・Mac の画面に欄を足す",
            "- 試しの Deck で本物の claude を通す：**要**。",
        ):
            self.assertEqual(unsure_lines(line), [], line)

    def test_code_closed_on_one_line_is_not_a_fence(self):
        body = "```deck-cli x```\n## main の前に確かめること\n- a\n- b\n## How\nFixes #3"
        self.assertEqual(todo_lines(body), ["## main の前に確かめること", "- a", "- b"])
        self.assertEqual(release_material.describe_pr(REPO, 9, None, pr("題", body)).closes_in_body, [3])

    def test_todo_after_an_unclosed_comment_mark(self):
        self.assertEqual(todo_lines("印は `<!--` で書く。\nmacOS は未確認 <!-- 隠す -->"), ["macOS は未確認"])
        self.assertEqual(todo_lines("<!-- 閉じ忘れ\n実機は未実施"), ["実機は未実施"])

    def test_todo_words(self):
        for line in ("まだ試していない", "mainの前に見る", "main へ入れる前に見る", "`main` の前に見る", "本番に出す前に1回", "実機での確認が要ります"):
            self.assertEqual(todo_lines(line), [line])
        for line in ("確かめていました", "確かめていなかった", "確かめが要るかの判定", "domain の話"):
            self.assertEqual(todo_lines(line), [])

    def test_areas(self):
        self.assertEqual(areas_of(["crates/deck-web/tests/a.rs", "docs/lanes.md", "deploy/tests/x"]), [])
        self.assertEqual(areas_of(["crates/deck-web/src/a.rs", "apps/apple/Shared/B.swift"]), ["web", "apple"])
        self.assertEqual(areas_of(["crates/deck-service/src/mcp/scopes.rs"]), ["settings"])
        self.assertEqual(areas_of(["crates/deck-service/src/service/budget_policy.rs"]), ["settings"])
        self.assertEqual(areas_of(["crates/deck-store/src/sqlite/schema.rs"]), ["schema"])
        self.assertEqual(areas_of(["crates/deck-store/src/sqlite/schema.rs.bak"]), [])


if __name__ == "__main__":
    unittest.main()
