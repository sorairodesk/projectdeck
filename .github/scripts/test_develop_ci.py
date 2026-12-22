"""develop_ci.py の決め方の試験。GitHub は読まない（読む所は gh_api を差し替える）。

使い方: python3 -m unittest discover -s .github/scripts -p 'test_*.py'
"""

from __future__ import annotations

import unittest

import develop_ci
from develop_ci import ERROR_GITHUB, ERROR_USAGE, OK, GitHubError, main, merged_numbers

HEAD = "h" * 40


class Fake(unittest.TestCase):
    """gh_api の代わり。answers は道のりの一部 → 答え（例外なら投げる。list なら順に返し、最後を繰り返す）。"""

    def setUp(self):
        self.calls = []
        self.answers = {"/branches/develop": {"commit": {"sha": HEAD}}}
        self._gh, self._sleep = develop_ci.gh_api, develop_ci.time.sleep

        def fake(path, *extra):
            self.calls.append((path, extra))
            if "POST" in extra:
                return None
            for part, value in self.answers.items():
                if part in path:
                    if isinstance(value, list):
                        value = value.pop(0) if len(value) > 1 else value[0]
                    if isinstance(value, Exception):
                        raise value
                    return value
            raise AssertionError(f"思わぬ呼び出し: {path}")

        develop_ci.gh_api = fake
        develop_ci.time.sleep = lambda _: None

    def tearDown(self):
        develop_ci.gh_api, develop_ci.time.sleep = self._gh, self._sleep

    def runs(self, workflow, *runs):
        self.answers[f"/workflows/{workflow}/runs"] = {"workflow_runs": list(runs)}

    def started(self):
        return [p.split("/workflows/")[1].split("/")[0] for p, _ in self.calls if p.endswith("/dispatches")]

    def comments(self):
        return [(p.split("/issues/")[1].split("/")[0], e[-1]) for p, e in self.calls if p.endswith("/comments")]


def run(sha, event="push", **kw):
    return {"head_sha": sha, "event": event, "html_url": f"https://example.test/{sha}", **kw}


class Ensure(Fake):
    def ensure(self, *extra):
        return main(["--repo", "o/r", "ensure", *extra])

    def test_starts_only_what_is_missing(self):
        self.runs("ci.yml", run("old"))
        self.runs("a11y-browser.yml", run("old"))
        self.runs("wasm-size.yml", run(HEAD))
        self.answers["/compare/old..."] = {"files": [{"filename": "crates/deck-web/src/lib.rs"}]}
        self.assertEqual(self.ensure(), OK)
        self.assertEqual(self.started(), ["ci.yml", "a11y-browser.yml"])
        self.assertIn(("repos/o/r/actions/workflows/ci.yml/dispatches", ("-X", "POST", "-f", "ref=develop")), self.calls)

    def test_screen_checks_wait_for_a_screen_change(self):
        for workflow in develop_ci.CHECKS:
            self.runs(workflow, run("old"))
        self.answers["/compare/old..."] = {"files": [{"filename": "crates/deck-service/src/lib.rs"}]}
        self.assertEqual(self.ensure(), OK)
        self.assertEqual(self.started(), ["ci.yml"])

    def test_a_cancelled_run_is_not_compared_with(self):
        self.runs("ci.yml", run(HEAD))
        self.runs("a11y-browser.yml", run("mid", conclusion="cancelled"), run("old", conclusion="success"))
        self.runs("wasm-size.yml", run(HEAD))
        self.answers["/compare/old..."] = {"files": [{"filename": "crates/deck-web/src/lib.rs"}]}
        self.assertEqual(self.ensure(), OK)
        self.assertEqual(self.started(), ["a11y-browser.yml"])

    def test_a_moved_file_and_a_cut_list_count_as_a_change(self):
        for files in (
            [{"filename": "docs/a.md", "previous_filename": "crates/deck-web/a.md"}],
            [{"filename": f"docs/{n}.md"} for n in range(300)],
        ):
            self.answers["/compare/"] = {"files": files}
            self.assertTrue(develop_ci.touched("o/r", "old", HEAD, ("crates/deck-web/",)))
        self.answers["/compare/"] = GitHubError("読めない")
        self.assertTrue(develop_ci.touched("o/r", "old", HEAD, ("crates/deck-web/",)))

    def test_a_pull_request_from_develop_is_not_a_develop_run(self):
        self.runs("ci.yml", run(HEAD, event="pull_request"))
        self.runs("a11y-browser.yml", run(HEAD))
        self.runs("wasm-size.yml", run(HEAD))
        self.assertEqual(self.ensure(), OK)
        self.assertEqual(self.started(), ["ci.yml"])

    def test_one_failure_does_not_stop_the_rest(self):
        self.answers["/workflows/ci.yml/runs"] = GitHubError("読めない")
        self.runs("a11y-browser.yml")
        self.runs("wasm-size.yml", run(HEAD))
        self.assertEqual(self.ensure(), ERROR_GITHUB)
        self.assertEqual(self.started(), ["a11y-browser.yml"])

    def test_after_pr_waits_for_the_auto_merge(self):
        for workflow in develop_ci.CHECKS:
            self.runs(workflow, run(HEAD))
        self.runs("ci.yml")
        waiting = {"merged": False, "state": "open", "auto_merge": {}}
        # 自動マージ待ちでなければ、すぐ終わる。
        self.answers["/pulls/7"] = waiting
        self.assertEqual(self.ensure("--after-pr", "7"), OK)
        self.assertEqual(len(self.calls), 1)
        # 自動マージ待ちなら、merge されるまで待って起動する。
        waiting = {**waiting, "auto_merge": {"merge_method": "squash"}}
        self.answers["/pulls/7"] = [waiting, waiting, {"merged": True, "state": "closed", "merged_by": {"login": develop_ci.BOT}}]
        self.assertEqual(self.ensure("--after-pr", "7"), OK)
        self.assertEqual(self.started(), ["ci.yml"])

    def test_after_pr_leaves_a_human_merge_to_the_push(self):
        self.answers["/pulls/7"] = {"merged": True, "state": "closed", "merged_by": {"login": "someone"}}
        self.assertEqual(self.ensure("--after-pr", "7"), OK)
        self.assertEqual(len(self.calls), 1)

    def test_after_pr_gives_up(self):
        self.answers["/pulls/7"] = {"merged": False, "state": "open", "auto_merge": {"merge_method": "squash"}}
        self.assertEqual(self.ensure("--after-pr", "7"), OK)
        self.assertEqual(len(self.calls), develop_ci.MERGE_TRIES)
        self.assertEqual(self.started(), [])


class Report(Fake):
    def report(self, *older):
        self.answers["/actions/runs/9"] = run(HEAD, name="CI", run_number=9)
        self.runs("ci.yml", run(HEAD, run_number=9, conclusion=None), *older)
        return main(["--repo", "o/r", "report", "--workflow", "ci.yml", "--run-id", "9"])

    def test_tells_the_prs_merged_since_green(self):
        self.answers["/compare/green..."] = {
            "commits": [{"commit": {"message": m}} for m in ("fix: a (#3)\n\n(#1)", "直接の push", "feat: b (#4)")]
        }
        cancelled = run("mid", run_number=8, conclusion="cancelled")
        self.assertEqual(self.report(cancelled, run("green", run_number=7, conclusion="success")), OK)
        self.assertEqual([number for number, _ in self.comments()], ["4", "3"])
        self.assertIn("#4、#3", self.comments()[0][1])

    def test_says_nothing_when_it_was_already_red(self):
        older = [run("red", run_number=8, conclusion="failure"), run("green", run_number=7, conclusion="success")]
        self.assertEqual(self.report(*older), OK)
        self.assertEqual(self.comments(), [])

    def test_says_nothing_without_an_older_run_or_a_pr(self):
        self.assertEqual(self.report(), OK)
        self.answers["/compare/green..."] = {"commits": []}
        self.assertEqual(self.report(run("green", run_number=7, conclusion="success")), OK)
        self.assertEqual(self.comments(), [])


class Numbers(unittest.TestCase):
    def test_reads_squash_and_merge_titles(self):
        titles = ["feat: a (#12)", "Merge pull request #13 from o/b", "fix: #14 を直す", "feat: a (#12)"]
        self.assertEqual(merged_numbers(titles), [12, 13])


class Usage(unittest.TestCase):
    def test_wrong_usage(self):
        self.assertEqual(main(["--repo", "o/r", "nope"]), ERROR_USAGE)
        self.assertEqual(main(["--repo", "", "ensure"]), ERROR_USAGE)


if __name__ == "__main__":
    unittest.main()
