"""doc_freshness.py の試験（CI の format の job で回す）。小さな git リポジトリを作って数える。"""

import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import doc_freshness as df  # noqa: E402

ENV = {
    "GIT_AUTHOR_NAME": "test",
    "GIT_AUTHOR_EMAIL": "test@example.invalid",
    "GIT_COMMITTER_NAME": "test",
    "GIT_COMMITTER_EMAIL": "test@example.invalid",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
}
BIG = "".join(f"line {i}\n" for i in range(300))


class Tokens(unittest.TestCase):
    def test_picks_repository_paths(self):
        text = "`crates/a/b.rs` と [道具](../deploy/run)。`service/x.rs:12`、crates/c/<名前>.rs と `src/**`"
        self.assertEqual(
            df.tokens(text), ["crates/a/b.rs", "../deploy/run", "service/x.rs", "crates/c/", "src/"]
        )

    def test_skips_a_path_inside_a_url_query(self):
        self.assertEqual(df.tokens("https://example.com/?f=(crates/a/b.rs"), [])

    def test_skips_urls_and_outside_paths(self):
        text = "https://example.com/docs/a.rs `<data_dir>/b.json` `$HOME/c.rs` `~/d.rs` `/v2/state` `/etc/e.rs`"
        self.assertEqual(df.tokens(text), [])

    def test_does_not_cut_a_path_with_a_placeholder(self):
        self.assertEqual(df.tokens("`crates/deck-<名前>/x.rs`、`src/a.<ext>`、`crates/deck-*`"), [])


class WithRepo(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        env = mock.patch.dict(os.environ, ENV)
        env.start()
        self.addCleanup(env.stop)
        self.git("init", "-q", "-b", "develop")

    def git(self, *args):
        return subprocess.run(
            ["git", *args], cwd=self.root, check=True, capture_output=True, text=True
        ).stdout.strip()

    def commit(self, files):
        """files: 道のり → 中身（None なら消す）。"""
        for name, body in files.items():
            path = self.root / name
            if body is None:
                path.unlink()
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(body, encoding="utf-8")
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "x")
        return self.git("rev-parse", "HEAD")

    def marks(self, **docs):
        """印の一覧だけのコミットを足す。文書の名前は docs/<名前>.md。"""
        self.commit({df.MARKS: json.dumps({"docs": {f"docs/{k}.md": v for k, v in docs.items()}})})

    def row(self, name):
        return next(r for r in df.Repo(self.root).rows() if r.doc == f"docs/{name}.md")

    def output(self, *args):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(df.main(list(args), self.root), 0)
        return out.getvalue()


class Report(WithRepo):
    def test_big_change_is_listed_and_untouched_is_not(self):
        at = self.commit(
            {
                "src/big.rs": BIG,
                "src/same.rs": BIG,
                "docs/old.md": "`src/big.rs`",
                "docs/fresh.md": "`src/same.rs`",
            }
        )
        self.marks(old={"commit": at}, fresh={"commit": at})
        self.commit({"src/big.rs": BIG + "new\n" * df.LIMIT})
        self.assertEqual(self.row("old").changed, [(df.LIMIT, "src/big.rs")])
        out = self.output()
        self.assertIn("`docs/old.md`", out)
        self.assertNotIn("docs/fresh.md", out)
        self.assertIn("docs/fresh.md", self.output("--all"))

    def test_limit_is_the_boundary(self):
        at = self.commit({"src/a.rs": BIG, "docs/a.md": "`src/a.rs`"})
        self.marks(a={"commit": at})
        self.commit({"src/a.rs": BIG + "new\n" * (df.LIMIT - 1)})
        self.assertFalse(self.row("a").stale)
        self.commit({"src/a.rs": BIG + "new\n" * df.LIMIT})
        self.assertTrue(self.row("a").stale)

    def test_order_is_by_changed_lines(self):
        at = self.commit(
            {"src/a.rs": BIG, "src/b.rs": BIG, "docs/a.md": "`src/a.rs`", "docs/b.md": "`src/b.rs`"}
        )
        self.marks(a={"commit": at}, b={"commit": at})
        self.commit({"src/a.rs": BIG + "new\n" * 120, "src/b.rs": BIG + "new\n" * 200})
        self.assertEqual([r.doc for r in df.Repo(self.root).rows()], ["docs/b.md", "docs/a.md"])

    def test_deleted_and_moved_files_are_listed(self):
        at = self.commit(
            {
                "src/gone.rs": "a\nb\n",
                "src/moved.rs": BIG,
                "docs/a.md": "`src/gone.rs` と `moved.rs`",
            }
        )
        self.marks(a={"commit": at})
        self.commit({"src/gone.rs": None})
        self.git("mv", "src/moved.rs", "src/first.rs")
        self.git("commit", "-q", "-m", "x")
        (self.root / "lib").mkdir()
        self.git("mv", "src/first.rs", "lib/second.rs")
        self.git("commit", "-q", "-m", "x")
        self.assertEqual(
            self.row("a").gone, [df.Gone("src/gone.rs"), df.Gone("moved.rs", "lib/second.rs")]
        )
        out = self.output()
        self.assertIn("`src/gone.rs` → 消えた", out)
        self.assertIn("`moved.rs` → `lib/second.rs`", out)

    def test_gone_before_the_mark_is_still_listed_unless_allowed(self):
        self.commit({"src/gone.rs": "a\n", "src/b.rs": "b\n"})
        at = self.commit({"src/gone.rs": None, "docs/a.md": "`src/gone.rs`"})
        self.marks(a={"commit": at})
        self.assertEqual(self.row("a").gone, [df.Gone("src/gone.rs")])
        self.marks(a={"commit": at, "gone_ok": ["src/gone.rs"]})
        self.assertFalse(self.row("a").stale)

    def test_deleted_folder_is_listed(self):
        at = self.commit({"src/old/a.rs": "a\n", "src/b.rs": "b\n", "docs/a.md": "`src/old/`"})
        self.marks(a={"commit": at})
        self.commit({"src/old/a.rs": None})
        self.assertEqual(self.row("a").gone, [df.Gone("src/old/")])

    def test_moved_folder_shows_where_it_went(self):
        at = self.commit({"src/old/a.rs": BIG, "src/old/b.rs": BIG + "b\n", "docs/a.md": "`src/old/`"})
        self.marks(a={"commit": at})
        (self.root / "lib").mkdir()
        self.git("mv", "src/old", "lib/new")
        self.git("commit", "-q", "-m", "x")
        self.assertEqual(self.row("a").gone, [df.Gone("src/old/", "lib/new/")])

    def test_a_test_with_the_same_name_does_not_hide_the_file(self):
        at = self.commit({"src/foo.rs": BIG, "docs/a.md": "`foo.rs`"})
        self.marks(a={"commit": at})
        self.commit({"src/foo.rs": "", "tests/api/foo.rs": "t\n"})
        self.assertEqual(self.row("a").changed, [(300, "src/foo.rs")])
        self.commit({"src/foo.rs": None})
        self.assertEqual(self.row("a").gone, [df.Gone("foo.rs")])

    def test_changes_of_all_references_are_added_once_each(self):
        at = self.commit({"src/a.rs": BIG, "src/b.rs": BIG, "docs/a.md": "`src/a.rs`、`a.rs`、`src/b.rs`"})
        self.marks(a={"commit": at})
        self.commit({"src/a.rs": BIG + "new\n" * 60, "src/b.rs": BIG + "new\n" * 50})
        self.assertEqual(self.row("a").lines, 110)

    def test_other_bare_names_are_ignored_and_binary_files_do_not_break(self):
        at = self.commit({"x/config.json": BIG, "x/i.bin": "\0a", "docs/a.md": "`config.json`、`x/i.bin`"})
        self.marks(a={"commit": at})
        self.commit({"x/config.json": "", "x/i.bin": "\0b"})
        self.assertEqual(self.row("a").lines, 0)

    def test_never_existed_or_ambiguous_is_ignored(self):
        at = self.commit(
            {"one/x.rs": BIG, "two/x.rs": BIG, "docs/a.md": "`src/example.rs`、`x.rs`"}
        )
        self.marks(a={"commit": at})
        self.commit({"one/x.rs": "", "two/x.rs": ""})
        row = self.row("a")
        self.assertEqual((row.gone, row.lines, row.unclear), ([], 0, ["x.rs"]))
        self.assertIn("- `docs/a.md`: `x.rs`", self.output())

    def test_docs_folders_and_tests_do_not_count_lines(self):
        at = self.commit(
            {
                "docs/b.md": BIG,
                "tests/t.rs": BIG,
                "App/DeckTests/u.swift": BIG,
                "src/x.rs": BIG,
                "docs/a.md": "[b](b.md)、`tests/t.rs`、`App/DeckTests/u.swift`、`src/`",
            }
        )
        self.marks(a={"commit": at})
        self.commit({"docs/b.md": "", "tests/t.rs": "", "App/DeckTests/u.swift": "", "src/x.rs": ""})
        self.assertEqual(self.row("a").lines, 0)

    def test_moves_only(self):
        at = self.commit({"src/a.rs": BIG, "docs/a.md": "`src/a.rs`"})
        self.marks(a={"commit": at, "moves_only": True})
        self.commit({"src/a.rs": ""})
        self.assertFalse(self.row("a").stale)
        self.commit({"src/a.rs": None})
        self.assertTrue(self.row("a").stale)

    def test_path_written_after_the_mark_counts_from_there(self):
        at = self.commit({"src/a.rs": BIG, "docs/a.md": "まだ"})
        self.marks(a={"commit": at})
        self.commit({"src/a.rs": BIG + "new\n" * 150})
        self.commit({"docs/a.md": "`src/a.rs`"})
        self.assertEqual(self.row("a").lines, 0)
        self.commit({"src/a.rs": BIG + "new\n" * 157})
        self.assertEqual(self.row("a").lines, 7)

    def test_respelling_a_path_does_not_reset_the_count(self):
        at = self.commit({"src/a.rs": BIG, "docs/a.md": "`a.rs`"})
        self.marks(a={"commit": at})
        self.commit({"src/a.rs": ""})
        self.commit({"docs/a.md": "`src/a.rs`"})
        self.assertEqual(self.row("a").lines, 300)

    def test_moved_file_counts_only_edited_lines(self):
        at = self.commit({"src/a.rs": BIG, "docs/a.md": "`a.rs`"})
        self.marks(a={"commit": at})
        (self.root / "lib").mkdir()
        self.git("mv", "src/a.rs", "lib/a.rs")
        self.commit({"lib/a.rs": BIG + "new\n" * 3})
        self.assertEqual(self.row("a").changed, [(3, "lib/a.rs")])

    def test_following_a_move_in_the_doc_does_not_reset_the_count(self):
        at = self.commit({"src/a.rs": BIG, "docs/a.md": "`src/a.rs`"})
        self.marks(a={"commit": at})
        self.commit({"src/a.rs": BIG + "new\n" * 150})
        (self.root / "lib").mkdir()
        self.git("mv", "src/a.rs", "lib/a.rs")
        self.commit({"docs/a.md": "`lib/a.rs`"})
        self.assertEqual(self.row("a").changed, [(150, "lib/a.rs")])

    def test_bare_workflow_name_counts(self):
        at = self.commit({".github/workflows/ci.yml": BIG, "docs/a.md": "`ci.yml`"})
        self.marks(a={"commit": at})
        self.commit({".github/workflows/ci.yml": ""})
        self.assertEqual(self.row("a").lines, 300)

    def test_without_a_mark_counts_from_when_the_doc_was_added(self):
        at = self.commit({"src/a.rs": BIG, "docs/a.md": "`src/a.rs`"})
        self.commit({"src/a.rs": BIG + "new\n" * 40})
        self.commit({"docs/a.md": "`src/a.rs` を直した"})
        row = self.row("a")
        self.assertEqual((row.mark, row.lines, row.lost_mark), (at, 40, False))

    def test_without_a_mark_a_doc_written_again_counts_from_the_new_one(self):
        self.commit({"src/a.rs": BIG, "docs/a.md": "`src/a.rs`"})
        self.commit({"docs/a.md": None, "src/a.rs": ""})
        at = self.commit({"docs/a.md": "`src/a.rs`"})
        self.assertEqual((self.row("a").mark, self.row("a").lines), (at, 0))

    def test_mark_on_a_commit_outside_the_history_is_lost(self):
        self.commit({"src/a.rs": BIG, "docs/a.md": "`src/a.rs`"})
        self.git("switch", "-q", "-c", "work")
        gone = self.commit({"src/a.rs": "work"})
        self.git("switch", "-q", "develop")
        self.marks(a={"commit": gone})
        self.assertTrue(self.row("a").lost_mark)

    def test_shallow_history_is_refused(self):
        self.commit({"docs/a.md": "a"})
        self.commit({"docs/a.md": "b"})
        with tempfile.TemporaryDirectory() as tmp:
            self.git("clone", "-q", "--depth", "1", f"file://{self.root}", tmp)
            with self.assertRaises(SystemExit):
                df.main([], Path(tmp))

    def test_unknown_mark_is_reported(self):
        at = self.commit({"src/a.rs": BIG, "docs/a.md": "`src/a.rs`"})
        self.marks(a={"commit": "0" * 40, "checked": True})
        self.commit({"src/a.rs": ""})
        row = self.row("a")
        self.assertEqual((row.mark, row.lost_mark, row.checked), (at, True, False))
        self.assertIn("印のコミットが見つからない", self.output())

    def test_lane_table_reads_paths_with_the_head_of_the_table(self):
        table = "| 区画 | 範囲（`crates/web/` から） |\n|---|---|\n| `w` | `src/a.rs`、`src/b.rs` |\n"
        at = self.commit(
            {"crates/web/src/a.rs": "a\n", "crates/web/src/b.rs": "b\n", "other/src/a.rs": "c\n", df.LANES: table}
        )
        self.marks(lanes={"commit": at, "moves_only": True})
        self.assertFalse(self.row("lanes").stale)
        self.commit({"crates/web/src/a.rs": None})
        self.assertEqual(self.row("lanes").gone, [df.Gone("crates/web/src/a.rs")])

    def test_dated_records_are_not_read(self):
        self.commit({"docs/handoff/x.md": "a", "docs/a.md": "a", "README.md": "a", "crates/y.md": "a"})
        self.assertEqual(df.Repo(self.root).docs(), ["README.md", "docs/a.md"])


class Mark(WithRepo):
    def develop(self):
        self.git("update-ref", f"refs/remotes/{df.BASE}", "refs/heads/develop")

    def test_mark_moves_to_the_newest_commit_and_clears_the_list(self):
        at = self.commit({"src/a.rs": BIG, "docs/a.md": "`src/a.rs`"})
        self.marks(a={"commit": at, "gone_ok": ["x/y.rs"]})
        now = self.commit({"src/a.rs": ""})
        self.assertTrue(self.row("a").stale)
        self.output("--mark", "docs/a.md")
        saved = json.loads((self.root / df.MARKS).read_text(encoding="utf-8"))["docs"]["docs/a.md"]
        self.assertEqual((saved["commit"], saved["checked"], saved["gone_ok"]), (now, True, ["x/y.rs"]))
        self.assertFalse(self.row("a").stale)

    def test_mark_on_a_work_branch_uses_the_commit_on_develop(self):
        at = self.commit({"docs/a.md": "a"})
        self.git("update-ref", f"refs/remotes/{df.BASE}", at)
        self.git("switch", "-q", "-c", "work")
        self.commit({"docs/a.md": "b"})
        self.output("--mark", "docs/a.md")
        self.assertEqual(df.Repo(self.root).marks()["docs/a.md"]["commit"], at)

    def test_code_and_doc_fixed_in_one_pr_are_fresh_before_and_after_the_squash(self):
        self.commit({"src/a.rs": BIG, "src/b.rs": BIG, "docs/a.md": "`src/a.rs`、`src/b.rs`"})
        self.develop()
        self.git("switch", "-q", "-c", "work")
        self.commit({"src/a.rs": "", "docs/a.md": "直した `src/a.rs`、`src/b.rs`"})
        self.output("--mark", "docs/a.md")
        self.assertEqual(self.row("a").lines, 0, "コミットする前")
        self.commit({})
        self.assertEqual(self.row("a").lines, 0, "作業の枝")
        # 枝を分けたあとに develop に入ったほかの変更は、見ていないので数える。
        self.git("switch", "-q", "develop")
        self.commit({"src/b.rs": BIG + "new\n" * 5})
        self.git("merge", "-q", "--squash", "work")
        self.git("commit", "-q", "-m", "x")
        self.develop()
        self.assertEqual(self.row("a").changed, [(5, "src/b.rs")], "squash で入ったあと")
        self.commit({"src/a.rs": "new\n" * 7})
        self.develop()
        self.assertEqual(self.row("a").changed, [(7, "src/a.rs"), (5, "src/b.rs")])
        # ほかの文書の印を足しても、ファイルを動かしても、数は変わらない。
        marks = df.Repo(self.root).marks()
        self.commit({df.MARKS: json.dumps({"docs": {**marks, "docs/z.md": {"commit": marks["docs/a.md"]["commit"]}}})})
        self.assertEqual(self.row("a").lines, 12)
        (self.root / "lib").mkdir()
        self.git("mv", "src/b.rs", "lib/b.rs")
        self.commit({"docs/a.md": "`src/a.rs`、`lib/b.rs`"})
        self.develop()
        self.assertEqual(self.row("a").changed, [(7, "src/a.rs"), (5, "lib/b.rs")])

    def test_taking_develop_into_the_work_branch_after_the_mark_counts_it_once(self):
        self.commit({"src/a.rs": BIG, "src/b.rs": BIG, "docs/a.md": "`src/a.rs`、`src/b.rs`"})
        self.develop()
        self.git("switch", "-q", "-c", "work")
        self.commit({"src/a.rs": "", "docs/a.md": "直した `src/a.rs`、`src/b.rs`"})
        self.output("--mark", "docs/a.md")
        self.commit({})
        self.git("switch", "-q", "develop")
        self.commit({"src/b.rs": BIG + "new\n" * 5})
        self.develop()
        self.git("switch", "-q", "work")
        self.git("merge", "-q", "--no-edit", "develop")
        self.assertEqual(self.row("a").changed, [(5, "src/b.rs")])

    def test_marking_again_with_the_same_commit_says_so(self):
        self.commit({"docs/a.md": "a"})
        self.assertIn("進めました", self.output("--mark", "docs/a.md"))
        self.assertIn("もう", self.output("--mark", "docs/a.md"))

    def test_mark_refuses_an_unknown_doc(self):
        self.commit({"docs/a.md": "a"})
        with self.assertRaises(SystemExit):
            df.main(["--mark", "docs/none.md"], self.root)
        self.assertFalse((self.root / df.MARKS).exists())


class RealMarks(unittest.TestCase):
    def test_the_file_in_this_repository_can_be_read(self):
        for doc, value in df.Repo(Path(__file__).resolve().parents[2]).marks().items():
            self.assertRegex(value["commit"], r"^[0-9a-f]{40}$", doc)


if __name__ == "__main__":
    unittest.main()
