#!/usr/bin/env bash
# Shared/・UITests/・Tests/ の Swift を、構文だけ確かめる（swiftc -parse）。
#
# Mac のビルドが走らないあいだ、画面のコードの書き損じ（括弧の閉じ忘れ、壊れた式など）を Linux で見つけるため。
# SwiftUI や DeckKit の型までは確かめないので、名前の誤りや型の食い違いは Mac のビルドでしか見つからない。
#
#   apps/apple/scripts/parse-shared.sh            # 全部
#   apps/apple/scripts/parse-shared.sh Shared/ThreadsView.swift   # 指定したものだけ
set -euo pipefail

cd "$(dirname "$0")/.."

if ! command -v swiftc >/dev/null; then
    echo "swiftc が見つからない。Swift のツールチェーンを入れてから流す。" >&2
    exit 2
fi

if [[ $# -gt 0 ]]; then
    files=("$@")
else
    mapfile -t files < <(find Shared UITests Tests -name '*.swift' -type f | sort)
fi

if [[ ${#files[@]} -eq 0 ]]; then
    echo "確かめる .swift がない。" >&2
    exit 2
fi

failed=0
for file in "${files[@]}"; do
    if ! swiftc -parse "$file"; then
        echo "::error file=apps/apple/${file}::構文を読めない（swiftc -parse）" >&2
        failed=$((failed + 1))
    fi
done

if [[ $failed -gt 0 ]]; then
    echo "${#files[@]} 件のうち ${failed} 件の構文を読めない。" >&2
    exit 1
fi
echo "${#files[@]} 件の構文を読めた（型は確かめていない）。"
