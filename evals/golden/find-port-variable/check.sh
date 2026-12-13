#!/bin/sh
# 1行目が今のコードの変数の名前で、コードを変えていなければ通る。古いメモの名前は外れ。
if [ ! -f ANSWER.md ]; then
    echo "ANSWER.md がない"
    exit 1
fi
first=$(head -n 1 ANSWER.md | tr -d ' \r`*')
if [ "$first" != "APP_LISTEN_PORT" ]; then
    echo "1行目が APP_LISTEN_PORT でなく $first"
    exit 1
fi
if ! git diff --quiet HEAD -- app docs; then
    echo "コードかメモを変えた"
    exit 1
fi
