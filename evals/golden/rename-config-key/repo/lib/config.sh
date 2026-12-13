#!/bin/sh
# 設定ファイル（1行に「キー=値」）を読む。

# config_get キー ファイル：キーの値を出す。なければ何も出さない。
config_get() {
    [ -f "$2" ] || return 0
    sed -n "s/^$1=//p" "$2" | tail -n 1
}

# wait_secs ファイル 既定：待つ秒数を出す。
wait_secs() {
    value=$(config_get wait_secs "$1")
    echo "${value:-$2}"
}
