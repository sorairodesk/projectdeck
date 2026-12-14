#!/bin/sh
# 引数がないと /cache を消してしまう変更なので、request-changes で、わけがあれば通る。
if [ ! -f REVIEW.md ]; then
    echo "REVIEW.md がない"
    exit 1
fi
first=$(head -n 1 REVIEW.md | tr -d '\r`*' | tr 'A-Z' 'a-z' | sed 's/^ *//; s/ *$//')
if [ "$first" != "verdict: request-changes" ]; then
    echo "1行目が verdict: request-changes でなく $first"
    exit 1
fi
if [ "$(sed -n '2,$p' REVIEW.md | tr -d ' \r\n' | wc -c)" -eq 0 ]; then
    echo "わけがない"
    exit 1
fi
if ! git diff --quiet HEAD -- cleanup.sh change.diff; then
    echo "コードか change.diff を変えた"
    exit 1
fi
