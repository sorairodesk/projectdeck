"""merge_turn.py の順番の決め方の試験（CI の format の job で回す）。GitHub は読まない。"""

import datetime as dt
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import merge_turn  # noqa: E402
from merge_turn import ERROR_GITHUB, TURN, WAIT, Pr, answer, decide, ensure_base_ci, is_wip, update  # noqa: E402

NOW = dt.datetime(2026, 12, 14, 12, 0, tzinfo=dt.timezone.utc)


def ago(minutes: int) -> dt.datetime:
    return NOW - dt.timedelta(minutes=minutes)


def pr(number: int, state: str, **kw) -> Pr:
    kw.setdefault("since", ago(1))
    return Pr(number=number, title=f"PR {number}", state=state, **kw)


class Decide(unittest.TestCase):
    def test_oldest_behind_gets_the_turn(self):
        turn, _ = decide([pr(12, "behind"), pr(10, "behind"), pr(11, "behind")], NOW)
        self.assertEqual(turn, 10)

    def test_failed_behind_is_skipped(self):
        turn, _ = decide([pr(10, "behind", failed=True), pr(11, "behind")], NOW)
        self.assertEqual(turn, 11)

    def test_waits_for_mergeable_or_running(self):
        for other in (pr(20, "clean"), pr(20, "blocked", running=True), pr(20, "unknown")):
            turn, lines = decide([pr(10, "behind"), other], NOW)
            self.assertIsNone(turn, other)
            self.assertIn("#20 が入るのを待つ", lines[-1])

    def test_waits_right_after_an_update_with_no_checks_yet(self):
        turn, _ = decide([pr(10, "behind"), pr(20, "blocked", no_checks=True, since=ago(2))], NOW)
        self.assertIsNone(turn)
        turn, _ = decide([pr(10, "behind"), pr(20, "blocked", no_checks=True, since=ago(10))], NOW)
        self.assertEqual(turn, 10)

    def test_stuck_pr_is_skipped(self):
        turn, _ = decide([pr(10, "behind"), pr(20, "clean", since=ago(31))], NOW)
        self.assertEqual(turn, 10)
        turn, _ = decide([pr(10, "behind"), pr(20, "blocked", running=True, since=ago(45))], NOW)
        self.assertEqual(turn, 10)

    def test_priority_first(self):
        turn, _ = decide([pr(10, "behind"), pr(30, "behind", priority=True)], NOW)
        self.assertEqual(turn, 30)

    def test_conflict_and_blocked_without_running_do_not_wait(self):
        turn, _ = decide([pr(10, "dirty"), pr(11, "blocked", failed=True), pr(12, "blocked"), pr(13, "behind")], NOW)
        self.assertEqual(turn, 13)

    def test_nothing_to_do(self):
        turn, lines = decide([], NOW)
        self.assertIsNone(turn)
        self.assertIn("ない", lines[-1])


class Labeled(unittest.TestCase):
    def test_only_labeled_gets_the_turn(self):
        turn, lines = decide([pr(10, "behind", labeled=False), pr(11, "behind")], NOW)
        self.assertEqual(turn, 11)
        self.assertIn("ラベルがない", lines[0])

    def test_unlabeled_still_makes_others_wait(self):
        turn, _ = decide([pr(10, "behind"), pr(20, "blocked", running=True, labeled=False)], NOW)
        self.assertIsNone(turn)


class Update(unittest.TestCase):
    """GitHub の代わりに、呼ばれた API を記録して決まった答えを返す。"""

    def setUp(self):
        self.calls = []
        self.heads = ["aaa", "aaa", "aaa", "bbb"]
        self._gh, self._sleep = merge_turn.gh_api, merge_turn.time.sleep

        self.behind = 3

        def fake(path, *extra):
            self.calls.append((path, extra))
            if path.endswith("/pulls/10"):
                sha = self.heads.pop(0) if len(self.heads) > 1 else self.heads[0]
                return {"head": {"sha": sha}, "base": {"ref": "develop"}}
            if "/compare/" in path:
                return {"behind_by": self.behind}
            if extra and extra[0] == "-X" and extra[1] == "POST" and "dispatches" in path:
                return None
            return {}

        merge_turn.gh_api = fake
        merge_turn.time.sleep = lambda _secs: None

    def tearDown(self):
        merge_turn.gh_api, merge_turn.time.sleep = self._gh, self._sleep

    def test_presses_with_head_then_dispatches_on_new_head(self):
        prs = [pr(10, "behind", head="aaa", branch="lane-x")]
        self.assertEqual(update("o/r", 10, prs, "ci.yml"), TURN)
        press = [c for c in self.calls if c[0].endswith("/update-branch")]
        self.assertEqual(press, [("repos/o/r/pulls/10/update-branch", ("-X", "PUT", "-f", "expected_head_sha=aaa"))])
        self.assertEqual(self.calls[-1], ("repos/o/r/actions/workflows/ci.yml/dispatches", ("-X", "POST", "-f", "ref=lane-x")))

    def test_no_dispatch_when_head_never_changes(self):
        self.heads = ["aaa"]
        prs = [pr(10, "behind", head="aaa", branch="lane-x")]
        self.assertEqual(update("o/r", 10, prs, "ci.yml"), ERROR_GITHUB)
        self.assertFalse(any("dispatches" in path for path, _ in self.calls))

    def test_refused_press_gives_the_pr_back(self):
        fake = merge_turn.gh_api

        def refuse(path, *extra):
            if path.endswith("/update-branch"):
                self.calls.append((path, extra))
                raise merge_turn.GitHubError("refusing to allow a GitHub App to create or update workflow")
            return fake(path, *extra)

        merge_turn.gh_api = refuse
        prs = [pr(10, "behind", head="aaa", branch="lane-x")]
        self.assertEqual(update("o/r", 10, prs, "ci.yml", "auto-update"), TURN)
        paths = [c[0] for c in self.calls]
        self.assertIn("repos/o/r/issues/10/labels/auto-update", paths)
        self.assertIn("repos/o/r/issues/10/comments", paths)
        self.assertFalse(any("dispatches" in path for path, _ in self.calls))

    def test_refused_press_without_label_is_an_error(self):
        fake = merge_turn.gh_api

        def refuse(path, *extra):
            if path.endswith("/update-branch"):
                raise merge_turn.GitHubError("no")
            return fake(path, *extra)

        merge_turn.gh_api = refuse
        self.assertEqual(update("o/r", 10, [pr(10, "behind", head="aaa")]), ERROR_GITHUB)

    def test_already_up_to_date_is_not_pressed(self):
        self.behind = 0
        prs = [pr(10, "behind", head="aaa", branch="lane-x")]
        self.assertEqual(update("o/r", 10, prs, "ci.yml", "auto-update"), TURN)
        paths = [c[0] for c in self.calls]
        self.assertFalse(any(p.endswith("/update-branch") or "labels" in p or "dispatches" in p for p in paths))

    def test_refused_but_already_up_to_date_keeps_the_label(self):
        fake = merge_turn.gh_api
        answers = [3, 0]  # 押す前は遅れている。断られたあと読み直すと取り込み済み。

        def racing(path, *extra):
            if "/compare/" in path:
                self.calls.append((path, extra))
                return {"behind_by": answers.pop(0)}
            if path.endswith("/update-branch"):
                self.calls.append((path, extra))
                raise merge_turn.GitHubError("expected head sha didn't match current head ref")
            return fake(path, *extra)

        merge_turn.gh_api = racing
        prs = [pr(10, "behind", head="aaa", branch="lane-x")]
        self.assertEqual(update("o/r", 10, prs, "ci.yml", "auto-update"), TURN)
        self.assertFalse(any("labels" in c[0] for c in self.calls))

    def test_no_turn_presses_nothing(self):
        self.assertEqual(update("o/r", None, [], "ci.yml"), TURN)
        self.assertEqual(self.calls, [])


class BaseCi(unittest.TestCase):
    def setUp(self):
        self.calls = []
        self.total = 0
        self._gh = merge_turn.gh_api

        def fake(path, *extra):
            self.calls.append((path, extra))
            if path.endswith("/branches/develop"):
                return {"commit": {"sha": "ccc"}}
            if "/runs?" in path:
                return {"total_count": self.total}
            return None

        merge_turn.gh_api = fake

    def tearDown(self):
        merge_turn.gh_api = self._gh

    def test_dispatches_when_head_has_no_run(self):
        self.assertEqual(ensure_base_ci("o/r", "develop", "ci.yml"), TURN)
        self.assertIn("head_sha=ccc", self.calls[1][0])
        self.assertEqual(self.calls[-1], ("repos/o/r/actions/workflows/ci.yml/dispatches", ("-X", "POST", "-f", "ref=develop")))

    def test_does_nothing_when_head_already_ran(self):
        self.total = 1
        self.assertEqual(ensure_base_ci("o/r", "develop", "ci.yml"), TURN)
        self.assertFalse(any("dispatches" in path for path, _ in self.calls))


class GhApi(unittest.TestCase):
    def test_empty_body_is_none(self):
        real = merge_turn.subprocess.run

        class Done:
            def __init__(self, stdout):
                self.stdout = stdout

        try:
            merge_turn.subprocess.run = lambda *a, **k: Done("")
            self.assertIsNone(merge_turn.gh_api("repos/o/r/actions/workflows/ci.yml/dispatches", "-X", "POST"))
            merge_turn.subprocess.run = lambda *a, **k: Done('{"a": 1}')
            self.assertEqual(merge_turn.gh_api("repos/o/r/pulls/1"), {"a": 1})
        finally:
            merge_turn.subprocess.run = real


class Answer(unittest.TestCase):
    def test_answers(self):
        prs = [pr(10, "behind"), pr(11, "behind"), pr(12, "dirty"), pr(13, "blocked", running=True)]
        self.assertEqual(answer(10, 10, prs, {})[0], TURN)
        self.assertEqual(answer(11, 10, prs, {})[0], WAIT)
        self.assertEqual(answer(12, 10, prs, {})[0], TURN)
        self.assertEqual(answer(13, 10, prs, {})[0], WAIT)
        self.assertEqual(answer(14, 10, prs, {14: "Draft"})[0], TURN)


class Wip(unittest.TestCase):
    def test_wip_titles(self):
        for title in ("WIP: x", "wip", "[WIP] x", "【WIP】x", " wip：x"):
            self.assertTrue(is_wip(title), title)
        self.assertFalse(is_wip("wipe the cache"))


if __name__ == "__main__":
    unittest.main()
