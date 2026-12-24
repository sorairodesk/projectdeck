"""auto_merge.py の決め方の試験。GitHub は読まない（gh を呼ぶ所は read を差し替える）。

使い方: python3 -m unittest discover -s .github/scripts -p 'test_*.py'
"""

from __future__ import annotations

import json
import unittest

import auto_merge
import squash_message
from auto_merge import DISABLE, ENABLE, ERROR_GITHUB, NONE, OK, REWRITE, decide, main

ACTIONS = ("opened", "reopened", "ready_for_review", "unlabeled", "edited", "labeled", "synchronize", "auto_merge_enabled")
SIGNED = "説明\n\nCo-authored-by: Claude <noreply@anthropic.com>"


def pr(auto=False, message=None, **kw):
    base = {"state": "open", "merged": False, "draft": False, "title": "feat: a", "labels": [], "html_url": "https://example.test/7"}
    return {**base, "auto_merge": {"commit_message": message} if auto else None, **kw}


class Decide(unittest.TestCase):
    def table(self, state, want):
        """want に書いた出来事だけがその答えで、ほかは NONE。"""
        got = {action: decide(state, action, "本文") for action in ACTIONS}
        self.assertEqual({a: w for a, w in got.items() if w != NONE}, want)

    def test_off_is_enabled_only_by_opening_events(self):
        # 待つあいだに外されていたら、push や有効化の知らせでは入れ直さない。
        self.table(pr(), {a: ENABLE for a in ("opened", "reopened", "ready_for_review", "unlabeled", "edited")})

    def test_missing_or_signed_text_is_always_rewritten(self):
        for message in (None, "", " \r\n", SIGNED):
            self.table(pr(auto=True, message=message), {a: REWRITE for a in ACTIONS})

    def test_good_text_is_rewritten_only_after_a_push(self):
        self.table(pr(auto=True, message="前の本文"), {"synchronize": REWRITE})
        self.table(pr(auto=True, message="本文\r\n"), {})

    def test_held_is_never_enabled_and_is_turned_off(self):
        for how in ({"labels": [{"name": "Hold"}]}, {"labels": [{"name": "merge:held"}]}, {"title": "WIP: a"}, {"title": "【WIP】a"}, {"title": "wip"}):
            self.table(pr(**how), {})
            self.table(pr(auto=True, message="本文", **how), {a: DISABLE for a in ACTIONS})

    def test_draft_and_closed_are_left_alone(self):
        self.table(pr(draft=True), {})
        self.table(pr(auto=True, state="closed", merged=True), {})
        self.table(pr(state="closed"), {})


class Run(unittest.TestCase):
    def setUp(self):
        self.calls, self.fail, self.heads = [], 0, []
        self.state = pr()
        self._read, self._message_read, self._sleep = auto_merge.read, squash_message.read, auto_merge.time.sleep

        def fake(command):
            if command[1] == "api":
                if "/commits?" in command[2]:
                    return json.dumps([{"commit": {"message": f"題\n\n{SIGNED}"}, "parents": [{}]}])
                return json.dumps(self.state)
            if "--auto" in command:
                with open(command[command.index("--body-file") + 1], encoding="utf-8") as f:
                    self.calls.append(("auto", f.read()))
                only = "--match-head-commit"
                self.heads.append(command[command.index(only) + 1] if only in command else None)
                if self.fail:
                    self.fail -= 1
                    raise RuntimeError("一時の失敗")
            else:
                self.calls.append(("disable", ""))
            return ""

        auto_merge.read = squash_message.read = fake
        auto_merge.time.sleep = lambda _: None

    def tearDown(self):
        auto_merge.read, squash_message.read, auto_merge.time.sleep = self._read, self._message_read, self._sleep

    def go(self, action):
        return main(["7", "--repo", "o/r", "--action", action])

    def test_enables_with_a_clean_text(self):
        self.assertEqual(self.go("ready_for_review"), OK)
        self.assertEqual(self.calls, [("auto", "説明")])
        self.assertEqual(self.heads, [None])

    def test_enables_only_the_given_head(self):
        self.state = pr(head={"sha": "h2"})
        self.assertEqual(main(["7", "--repo", "o/r", "--action", "unlabeled", "--head", "h1"]), OK)
        self.assertEqual(self.calls, [])
        self.assertEqual(main(["7", "--repo", "o/r", "--action", "unlabeled", "--head", "h2"]), OK)
        self.assertEqual(self.calls, [("auto", "説明")])
        # 読んだあとに push されても、GitHub が断る。
        self.assertEqual(self.heads, ["h2"])

    def test_rewrite_turns_off_first_and_retries(self):
        self.state, self.fail = pr(auto=True), 2
        self.assertEqual(self.go("auto_merge_enabled"), OK)
        self.assertEqual([name for name, _ in self.calls], ["disable", "auto", "auto", "auto"])

    def test_tells_when_it_stays_off(self):
        self.state, self.fail = pr(auto=True), 3
        self.assertEqual(self.go("auto_merge_enabled"), ERROR_GITHUB)

    def test_does_nothing_when_turned_off_meanwhile(self):
        self.assertEqual(self.go("auto_merge_enabled"), OK)
        self.assertEqual(self.calls, [])


if __name__ == "__main__":
    unittest.main()
