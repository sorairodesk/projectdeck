"""doc_links.py の試験（CI の format の job で回す）。切れたリンクを仕込んで、落ちることを確かめる（#1340）。"""

from __future__ import annotations

import contextlib
import io
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import doc_links

GOOD = """# はじめ に、`道具`（v2）

[下](#使い方) [隣](b.md) [隣の見出し](b.md#同じ-1) [フォルダ](img/) ![絵](img/a.png "題")
[印](b.md#ここ) [外](https://example.invalid/none) [メール](mailto:a@example.invalid)
[空白](with%20space.md) [上](../README.md) [自分](#はじめ-に道具v2)

`[コードの中](none.md)`

```md
[囲みの中](none.md)
# 囲みの中の見出し
```

## 使い方
"""


class DocLinks(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        # 一時フォルダが symlink の先にあっても、doc_links の resolve() と同じ道のりにする。
        self.root = Path(tmp.name).resolve() / "repo"
        for name, value in (("ROOT", self.root), ("_anchors", {})):
            patch = mock.patch.object(doc_links, name, value)
            patch.start()
            self.addCleanup(patch.stop)
        self.write("README.md", "# 表紙\n")
        self.write("docs/b.md", '# 同じ\n\n# 同じ\n\n<a id="ここ"></a>\n')
        self.write("docs/with space.md", "")
        self.write("docs/img/a.png", "")
        self.write("docs/a.md", GOOD)
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)

    def write(self, path, text):
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text, encoding="utf-8")

    def check(self, *paths):
        subprocess.run(["git", "add", "-A"], cwd=self.root, check=True)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = doc_links.main([str(self.root / p) for p in paths])
        return code, out.getvalue()

    def test_good_links_pass(self):
        code, said = self.check()
        self.assertEqual(code, 0, said)
        self.assertIn("4 個のファイル", said)

    def test_a_broken_link_fails_with_the_place_and_the_fix(self):
        (self.root.parent / "outside.md").write_text("", encoding="utf-8")
        for link, why in {
            "none.md": "リンク先 'none.md' がない",
            "img/b.png": "同じ場所に 'a.png' がある",
            "#使いかた": "近い見出しは #使い方",
            "#囲みの中の見出し": "見出し #囲みの中の見出し がない",
            "b.md#同じ-2": "docs/b.md に見出し #同じ-2 がない",
            "/docs/b.md": "/ から始まるパスは使わない",
            "../../outside.md": "リポジトリの外を指している",
        }.items():
            with self.subTest(link=link):
                self.write("docs/a.md", GOOD + f"\n[切れた]({link})\n")
                doc_links._anchors.clear()
                code, said = self.check()
                self.assertEqual(code, 1)
                self.assertIn("1 件切れている", said)
                self.assertIn(f"docs/a.md:{len(GOOD.splitlines()) + 2}: リンク {link!r}", said)
                self.assertIn(why, said)

    def test_moving_the_target_breaks_the_link(self):
        (self.root / "docs/b.md").rename(self.root / "docs/c.md")
        code, said = self.check()
        self.assertEqual(code, 1)
        self.assertIn("3 件切れている", said)

    def test_only_given_files_are_read_and_golden_ones_are_skipped(self):
        self.write("evals/golden/x/a.md", "[切れた](none.md)\n")
        self.assertEqual(self.check()[0], 0)
        self.write("docs/bad.md", "[切れた](none.md)\n")
        self.assertEqual(self.check("docs/a.md")[0], 0)
        self.assertEqual(self.check("docs/bad.md")[0], 1)


if __name__ == "__main__":
    unittest.main()
