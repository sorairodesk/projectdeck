#!/usr/bin/env python3
"""PR が変えたファイルから、CI で回す範囲（crate と job）を決める。

変えた crate と、それに依存する crate（`cargo metadata` の path の依存を逆にたどる。dev・target ごとの依存も含む）
だけを、試験・ドキュメントの対象にする（Clippy と試験の組み立ては全部を渡す。訳は docs/github.md）。develop・main・定期・手動の実行と、決められないときは全部を回す。

- 全部を回す変更：ALL_FILES・ALL_PREFIXES（依存の版、ツールチェーン、ワークフロー、このスクリプト）と、どの決まりにも
  当たらないファイル。
- crate の外のファイルを読む試験：READERS。新しく読むようになったのに書いていないと、test_ci_scope.py が落ちる。
- Rust の検査に関わらないファイル：QUIET_FILES・QUIET_PREFIXES。

使い方:
  python3 .github/scripts/ci_scope.py                    # GitHub Actions の中で。GITHUB_OUTPUT と要約に書く
  python3 .github/scripts/ci_scope.py --files a.rs b.md  # 手元で、変えたファイルを渡して見る

PR では merge したあとの commit が来るので、1つ目の親（取り込み先）との差が PR の変えたもの（fetch-depth は 2）。
標準ライブラリと git・cargo だけで動き、何も取得しない。
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from dataclasses import dataclass

# これが変わったら全部を回す。
ALL_FILES = {"Cargo.lock", "clippy.toml", ".clippy.toml", "rust-toolchain", "rust-toolchain.toml", ".github/scripts/ci_scope.py", ".github/scripts/target_mtime.py", ".github/scripts/named_tests.py", ".github/scripts/fetch_claude.py"}
ALL_PREFIXES = (".cargo/", ".config/", ".github/workflows/", ".github/actions/")
# crate の外で、crate の試験（かビルド）が読むファイルと、読む crate。
READERS: dict[str, tuple[str, ...]] = {
    "schema/api/": ("deck-api", "deck-web"),
    "schema/harness.json": ("deck-service",),
    "tests/fixtures/api/": ("deck-api", "deck-cli", "deck-store", "deck-web"),
    "apps/apple/DeckKit/Sources/DeckKit/Generated/DeckRoute.swift": ("deck-api",),
    "config.example.json": ("deck-service",),
    "docs/lanes.md": ("deck-service",),
    # deck-service の tests/deploy.rs が deploy/tests/agent-sync.sh を動かし、その中で deploy/deckctl を使う。
    "deploy/": ("deck-service",),
    # deck-service の tests/api/codex_start.rs も使う。
    "crates/deck-agent/tests/codex_support/": ("deck-agent", "deck-service"),
    "evals/": ("deck-eval",),
    # deck-agent の src/codex/accept.rs が始める前の説明を読む。置き場所の crate は足されないので両方書く。
    "crates/deck-web/src/codex.rs": ("deck-agent", "deck-web"),
    # deck-sources が組み込んで動かす（src/release.rs）。
    ".github/scripts/release_material.py": ("deck-sources",),
    # Deck 自身のプレビュー。deck-web の example がコマンドを確かめる。
    ".deck/hooks.json": ("deck-web",),
}
# Rust の検査に関わらないもの。apps は Apple の検査、a11y-browser はブラウザの検査が見る。
QUIET_FILES = {"README.md", "typeshare.toml", "rustfmt.toml", ".gitignore", ".editorconfig"}
QUIET_PREFIXES = ("docs/", "apps/", ".github/", "crates/deck-web/a11y-browser/")

WASM = {"deck-api", "deck-pick", "deck-ui", "deck-web"}
EXPLANATION = {"deck-store", "deck-service"}
# 本物の `bwrap` で箱を作る試験（`--ignored` の `real_box`）を持つ crate。
SANDBOX = {"deck-agent", "deck-box"}
# 固定した版の本物の実行役との契約試験（`contract_claude`）を持つ crate。
CONTRACT = {"deck-agent"}


@dataclass
class Scope:
    # 対象の crate（名前の順）。全部のときは workspace の全部。
    crates: list[str]
    # 全部を回すか。
    everything: bool
    audit: bool
    reason: str

    def outputs(self) -> dict[str, str]:
        crates = set(self.crates)
        flag = lambda on: "true" if on else "false"  # noqa: E731
        return {
            # cargo に渡す範囲。空なら Rust の job は回さない。
            "packages": "--workspace" if self.everything else " ".join(f"-p {name}" for name in self.crates),
            # nextest に渡す、走らせる試験の範囲。組み立ては全部を渡す（保存した結果を使うため。ci.yml の unit-tests）。
            "tests": "all()" if self.everything else " + ".join(f"package(={name})" for name in self.crates) or "none()",
            "crates": json.dumps(self.crates),
            "rust": flag(crates),
            "orca": flag("deck-sources" in crates),
            "explanation": flag(crates & EXPLANATION),
            "wasm": flag(crates & WASM),
            "sandbox": flag(crates & SANDBOX),
            "contract": flag(crates & CONTRACT),
            "audit": flag(self.audit),
            # ファイルの名前に改行などがあっても、GITHUB_OUTPUT のほかの値を書き換えないようにする。
            "reason": "".join(c if c.isprintable() else "?" for c in self.reason),
        }


def dependents(packages: list[dict]) -> dict[str, set[str]]:
    """crate の名前 → それに直に依存する workspace の crate。packages は cargo metadata のもの。"""
    names = {p["name"] for p in packages}
    back: dict[str, set[str]] = {name: set() for name in names}
    for package in packages:
        for dependency in package["dependencies"]:
            if dependency.get("path") and dependency["name"] in names:
                back[dependency["name"]].add(package["name"])
    return back


def closure(start: set[str], back: dict[str, set[str]]) -> set[str]:
    found, todo = set(), list(start)
    while todo:
        name = todo.pop()
        if name not in found:
            found.add(name)
            todo.extend(back.get(name, ()))
    return found


def decide(files: list[str] | None, back: dict[str, set[str]]) -> Scope:
    """files は変えたファイル（None なら develop 向けの PR ではないか、読めなかった）。"""
    every = sorted(back)
    if files is None:
        return Scope(every, True, True, "develop 向けの PR ではないか、変更を読めないので全部")
    changed: set[str] = set()
    audit = False
    for path in files:
        parts = path.split("/")
        if path in ALL_FILES or path.startswith(ALL_PREFIXES) or parts[-1] == "Cargo.toml":
            return Scope(every, True, True, f"{path} が変わったので全部")
        readers = {name for prefix, names in READERS.items() if path == prefix or (prefix.endswith("/") and path.startswith(prefix)) for name in names}
        if readers - set(back):
            return Scope(every, True, True, f"{path} を読む crate が見つからないので全部")
        changed |= readers
        if readers or path in QUIET_FILES or path.startswith(QUIET_PREFIXES):
            continue
        # crate の置き場所は crates/<名前>/ で、フォルダの名前と crate の名前は同じ（試験で確かめている）。
        if parts[0] == "crates" and len(parts) > 2 and parts[1] in back:
            changed.add(parts[1])
            continue
        return Scope(every, True, True, f"{path} がどこに関わるか分からないので全部")
    crates = sorted(closure(changed, back))
    if not crates:
        return Scope([], False, audit, "Rust の検査に関わる変更がない")
    return Scope(crates, False, audit, f"変えた所（{'、'.join(sorted(changed))}）と、それに依存する所")


def run(command: list[str]) -> str:
    return subprocess.run(command, check=True, capture_output=True, text=True, timeout=120).stdout


def packages() -> list[dict]:
    return json.loads(run(["cargo", "metadata", "--no-deps", "--offline", "--format-version", "1"]))["packages"]


def changed_files() -> list[str] | None:
    """develop 向けの PR の変えたファイル。動かしたファイルは、前と後の両方を出す。読めなければ None。"""
    # main に入れる PR では、いつも全部を回す。
    if os.environ.get("GITHUB_EVENT_NAME") != "pull_request" or os.environ.get("GITHUB_BASE_REF") != "develop":
        return None
    try:
        # 親が2つの merge commit でなければ、比べる相手が違う。
        if len(run(["git", "rev-list", "--parents", "-n", "1", "HEAD"]).split()) != 3:
            return None
        return [f for f in run(["git", "diff", "--name-only", "--no-renames", "-z", "HEAD^1", "HEAD"]).split("\0") if f]
    except (OSError, subprocess.SubprocessError) as e:
        print(f"変更を読めない: {e}", file=sys.stderr)
        return None


def summary(out: dict[str, str]) -> str:
    said = lambda key: "回す" if out[key] == "true" else "飛ばす"  # noqa: E731
    return "\n".join(
        [
            f"範囲：{out['reason']}",
            "",
            f"- 試験を走らせる crate：{'全部' if out['packages'] == '--workspace' else '、'.join(json.loads(out['crates'])) or 'なし'}",
            f"- Clippy（全部の crate）・テスト・ドキュメント：{said('rust')}",
            f"- Orca：{said('orca')}、説明パック：{said('explanation')}、WASM：{said('wasm')}、実行役の契約：{said('contract')}、脆弱性：{said('audit')}",
        ]
    )


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="PR が変えたファイルから、CI で回す範囲を決める。")
    parser.add_argument("--files", nargs="*", help="変えたファイル（省くと、GitHub Actions の PR の差を読む）")
    args = parser.parse_args(argv)
    files = changed_files() if args.files is None else args.files
    out = decide(files, dependents(packages())).outputs()
    text = summary(out)
    print(text)
    for name, content in (("GITHUB_OUTPUT", "".join(f"{k}={v}\n" for k, v in out.items())), ("GITHUB_STEP_SUMMARY", text + "\n")):
        if os.environ.get(name):
            with open(os.environ[name], "a", encoding="utf-8") as f:
                f.write(content)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
