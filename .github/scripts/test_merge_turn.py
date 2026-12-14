"""merge_turn.py の順番の決め方の試験（CI の format の job で回す）。GitHub は読まない。"""

import datetime as dt
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from merge_turn import TURN, WAIT, Pr, answer, decide, is_wip  # noqa: E402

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
