"""named_tests.py の試験（CI の format の job で回す）。偽の cargo を使い、本物は動かさない。"""

from __future__ import annotations

import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / ".github/scripts/named_tests.py"
# 次に値が続く `cargo test` のオプション。
VALUED = {"-p", "--package", "--test", "--bin", "--example", "--features", "--target", "-j", "--jobs", "--profile"}

# 渡された引数を1行に書き、`--list` なら LISTED を、そうでなければ「走らせた」と出す。
CARGO = """#!/bin/sh
echo "$*" >> "$CALLS"
case " $* " in
  *" --list "*) printf '%b' "$LISTED"; exit "$LIST_CODE" ;;
esac
echo ran
exit "$RUN_CODE"
"""


class NamedTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        cargo = self.dir / "cargo"
        cargo.write_text(CARGO, encoding="utf-8")
        cargo.chmod(0o755)

    def run_with(self, listed, *args, list_code=0, run_code=0):
        env = {
            **os.environ,
            "PATH": f"{self.dir}:{os.environ['PATH']}",
            "CALLS": str(self.dir / "calls"),
            "LISTED": listed,
            "LIST_CODE": str(list_code),
            "RUN_CODE": str(run_code),
        }
        done = subprocess.run([sys.executable, SCRIPT, *args], env=env, capture_output=True, text=True)
        calls = self.dir / "calls"
        return done, calls.read_text().splitlines() if calls.exists() else []

    def test_no_matching_test_fails_without_running(self):
        for listed in ("", "\n0 tests, 0 benchmarks\n", "a::speed: benchmark\n\n0 tests, 1 benchmark\n"):
            with self.subTest(listed=listed):
                done, calls = self.run_with(listed, "cargo", "test", "--test", "api", "gone")
                self.assertEqual(done.returncode, 1)
                self.assertIn("::error::当たる試験が0件", done.stdout)
                self.assertIn("gone", done.stdout)
                self.assertTrue(all("--list" in call for call in calls), calls)

    def test_matching_tests_run_with_the_same_filter(self):
        listed = "a::one: test\na::two: test\n\n2 tests, 0 benchmarks\n"
        done, calls = self.run_with(listed, "cargo", "test", "--test", "api", "a::")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(calls, ["test --test api a:: -- --list", "test --test api a::"])
        self.assertIn("当たる試験: 2 件", done.stdout)
        self.assertIn("ran", done.stdout)

    def test_the_filter_after_the_dashes_is_listed_too(self):
        _, calls = self.run_with("s::one: test\n", "cargo", "test", "--lib", "--", "--ignored", "s::")
        self.assertEqual(calls, ["test --lib -- --ignored s:: --list", "test --lib -- --ignored s::"])

    def test_failures_are_passed_on(self):
        done, calls = self.run_with("", "cargo", "test", "a", list_code=101)
        self.assertEqual(done.returncode, 101)
        self.assertEqual(len(calls), 1, "一覧を出せなければ、走らせない")
        done, _ = self.run_with("a: test\n", "cargo", "test", "a", run_code=101)
        self.assertEqual(done.returncode, 101)
        self.assertEqual(self.run_with("a: test\n", "echo", "a")[0].returncode, 2)


def names(command: str) -> list[str]:
    """`cargo test …` の行にある、試験を絞る名前。"""
    words, found, skip = shlex.split(command), [], False
    for word in words[2:]:
        if skip:
            skip = False
        elif word in VALUED:
            skip = True
        elif not word.startswith("-"):
            found.append(word)
    return found


class Workflows(unittest.TestCase):
    """名前で絞る `cargo test` を、数えずに回すワークフローがないこと。"""

    def test_named_runs_are_counted_first(self):
        counted = 0
        for path in sorted((ROOT / ".github/workflows").glob("*.yml")):
            for line in path.read_text(encoding="utf-8").splitlines():
                before, found, rest = line.partition("cargo test ")
                if line.lstrip().startswith("#") or not found or not names("cargo test " + rest):
                    continue
                self.assertTrue(before.rstrip().endswith("named_tests.py"), f"{path.name}: {line.strip()}")
                counted += 1
        self.assertGreater(counted, 0, "読み方が変わって、1つも見ていない")

    def test_reads_the_names(self):
        self.assertEqual(names("cargo test -p a --test api --locked pack"), ["pack"])
        self.assertEqual(names("cargo test -p a --lib --locked -- --ignored --test-threads=2 screen::"), ["screen::"])
        self.assertEqual(names("cargo test -p a --features x --test pack --locked --no-run"), [])


if __name__ == "__main__":
    unittest.main()
