"""target_mtime.py の試験。一時フォルダの git だけを使い、cargo と GitHub は使わない。"""

import json
import os
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

import target_mtime as tm

SECOND = 1_000_000_000


class TargetMtime(unittest.TestCase):
    def setUp(self):
        held = tempfile.TemporaryDirectory()
        self.addCleanup(held.cleanup)
        self.root = Path(held.name)
        self.target = self.root / "target"
        self.git("init", "-q")
        (self.root / ".git/info/exclude").write_text("target/\n")
        self.write("same.rs", "fn same() {}\n")
        self.write("edited.rs", "fn before() {}\n")
        self.git("add", ".")

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.root, check=True, capture_output=True)

    def write(self, name, text, ago=0):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        if ago:
            at = time.time_ns() - ago * SECOND
            os.utime(path, ns=(at, at))

    def mtime(self, name):
        return (self.root / name).stat().st_mtime_ns

    def saved(self):
        return json.loads((self.target / tm.MANIFEST).read_text())

    def checkout_again(self):
        """次の実行の checkout のように、すべてのファイルを今の時刻にする。"""
        for path in self.root.rglob("*.rs"):
            os.utime(path)

    def test_only_unchanged_files_go_back(self):
        self.write("same.rs", "fn same() {}\n", ago=1000)
        self.write("edited.rs", "fn before() {}\n", ago=1000)
        before = self.mtime("same.rs")
        tm.save(self.root, self.target)
        self.write("edited.rs", "fn after() {}\n")
        self.write("dir/added.rs", "fn added() {}\n")
        self.git("add", ".")
        self.checkout_again()
        self.assertEqual(tm.restore(self.root, self.target), (1, 2))
        self.assertEqual(self.mtime("same.rs"), before)
        for name in ("edited.rs", "dir/added.rs"):
            self.assertGreater(self.mtime(name), self.saved()["saved_ns"], name)

    def test_changed_files_are_newer_even_if_they_look_old(self):
        # コミットの時刻に戻したような古い時刻や、時計の遅れた機械でも、結果より後にする。
        tm.save(self.root, self.target)
        data = self.saved()
        data["saved_ns"] = time.time_ns() + 3600 * SECOND
        (self.target / tm.MANIFEST).write_text(json.dumps(data))
        self.write("edited.rs", "fn after() {}\n", ago=100_000)
        tm.restore(self.root, self.target)
        self.assertGreater(self.mtime("edited.rs"), data["saved_ns"])
        # 次に控えた時刻は、さらに先に進む（戻らない）。
        tm.save(self.root, self.target)
        self.assertGreaterEqual(self.saved()["saved_ns"], self.mtime("edited.rs"))

    def test_saved_time_never_goes_back(self):
        tm.save(self.root, self.target)
        data = self.saved()
        data["saved_ns"] = ahead = time.time_ns() + 3600 * SECOND
        (self.target / tm.MANIFEST).write_text(json.dumps(data))
        tm.save(self.root, self.target)
        self.assertEqual(self.saved()["saved_ns"], ahead)

    def test_uses_the_working_tree_not_the_index(self):
        tm.save(self.root, self.target)
        self.write("edited.rs", "fn not_added() {}\n", ago=100_000)
        self.assertEqual(tm.restore(self.root, self.target), (1, 1))
        self.assertGreater(self.mtime("edited.rs"), self.saved()["saved_ns"])

    def test_moved_content_under_another_name_is_a_change(self):
        tm.save(self.root, self.target)
        self.git("mv", "same.rs", "moved.rs")
        self.assertEqual(tm.restore(self.root, self.target), (1, 1))

    def test_a_missing_or_broken_manifest_changes_nothing(self):
        self.write("same.rs", "fn same() {}\n", ago=1000)
        before = self.mtime("same.rs")
        self.assertIsNone(tm.restore(self.root, self.target))
        self.target.mkdir()
        for text in ("", "{", "[]", '{"version": 0}', '{"version": 1, "saved_ns": 1, "files": {"a": 1}}',
                     '{"version": 1, "saved_ns": 1, "files": {"a": ["b", "c"]}}'):
            (self.target / tm.MANIFEST).write_text(text)
            self.assertIsNone(tm.restore(self.root, self.target), text)
        self.assertEqual(self.mtime("same.rs"), before)

    def test_deleted_files_and_symlinks_are_skipped(self):
        (self.root / "link.rs").symlink_to("same.rs")
        self.git("add", ".")
        (self.root / "edited.rs").unlink()
        self.assertEqual(tm.save(self.root, self.target), 1)

    def test_names_with_spaces_and_japanese(self):
        self.write("日本 語.rs", "// a\n", ago=1000)
        self.git("add", ".")
        before = self.mtime("日本 語.rs")
        tm.save(self.root, self.target)
        self.checkout_again()
        tm.restore(self.root, self.target)
        self.assertEqual(self.mtime("日本 語.rs"), before)


if __name__ == "__main__":
    unittest.main()
