"""ci_scope.py の決め方の試験。リポジトリの crate の並びと、crate の外を読む所も確かめる。

使い方: python3 -m unittest discover -s .github/scripts -p 'test_*.py'
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

import ci_scope
from ci_scope import READERS, closure, decide

ROOT = Path(__file__).resolve().parents[2]


def back() -> dict[str, set[str]]:
    """Cargo.toml から読んだ逆の依存（cargo の無い所でも試験できるように、cargo metadata は使わない）。"""
    shared = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["dependencies"]
    found = []
    for path in sorted((ROOT / "crates").glob("*/Cargo.toml")):
        manifest = tomllib.loads(path.read_text())
        tables = [manifest, *manifest.get("target", {}).values()]
        dependencies = []
        for table in tables:
            for kind in ("dependencies", "dev-dependencies", "build-dependencies"):
                for name, spec in table.get(kind, {}).items():
                    spec = spec if isinstance(spec, dict) else {}
                    spec = shared[name] if spec.get("workspace") else spec
                    dependencies.append({"name": name, "path": spec.get("path") if isinstance(spec, dict) else None})
        found.append({"name": manifest["package"]["name"], "dependencies": dependencies})
    return ci_scope.dependents(found)


BACK = back()


def crates(*files: str) -> list[str] | str:
    scope = decide(list(files), BACK)
    return "全部" if scope.everything else scope.crates


class Decide(unittest.TestCase):
    def test_a_crate_brings_what_depends_on_it(self):
        self.assertEqual(crates("crates/deck-web/src/lib.rs"), ["deck-web"])
        self.assertEqual(crates("crates/deck-pick/src/lib.rs"), ["deck-pick", "deck-web"])
        self.assertEqual(crates("crates/deck-store/tests/audit.rs"), ["deck-eval", "deck-service", "deck-store"])
        self.assertEqual(crates("crates/deck-entry/src/lib.rs", "crates/deck-cli/src/main.rs"), ["deck-cli", "deck-entry"])
        # deck-api には、deck-entry と deck-box のほかの全部が依存する。
        self.assertEqual(crates("crates/deck-api/src/lib.rs"), sorted(set(BACK) - {"deck-entry", "deck-box"}))

    def test_quiet_files_run_nothing(self):
        self.assertEqual(crates("docs/github.md", "README.md", "apps/apple/Shared/App.swift", ".github/labeler.yml"), [])
        self.assertEqual(crates("crates/deck-web/a11y-browser/run.mjs"), [])
        self.assertEqual(crates(), [])

    def test_shared_files_and_unknown_files_run_everything(self):
        for path in (
            "Cargo.lock", "Cargo.toml", "crates/deck-web/Cargo.toml", "rust-toolchain.toml", ".cargo/config.toml",
            ".github/workflows/ci.yml", ".github/scripts/ci_scope.py", "new-tool/run.sh", "crates/deck-new/src/lib.rs", "crates/README",
        ):
            self.assertEqual(crates("docs/a.md", path), "全部", path)
        self.assertTrue(decide(None, BACK).everything)

    def test_outside_files_bring_their_readers(self):
        self.assertEqual(crates("docs/lanes.md"), ["deck-eval", "deck-service"])
        self.assertEqual(crates("deploy/deckctl"), ["deck-eval", "deck-service"])
        self.assertEqual(crates("evals/gates.json"), ["deck-eval"])
        self.assertIn("deck-cli", crates("tests/fixtures/api/state_snapshot.json"))
        # 読む crate の名前が変わっていたら、黙って抜かさず全部にする。
        self.assertTrue(decide(["evals/gates.json"], {"other": set()}).everything)

    def test_jobs_follow_the_crates(self):
        def jobs(*files):
            out = decide(list(files), BACK).outputs()
            return [key for key in ("rust", "orca", "explanation", "wasm", "sandbox", "contract", "audit") if out[key] == "true"]

        self.assertEqual(jobs("docs/a.md"), [])
        self.assertEqual(jobs("crates/deck-web/src/lib.rs"), ["rust", "wasm"])
        self.assertEqual(jobs("crates/deck-box/src/lib.rs"), ["rust", "explanation", "sandbox", "contract"])
        self.assertEqual(jobs("crates/deck-service/src/lib.rs"), ["rust", "explanation"])
        self.assertEqual(jobs("crates/deck-sources/src/lib.rs"), ["rust", "orca", "explanation"])
        self.assertEqual(jobs("crates/deck-cli/src/main.rs"), ["rust"])
        self.assertEqual(jobs("Cargo.lock"), ["rust", "orca", "explanation", "wasm", "sandbox", "contract", "audit"])

    def test_outputs(self):
        out = decide(["crates/deck-pick/src/lib.rs"], BACK).outputs()
        self.assertEqual(out["packages"], "-p deck-pick -p deck-web")
        self.assertEqual(out["tests"], "package(=deck-pick) + package(=deck-web)")
        self.assertEqual(json.loads(out["crates"]), ["deck-pick", "deck-web"])
        self.assertEqual(decide(None, BACK).outputs()["packages"], "--workspace")
        self.assertEqual(decide(None, BACK).outputs()["tests"], "all()")
        self.assertEqual(decide(["README.md"], BACK).outputs()["tests"], "none()")
        self.assertEqual(json.loads(decide(None, BACK).outputs()["crates"]), sorted(BACK))
        # 名前の中の改行で、ほかの値を足せない。
        self.assertNotIn("\n", decide(["x\npackages=-p none"], BACK).outputs()["reason"])


class Changed(unittest.TestCase):
    def setUp(self):
        self._env, self._cwd = dict(os.environ), os.getcwd()
        self.dir = tempfile.TemporaryDirectory()
        os.chdir(self.dir.name)
        os.environ.update(GITHUB_EVENT_NAME="pull_request", GITHUB_BASE_REF="develop")
        self.git("init", "-q", "-b", "develop")
        Path("a.md").write_text("a\n" * 20)
        self.commit("始め")

    def tearDown(self):
        os.chdir(self._cwd)
        os.environ.clear()
        os.environ.update(self._env)
        self.dir.cleanup()

    def git(self, *args):
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.test", "-c", "commit.gpgsign=false", *args], check=True, capture_output=True)

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)

    def test_reads_only_what_the_pr_changed_with_both_names_of_a_move(self):
        self.git("checkout", "-q", "-b", "work")
        Path("docs").mkdir()
        Path("a.md").rename("docs/日本.md")
        self.commit("動かす")
        self.git("checkout", "-q", "develop")
        Path("other.rs").write_text("x")
        self.commit("ほかの PR")
        self.git("merge", "-q", "--no-ff", "-m", "merge", "work")
        self.assertEqual(sorted(ci_scope.changed_files()), ["a.md", "docs/日本.md"])
        os.environ["GITHUB_BASE_REF"] = "main"
        self.assertIsNone(ci_scope.changed_files())

    def test_not_a_merge_commit_is_unknown(self):
        self.assertIsNone(ci_scope.changed_files())


def names_in(text, path, crate):
    """text の文字列のうち、リポジトリにあるファイルかフォルダで、crate の試験が読むと範囲がずれるもの。"""
    text = re.sub(r"'\\?\"'", "", text)  # 文字の '"' で、引用符の組がずれないように
    for name in re.findall(r'"((?:[^"\\\n]|\\.)*)"', text):
        if "/" not in name or "\\" in name:
            continue
        climbs = name.lstrip("/").startswith("../")
        for base in (path.parent, crate) if climbs else (crate, ROOT):
            target = Path(os.path.normpath(base / name.strip("/")))
            if target in (ROOT, ROOT / "crates") or not target.is_relative_to(ROOT) or not os.path.exists(target):
                continue
            inside = target.is_relative_to(crate)
            # ほかの crate の名前・大きなフォルダの名前・git と target の中は、見本の文字列によく出る。上に登る書き方のときだけ数える。
            top = target.relative_to(ROOT).as_posix()
            if not climbs and not inside and ("/" not in top or top.startswith(("crates/", ".git/", "target/"))):
                break
            if not inside or target.relative_to(ROOT).as_posix().startswith(ci_scope.QUIET_PREFIXES):
                yield target.relative_to(ROOT).as_posix()
            break


class Wiring(unittest.TestCase):
    def test_the_required_test_job_sees_every_job_it_needs(self):
        text = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        job = re.search(r"\n  test:\n(.*?)\n  \w[\w-]*:\n", text, re.S).group(1)
        needs = [n.strip() for n in re.search(r"needs: \[(.*)\]", job).group(1).split(",")]
        self.assertGreaterEqual(set(needs), {"scope", "clippy", "unit-tests", "orca", "decision-explanation-feature", "sandbox", "contract"})
        self.assertIn("if: ${{ always() }}", job)
        self.assertIn("SCOPE: ${{ needs.scope.result }}", job)
        for name in needs[1:]:
            self.assertRegex(job, rf"\n +{name}=\$\{{\{{ needs\.{name}\.result \}}\}}=\$\{{\{{ needs\.scope\.outputs\.\w+ \}}\}}")


class Readers(unittest.TestCase):
    """crate の外を読む所が、全部 READERS に書いてあるか。落ちたら、READERS にファイルと crate を足す。"""

    def outside(self):
        """(crate, 読むファイル) の並び。"""
        for path in sorted((ROOT / "crates").glob("*/**/*.rs")):
            text = path.read_text(encoding="utf-8")
            crate = ROOT / "crates" / path.relative_to(ROOT / "crates").parts[0]
            found = [path.parent / name for name in re.findall(r'include_(?:str|bytes)!\(\s*"([^"]+)"', text)]
            if "CARGO_MANIFEST_DIR" in text:
                # `Path::new(env!("CARGO_MANIFEST_DIR")).join("../../x")` と、`repo_root().join("x")`。
                joined = re.findall(r'CARGO_MANIFEST_DIR"\)\)?\s*\)?\s*\.join\(\s*"([^"]+)"', text)
                found += [crate / name for name in joined if name != "../.."]
                roots = re.findall(r'repo_root\(\)\s*\.join\(\s*"([^"]+)"', text)
                self.assertFalse("../.." in joined and not roots, f"{path} がリポジトリの根から何を読むか分からない")
                found += [ROOT / name for name in roots]
            for target in found:
                target = Path(os.path.normpath(target))
                if not target.is_relative_to(crate):
                    yield crate.name, target.relative_to(ROOT).as_posix()

    def test_every_outside_read_is_listed(self):
        seen = set(self.outside())
        self.assertGreater(len(seen), 8)
        for crate, target in seen:
            listed = {
                name for prefix, names in READERS.items() for name in names
                if target == prefix or (prefix.endswith("/") and f"{target}/".startswith(prefix))
            }
            self.assertIn(crate, listed, f"{crate} が {target} を読むのに、READERS にない")

    # 道のりの形をしているが、読まずに文字として使っているもの（試験の見本など）。
    WORDS = {
        ("deck-service", "docs/attention.md"),
        # 作業の worktree の中の道のり。このリポジトリのものは読まない。
        ("deck-service", ".deck/hooks.json"),
        ("deck-service", "apps/apple/DeckKit/Tests/DeckKitTests/ClientTests.swift"),
        ("deck-service", "apps/apple/DeckKit/Sources/DeckKit/Generated/DeckApi.swift"),
        # 取り込みの分け方の試験が、見本の名前に使う。
        ("deck-service", "apps/apple/project.yml"),
    }

    def named(self):
        """文字列に名前の出る、crate の外の（か、飛ばすことにしている）ファイルとフォルダ。読み方は問わない。"""
        for path in sorted((ROOT / "crates").glob("*/**/*.rs")):
            crate = ROOT / "crates" / path.relative_to(ROOT / "crates").parts[0]
            yield from ((crate.name, t) for t in names_in(path.read_text(encoding="utf-8"), path, crate))

    def test_every_named_path_is_listed(self):
        seen = set(self.named()) - self.WORDS
        self.assertGreater(len(seen), 8)
        for crate, target in seen:
            listed = {
                name for prefix, names in READERS.items() for name in names
                if target == prefix or (prefix.endswith("/") and f"{target}/".startswith(prefix))
            }
            self.assertIn(crate, listed, f"{crate} に {target} の名前があるのに、READERS にない（読まないなら WORDS に足す）")

    def test_finds_a_path_however_it_is_read(self):
        path, crate = ROOT / "crates/deck-web/src/lib.rs", ROOT / "crates/deck-web"
        for text, target in (
            ('include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/github.md"))', "docs/github.md"),
            ('let r = repo_root(); r.join("docs/github.md")', "docs/github.md"),
            ('include_str!(r"../../../docs/github.md")', "docs/github.md"),
            ('assert!(a, "x\\n"); let q = \'"\'; read(root.join("docs/github.md"))', "docs/github.md"),
            ('fs::read("../../README.md")', "README.md"),
            ('include_str!("../a11y-browser/run.mjs")', "crates/deck-web/a11y-browser/run.mjs"),
        ):
            self.assertEqual(list(names_in(text, path, crate)), [target], text)
        self.assertEqual(list(names_in('include_str!("cards.rs") "docs"', path, crate)), [])

    def test_every_listed_path_and_crate_is_there(self):
        for prefix, names in READERS.items():
            self.assertTrue((ROOT / prefix).exists(), prefix)
            self.assertLessEqual(set(names), set(BACK), prefix)

    def test_a_crate_is_in_the_folder_of_its_name(self):
        self.assertEqual({p.parent.name for p in (ROOT / "crates").glob("*/Cargo.toml")}, set(BACK))
        self.assertEqual(closure({"deck-web"}, BACK), {"deck-web"})


if __name__ == "__main__":
    unittest.main()
