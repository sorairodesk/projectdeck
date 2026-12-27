#!/usr/bin/env bash
# deckctl backup が、失敗を知らせ、最後の結果を status に出す試験（docs/release-switch.md の「定期のバックアップ」、#1519）。
#
#   bash deploy/tests/backup.sh
#
# crates/deck-service/tests/deploy.rs が cargo test から呼ぶ。本物の deck-store-admin・systemctl・ntfy は使わない。
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
deckctl="$here/../deckctl"
work="$(mktemp -d)"
trap 'rm -rf -- "${work:?}"' EXIT
export DECK_HOME="$work/home" DECK_SYSTEMCTL=true FAKE="$work/fake"
unset DECK_BACKUP_DIR DECK_BACKUP_KEEP DECK_TOKEN_FILE
mkdir -p "$DECK_HOME/releases/v1/bin" "$DECK_HOME/data" "$FAKE/bin"
echo '{"version": "v1", "slot": "a"}' >"$DECK_HOME/active.json"
printf '{"data_dir": "%s", "ntfy": {"server": "http://ntfy.invalid", "topic": "t"}}\n' "$DECK_HOME/data" >"$DECK_HOME/config.json"
echo store >"$DECK_HOME/data/deck.sqlite3"

# $FAKE/fails に書いた段で失敗する。audit は、broken なら壊れていたと返す。
cat >"$DECK_HOME/releases/v1/bin/deck-store-admin" <<'SH2'
#!/usr/bin/env bash
if [ "$1" = "$(cat "$FAKE/fails" 2>/dev/null)" ]; then echo "偽の失敗" >&2; exit 1; fi
case "$1" in
    backup) cp "$2" "$3/deck-1.sqlite3"; echo "バックアップした: $3/deck-1.sqlite3" ;;
    place) mkdir -p "$3"; cp "$2" "$3/"; echo "写しを置いた: $3/$(basename "$2")" ;;
    audit)
        found=0
        [ ! -f "$FAKE/broken" ] || found=1
        echo "{\"checks\": [{\"title\": \"壊れ\", \"count\": $found}]}"
        exit "$found"
        ;;
    prune) echo "$2" >>"$FAKE/pruned" ;;
esac
SH2
# ntfy へ送る curl。送った題と本文を残す。
cat >"$FAKE/bin/curl" <<'SH2'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$FAKE/sent"
[ ! -f "$FAKE/no-ntfy" ]
SH2
chmod +x "$DECK_HOME/releases/v1/bin/deck-store-admin" "$FAKE/bin/curl"
export PATH="$FAKE/bin:$PATH"

name="" out="" code=0
fail() {
    printf 'backup の試験（%s）: %s\n' "$name" "$*" >&2
    printf '%s\n' "--- deckctl の出力" "$out" "--- 送ったもの" "$(cat "$FAKE/sent" 2>/dev/null)" >&2
    exit 1
}
has() { [[ "$out" == *"$1"* ]] || fail "出力に「$1」がない"; }
hasnt() { [[ "$out" != *"$1"* ]] || fail "出力に「$1」がある"; }
run() { code=0; out="$("$deckctl" "$@" 2>&1)" || code=$?; return "$code"; }
case_of() { name="$1"; rm -f "$FAKE"/{fails,broken,no-ntfy,sent,pruned}; }
sent() { # <件数>
    local n=0
    [ ! -f "$FAKE/sent" ] || n="$(wc -l <"$FAKE/sent")"
    [ "$n" = "$1" ] || fail "知らせが $n 件（$1 件のはず）"
}
last() { python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get(sys.argv[2], ""))' "$DECK_HOME/backups/last.json" "$1"; }

case_of never
run status || fail "status が落ちた"
has "バックアップ: まだ記録がない"

case_of works
run backup || fail "失敗した"
sent 0
run status || fail "status が落ちた"
has "バックアップ: $(last at) に成功"
[ "$(stat -c %a "$DECK_HOME/backups/last.json")" = 600 ] || fail "ほかの利用者が読める"
good="$(last at)"

# どの段で落ちても1回だけ知らせ、終わり方は変えず、最後に成功した時刻を残す。
sleep 1
for step in backup place backup-files drill prune; do
    case_of "fails_$step"
    echo "$step" >"$FAKE/fails"
    run backup && fail "失敗を伝えない"
    [ "$code" = 1 ] || fail "終わり方が $code"
    sent 1
    grep -q "Title: Deck: バックアップに失敗しました" "$FAKE/sent" || fail "題が違う"
    grep -q "最後に成功したのは $good" "$FAKE/sent" || fail "最後に成功した時刻がない"
    run status || fail "status が落ちた"
    has "バックアップ: $(last at) に失敗（$(last detail)）。最後に成功したのは $good"
    [ -n "$(last detail)" ] && [ "$(last at)" != "$good" ] || fail "結果を残していない"
    [ -z "$(ls -A "$DECK_HOME/backups/.staging")" ] || fail "一時の置き場所に残った"
done
[ ! -f "$FAKE/pruned" ] || fail "失敗したのに片付けた"

# 写し始める前に断ったときも（わけをそのまま出す）。
case_of no_store
mv "$DECK_HOME/data/deck.sqlite3" "$DECK_HOME/data/away"
run backup && fail "失敗を伝えない"
sent 1
grep -q "保存先がない" "$FAKE/sent" || fail "わけがない"
mv "$DECK_HOME/data/away" "$DECK_HOME/data/deck.sqlite3"

# 知らせを送れなくても、結果は残る。
case_of cannot_tell
run backup || fail "失敗した"
good="$(last ok_at)"
echo drill >"$FAKE/fails"
touch "$FAKE/no-ntfy"
run backup && fail "失敗を伝えない"
[ "$code" = 1 ] || fail "終わり方が $code"
[ "$(last result)" = failed ] || fail "結果を残していない"

# 写しが壊れていたら、監査の知らせだけにする（同じことを2回送らない）。成功とは書かない。
for step in "" drill; do
    case_of "broken_$step"
    touch "$FAKE/broken"
    echo "$step" >"$FAKE/fails"
    run backup || true
    sent 1
    grep -q "保存先の写しが壊れています" "$FAKE/sent" || fail "題が違う"
    [ "$(last result)" = failed ] || fail "成功と書いた"
    [ "$(last ok_at)" = "$good" ] || fail "最後に成功した時刻が違う"
done

# 途中で止められたとき（PC を切るときなど）も、成功とは書かない。
# 終わりの処理の途中で止められても、記録と知らせを終える（メモリ不足のときの systemd の止め方）。
case_of stopped
run backup || fail "失敗した"
good="$(last ok_at)"
cat >"$FAKE/bin/slow" <<'SH2'
#!/usr/bin/env bash
touch "$FAKE/slow-began"
sleep 2
exit 0
SH2
chmod +x "$FAKE/bin/slow"
cp "$DECK_HOME/releases/v1/bin/deck-store-admin" "$work/admin"
sed 's|^case "\$1" in$|if [ "$1" = drill ]; then exec "$FAKE/bin/slow"; fi\n&|' "$work/admin" >"$DECK_HOME/releases/v1/bin/deck-store-admin"
"$deckctl" backup >/dev/null 2>&1 &
pid=$!
for _ in $(seq 100); do [ ! -f "$FAKE/slow-began" ] || break; sleep 0.1; done
kill "$pid"
wait "$pid" && fail "止めたのに 0 で終わった"
sent 1
[ "$(last result)" = failed ] || fail "成功と書いた"
[ "$(last ok_at)" = "$good" ] || fail "最後に成功した時刻が違う"
cp "$work/admin" "$DECK_HOME/releases/v1/bin/deck-store-admin"

case_of stopped_while_telling
run backup || fail "失敗した"
echo drill >"$FAKE/fails"
cp "$FAKE/bin/curl" "$work/curl"
# 知らせている間に、deckctl を止める。
sed 's|^printf|kill "$PPID"; sleep 0.3\n&|' "$work/curl" >"$FAKE/bin/curl"
run backup && fail "失敗を伝えない"
[ "$code" = 1 ] || fail "終わり方が $code"
sent 1
[ "$(last result)" = failed ] || fail "結果を残していない"
cp "$work/curl" "$FAKE/bin/curl"

# 直れば、成功に戻る。壊れた記録は、ない扱いにする。
case_of works_again
echo '{' >"$DECK_HOME/backups/last.json"
run status || fail "status が落ちた"
has "バックアップ: まだ記録がない"
run backup || fail "失敗した"
sent 0
run status || fail "status が落ちた"
has "に成功"
hasnt "失敗"

echo "通った"
