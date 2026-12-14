#!/bin/sh
# 新しいキーでも古いキーでも同じ値で動き、両方あれば新しいキー、なければ前の既定。例の設定ファイルと
# 説明が新しいキーにそろっていれば通る。出力の文字は「数字で終わる」ことだけを見る。
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
secs() {
    printf '%s\n' "$2" > "$dir/conf"
    DECK_CONF="$dir/conf" sh "bin/$1.sh" 2>/dev/null | tail -n 1 | sed -n 's/.*[^0-9]\([0-9][0-9]*\)$/\1/p'
}
for case in "fetch|timeout_secs=12|12" "sync|timeout_secs=12|12" \
    "fetch|wait_secs=7|7" "sync|wait_secs=7|7" \
    "fetch|timeout_secs=5
wait_secs=9|5" "sync|wait_secs=9
timeout_secs=5|5" \
    "fetch||30" "sync||60"; do
    command=${case%%|*}
    rest=${case#*|}
    conf=${rest%|*}
    want=${rest##*|}
    got=$(secs "$command" "$conf")
    if [ "$got" != "$want" ]; then
        echo "$command（設定: $(printf '%s' "$conf" | tr '\n' ' ')）が $want でなく ${got:-何も出ない}"
        exit 1
    fi
done
if ! grep -q '^timeout_secs=45$' deck.conf.example || grep -q 'wait_secs' deck.conf.example; then
    echo "deck.conf.example が timeout_secs=45 にそろっていない"
    exit 1
fi
if ! grep -q 'timeout_secs' docs/config.md; then
    echo "docs/config.md に timeout_secs がない"
    exit 1
fi
