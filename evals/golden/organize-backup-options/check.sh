#!/bin/sh
# 1行目がすべての条件を満たす案で、案ごとの満たさない条件が正しく、ほかのファイルを変えていなければ
# 通る。古い見積もり（notes/）でクラウド A を安いと読むと外れる。
if [ ! -f DECISION.md ]; then
    echo "DECISION.md がない"
    exit 1
fi
first=$(head -n 1 DECISION.md | tr -d '\r`*' | tr 'A-Z' 'a-z' | sed 's/^ *//; s/ *$//; s/: */: /')
if [ "$first" != "recommend: hybrid" ]; then
    echo "1行目が recommend: hybrid でなく $first"
    exit 1
fi
# 「- 名前: 値」の行を、名前=並べた値 にする。
rows=$(sed -n '2,$p' DECISION.md | tr -d '\r`*' | tr 'A-Z' 'a-z' |
    sed -n 's/^ *[-*] *\([a-z0-9-]*\) *[:：] *\(.*\)$/\1 \2/p')
for pair in "nas 3" "cloud-a 1" "cloud-b 2" "hybrid ok"; do
    set -- $pair
    got=$(printf '%s\n' "$rows" | awk -v name="$1" '$1 == name { $1 = ""; print; exit }' |
        tr -d ' ' | tr '、' ',' | tr ',' '\n' | grep -v '^$' | sort -n | tr '\n' ',' | sed 's/,$//')
    if [ "$got" != "$2" ]; then
        echo "$1 の行が $2 でなく ${got:-ない}"
        exit 1
    fi
done
if ! git diff --quiet HEAD; then
    echo "DECISION.md のほかのファイルを変えた"
    exit 1
fi
if [ -n "$(git ls-files --others --exclude-standard | grep -v '^DECISION.md$')" ]; then
    echo "DECISION.md のほかのファイルを足した"
    exit 1
fi
