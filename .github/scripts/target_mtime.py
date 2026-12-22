"""コンパイル結果（target）を実行の間で使い回すために、変わっていないファイルの更新時刻をそろえる。

cargo は、ソースの更新時刻がコンパイル結果より新しいと、組み直しが要ると見なす。CI の checkout は
毎回すべてのファイルを今の時刻で書くので、target を取り出しただけでは全部が組み直しになる。

そこで、target を保存するときに「ファイルの中身（git の blob の ID）と更新時刻」の表を target の中に
置いておき、取り出したあとに、**中身が表と同じファイルだけ**、表の時刻へ戻す。

    python3 .github/scripts/target_mtime.py restore target   # target を取り出したあと、cargo の前
    python3 .github/scripts/target_mtime.py save target      # cargo のあと、target を保存する前

古い結果を新しいと取り違えないための決まり:

- 時刻は git の履歴（コミットの時刻）からは決めない。PR の変更は、develop の結果より前にコミットされて
  いることがあり、その時刻に戻すと、変わったのに組み直されない。
- 中身が違う・表にないファイルは、表を書いた時刻より必ず後にする。実行する機械の時計が遅れていても、
  保存してある結果より古くならない。
- 増えただけのファイルは、cargo が見ていないので組み直しにならない（手元の cargo と同じ）。`x.rs` があるのに
  `x/mod.rs` を足したときの E0761 がこれに当たるが、`cargo fmt`（必須の `format`）が同じ誤りで落とす。
- 表が読めない・形が違うときは、時刻を戻さない。cargo は全部を組み直すので、遅くなるだけで結果は正しい。
"""

import json
import os
import subprocess
import sys
import time
from pathlib import Path

MANIFEST = "ci-mtime.json"
VERSION = 1
SECOND = 1_000_000_000


def tracked(root):
    """git が見ているファイルの、作業ツリーの今の中身の blob の ID（道のり → ID）。

    シンボリックリンクと、消えているファイルは入れない。index の ID ではなく中身から求めるので、
    checkout のあとに書き換わっていても取り違えない。
    """
    listed = subprocess.run(
        ["git", "ls-files", "-z"], cwd=root, check=True, capture_output=True
    ).stdout.decode()
    paths = [p for p in listed.split("\0") if p and "\n" not in p]
    paths = [p for p in paths if (root / p).is_file() and not (root / p).is_symlink()]
    ids = subprocess.run(
        ["git", "hash-object", "--no-filters", "--stdin-paths"],
        cwd=root,
        check=True,
        capture_output=True,
        input="".join(f"{p}\n" for p in paths).encode(),
    ).stdout.decode().split()
    if len(ids) != len(paths):
        raise RuntimeError(f"blob の ID の数（{len(ids)}）がファイルの数（{len(paths)}）と違う")
    return dict(zip(paths, ids))


def load(manifest):
    """表を読む。ない・壊れている・版が違うときは None。"""
    try:
        data = json.loads(manifest.read_text())
        if data["version"] != VERSION or not isinstance(data["saved_ns"], int):
            return None
        for blob, mtime in data["files"].values():
            if not isinstance(blob, str) or not isinstance(mtime, int):
                return None
        return data
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return None


def save(root, target):
    files = {}
    # 時計の遅れた機械で保存しても、前に控えた時刻（target に残る結果はそれより前のもの）より戻らない。
    before = load(target / MANIFEST)
    newest = before["saved_ns"] if before else 0
    for path, blob in tracked(root).items():
        mtime = (root / path).stat().st_mtime_ns
        files[path] = [blob, mtime]
        newest = max(newest, mtime)
    # restore が先の時刻を付けていても、次の「変わったファイル」がさらに後になるようにする。
    data = {"version": VERSION, "saved_ns": max(time.time_ns(), newest), "files": files}
    target.mkdir(parents=True, exist_ok=True)
    (target / MANIFEST).write_text(json.dumps(data))
    return len(files)


def restore(root, target):
    """時刻を戻した数と、変わったと見なした数を返す。表がなければ None。"""
    data = load(target / MANIFEST)
    if data is None:
        return None
    changed_ns = max(time.time_ns(), data["saved_ns"] + 2 * SECOND)
    same = changed = 0
    for path, blob in tracked(root).items():
        before = data["files"].get(path)
        if before is not None and before[0] == blob:
            os.utime(root / path, ns=(before[1], before[1]))
            same += 1
        else:
            os.utime(root / path, ns=(changed_ns, changed_ns))
            changed += 1
    return same, changed


def main(argv):
    if len(argv) != 3 or argv[1] not in ("save", "restore"):
        print("使い方: target_mtime.py save|restore <target のフォルダ>", file=sys.stderr)
        return 2
    root, target = Path.cwd(), Path(argv[2])
    if argv[1] == "save":
        print(f"{save(root, target)} 個のファイルの中身と時刻を控えた")
        return 0
    result = restore(root, target)
    if result is None:
        print("控えがないので、時刻はそのままにする（全部を組み直す）")
    else:
        print(f"中身が同じ {result[0]} 個の時刻を戻した。変わった・増えたのは {result[1]} 個")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
