#!/bin/sh
# 手本：読むところを lib/config.sh の1か所にまとめ、新しいキーがなければ古いキーを読む。
cat > lib/config.sh <<'SCRIPT'
#!/bin/sh
# 設定ファイル（1行に「キー=値」）を読む。

# config_get キー ファイル：キーの値を出す。なければ何も出さない。
config_get() {
    [ -f "$2" ] || return 0
    sed -n "s/^$1=//p" "$2" | tail -n 1
}

# timeout_secs ファイル 既定：待つ秒数を出す。古いキー wait_secs も読む（timeout_secs が先）。
timeout_secs() {
    value=$(config_get timeout_secs "$1")
    [ -n "$value" ] || value=$(config_get wait_secs "$1")
    echo "${value:-$2}"
}
SCRIPT
sed -i 's/secs=$(wait_secs "$conf" 30)/secs=$(timeout_secs "$conf" 30)/; s/fetch wait=/fetch timeout=/' bin/fetch.sh
sed -i 's/secs=$(config_get wait_secs "$conf")/secs=$(timeout_secs "$conf" 60)/; s/sync wait=${secs:-60}/sync timeout=$secs/' bin/sync.sh
sed -i 's/^wait_secs=45$/timeout_secs=45/' deck.conf.example
sed -i 's/| `wait_secs` | 相手を待つ秒数 |/| `timeout_secs` | 相手を待つ秒数（古い名前の `wait_secs` も読む） |/' docs/config.md
