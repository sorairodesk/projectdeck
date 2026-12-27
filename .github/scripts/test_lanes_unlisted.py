"""lanes_unlisted.py の試験（CI の format の job で回す）。違反を仕込んで、落ちることを確かめる（#1340）。"""

from __future__ import annotations

import contextlib
import io
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

import lanes_unlisted as lanes

TABLE = """# 区画の表

| 区画 | 範囲 | 持つ作業 |
|---|---|---|
| `docs` | `docs/**`、`README.md` | 文書 |

## deck-service の区画

| 区画 | 責任 | 範囲（`crates/deck-service/` から） |
|---|---|---|
| `core` | 土台 | `src/service.rs`、`Cargo.toml`、`Cargo.lock`（リポジトリの直下の） |
| `queue` | 順番 | `src/service/queue.rs`、`crates/deck-agent/src/dot.rs` |

## 画面の区画

| 区画 | 範囲（`crates/deck-web/` から） |
|---|---|
| `web.chat` | `src/chat.rs` |
"""

LISTED = [
    "README.md",
    "docs/lanes.md",
    "docs/deep/a.md",
    "Cargo.lock",
    "crates/deck-service/Cargo.toml",
    "crates/deck-service/src/service.rs",
    "crates/deck-service/src/service/queue.rs",
    "crates/deck-service/src/service/queue/tests.rs",
    "crates/deck-service/tests/api/queue.rs",
    "crates/deck-agent/src/dot.rs",
    "crates/deck-web/src/chat.rs",
    "crates/deck-web/src/view/chat.rs",
]


class Unlisted(unittest.TestCase):
    def missing(self, *files):
        return lanes.unlisted(list(files), lanes.ranges(TABLE))

    def test_listed_files_pass(self):
        self.assertEqual(self.missing(*LISTED), [])

    def test_a_file_outside_the_table_is_found(self):
        for path in (
            "Cargo.toml",
            "docs.md",
            "tools/new.sh",
            "crates/deck-service/src/new.rs",
            "crates/deck-service/tests/api/new.rs",
            "crates/deck-agent/src/new.rs",
            "crates/deck-web/src/view/new.rs",
        ):
            with self.subTest(path=path):
                self.assertEqual(self.missing(*LISTED, path), [path])

    def test_a_folder_with_other_lanes_is_not_covered_by_its_module(self):
        # `src/service.rs` を書いても、`src/service/` にはほかの区画のファイルが並ぶ。
        path = "crates/deck-service/src/service/new.rs"
        self.assertEqual(self.missing(path), [path])


class WithRepo(unittest.TestCase):
    """本物の git のリポジトリで、終わりの値まで見る。"""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(tmp.name)
        subprocess.run(["git", "init", "-q"], check=True)
        for path in LISTED:
            self.add(path)
        self.add("docs/lanes.md", TABLE)
        self.add(".github/lanes-unlisted.txt", "# 許すもの\n.github/lanes-unlisted.txt\n")

    def add(self, path, text=""):
        file = Path(path)
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text, encoding="utf-8")
        subprocess.run(["git", "add", path], check=True)

    def check(self, *args):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = lanes.main(list(args))
        return code, out.getvalue()

    def test_a_new_file_fails_until_it_is_listed(self):
        self.assertEqual(self.check()[0], 0)
        new = "crates/deck-service/src/service/new.rs"
        self.add(new)
        code, said = self.check()
        self.assertEqual(code, 1)
        self.assertIn(f"  {new}\n", said)
        self.add("docs/lanes.md", TABLE.replace("`src/service/queue.rs`", "`src/service/queue.rs`、`src/service/new.rs`"))
        self.assertEqual(self.check()[0], 0)

    def test_a_row_taken_out_of_the_table_fails(self):
        self.add("docs/lanes.md", TABLE.replace("`src/chat.rs`", "`src/talk.rs`"))
        code, said = self.check()
        self.assertEqual(code, 1)
        self.assertIn("crates/deck-web/src/chat.rs", said)

    def test_allowed_files_pass_and_leftovers_are_only_told(self):
        self.add("tools/old.sh")
        self.assertEqual(self.check()[0], 1)
        self.assertEqual(self.check("--write")[0], 0)
        self.assertEqual(self.check()[0], 0)
        self.add("tools/new.sh")
        self.assertEqual(self.check()[0], 1, "許すのは、書いてあるものだけ")
        subprocess.run(["git", "rm", "-qf", "tools/old.sh", "tools/new.sh"], check=True)
        code, said = self.check()
        self.assertEqual(code, 0)
        self.assertIn("tools/old.sh", said)

    def test_an_unreadable_table_does_not_pass(self):
        # 見出しの「範囲」の列の名前が変わると、1つも読めない。黙って通さない。
        self.add("docs/lanes.md", TABLE.replace("範囲", "場所"))
        self.assertEqual(self.check()[0], 1)


if __name__ == "__main__":
    unittest.main()
