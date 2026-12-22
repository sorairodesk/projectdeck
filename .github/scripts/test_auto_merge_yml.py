"""`auto-merge.yml` の条件の試験。

2つの job の `if` を、書かれているまま Python に直して、起きる出来事ごとに確かめる。GitHub の
式と同じく、文字の比べ方は大文字小文字を区別しない。
"""

import json
import re
import unittest
from pathlib import Path

WORKFLOW = Path(__file__).parent.parent / "workflows" / "auto-merge.yml"


def _job_condition(text, job):
    found = re.search(rf"^  {job}:\n    if: >-\n(.*?)^    runs-on:", text, re.S | re.M)
    return found.group(1)


class _Text(str):
    def __eq__(self, other):
        return self.lower() == (other or "").lower()

    def __ne__(self, other):
        return not self == other

    __hash__ = str.__hash__


def _contains(where, what):
    if isinstance(where, list):
        return any(item.lower() == what.lower() for item in where)
    return what.lower() in where.lower()


def _evaluate(expression, event):
    python = expression.replace(
        "github.event.pull_request.labels.*.name", "labels"
    )
    python = python.replace("&&", " and ").replace("||", " or ")
    python = re.sub(r"!(?!=)", " not ", python).replace("false", "False").replace("null", "None")
    python = re.sub(r"github\.([a-z_.]+)", r"value('\1')", python)

    def value(path):
        found = {"event": event, "repository": "o/r"}
        for key in path.split("."):
            found = found.get(key) if isinstance(found, dict) else None
        return _Text(found or "") if not isinstance(found, bool) else found

    names = {
        "value": value,
        "contains": _contains,
        "startsWith": lambda text, head: text.lower().startswith(head.lower()),
        "fromJSON": json.loads,
        "labels": event["labels"],
    }
    return eval(" ".join(python.split()), names)  # 式はこのリポジトリのファイルだけ


def _event(action, labels=(), label="", title="x", title_from="", **pr):
    pull = {
        "title": title,
        "draft": pr.get("draft", False),
        "auto_merge": "有効" if pr.get("auto") else None,
        "user": {"login": pr.get("user", "sorairodesk")},
        "head": {"repo": {"full_name": pr.get("repo", "o/r")}, "sha": "h1"},
    }
    return {
        "action": action,
        "pull_request": pull,
        "labels": list(labels),
        "label": {"name": label},
        "changes": {"title": {"from": title_from}} if title_from else {},
    }


class AutoMergeTest(unittest.TestCase):
    def setUp(self):
        self.text = WORKFLOW.read_text(encoding="utf-8")

    def runs(self, *args, **kwargs):
        event = _event(*args, **kwargs)
        return [
            job
            for job in ("enable", "hold")
            if _evaluate(_job_condition(self.text, job), event)
        ]

    def test_ready_and_released_prs_are_enabled(self):
        for args, kwargs in [
            (("ready_for_review",), {}),
            (("opened",), {}),
            (("unlabeled",), {"label": "hold"}),
            (("unlabeled", ["queue"]), {"label": "merge:held"}),
            (("edited",), {"title_from": "WIP: x"}),
        ]:
            self.assertEqual(self.runs(*args, **kwargs), ["enable"], (args, kwargs))

    def test_held_prs_are_never_enabled(self):
        for held in ("merge:held", "Merge:Held", "hold"):
            self.assertEqual(self.runs("ready_for_review", [held]), [])
            self.assertEqual(self.runs("edited", [held], title_from="a"), [])
        self.assertEqual(self.runs("unlabeled", ["merge:held"], label="hold"), [])
        self.assertEqual(self.runs("unlabeled", ["hold"], label="merge:held"), [])

    def test_holding_turns_it_off(self):
        for label in ("hold", "merge:held"):
            self.assertEqual(self.runs("labeled", [label], label=label), ["hold"])
        self.assertEqual(self.runs("edited", title="WIP: x", title_from="x"), ["hold"])

    def test_drafts_forks_and_other_authors_are_left_alone(self):
        for pr in ({"draft": True}, {"repo": "x/r"}, {"user": "x"}, {"title": "WIP: x"}):
            self.assertEqual(self.runs("unlabeled", label="merge:held", **pr), [], pr)

    def test_a_new_body_is_only_for_live_prs(self):
        for action in ("synchronize", "auto_merge_enabled"):
            self.assertEqual(self.runs(action), [])
            self.assertEqual(self.runs(action, auto=True), ["enable"])
            self.assertEqual(self.runs(action, ["merge:held"], auto=True), [])

    def test_only_the_head_deck_released_is_enabled(self):
        # Deck が確かめたのは、`merge:held` を外した時点の head だけ。人が `hold` を外したときや Ready に
        # したときは、head を決めない（続けて push しても入る）。
        expression = re.search(r"^          HEAD_SHA: \$\{\{ (.+) \}\}$", self.text, re.M).group(1)
        for args, want in [
            (("unlabeled", ["queue"], "merge:held"), "h1"),
            (("unlabeled", [], "hold"), ""),
            (("ready_for_review",), ""),
            (("synchronize",), ""),
        ]:
            self.assertEqual(str(_evaluate(expression, _event(*args))), want, args)
        self.assertIn('auto_merge.py "$PR" --action "$ACTION" --head "$HEAD_SHA"\n', self.text)

    def test_other_events_run_nothing(self):
        self.assertEqual(self.runs("labeled", ["queue"], label="queue"), [])
        self.assertEqual(self.runs("unlabeled", label="ci"), [])
        self.assertEqual(self.runs("edited"), [])


if __name__ == "__main__":
    unittest.main()
