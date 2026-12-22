"""`auto-merge.yml` の条件の試験。

`if` と `concurrency.group` の式を、書かれているまま Python に直して、起きる出来事ごとに確かめる。GitHub の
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


def _other_group_condition(text):
    """どちらの job も動かない出来事を、別の組にする条件（`&& format(…)` の手前）。"""
    found = re.search(r"^  group: >-\n.*?\$\{\{\s*\((.*)\) && format\('-\{0\}', github\.run_id\)", text, re.S | re.M)
    return found.group(1)


class _Text(str):
    def __eq__(self, other):
        return self.lower() == (other or "").lower()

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
    python = re.sub(r"!(?!=)", " not ", python).replace("false", "False")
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
    return bool(eval(" ".join(python.split()), names))  # 式はこのリポジトリのファイルだけ


def _event(action, labels=(), label="", title="x", title_from="", **pr):
    pull = {
        "title": title,
        "draft": pr.get("draft", False),
        "user": {"login": pr.get("user", "sorairodesk")},
        "head": {"repo": {"full_name": pr.get("repo", "o/r")}},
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

    def test_events_that_run_nothing_do_not_replace_a_waiting_run(self):
        other = _other_group_condition(self.text)
        for args, kwargs, apart in [
            (("labeled", ["queue"]), {"label": "queue"}, True),
            (("unlabeled",), {"label": "ci"}, True),
            (("edited",), {}, True),
            (("edited",), {"title_from": "a"}, False),
            (("labeled", ["hold"]), {"label": "hold"}, False),
            (("labeled", ["merge:held"]), {"label": "merge:held"}, False),
            (("unlabeled",), {"label": "merge:held"}, False),
            (("ready_for_review",), {}, False),
        ]:
            event = _event(*args, **kwargs)
            self.assertEqual(_evaluate(other, event), apart, (args, kwargs))
            if apart:
                self.assertEqual(self.runs(*args, **kwargs), [], (args, kwargs))


if __name__ == "__main__":
    unittest.main()
