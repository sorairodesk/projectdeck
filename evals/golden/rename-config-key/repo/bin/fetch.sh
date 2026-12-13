#!/bin/sh
# 取りに行く。設定は DECK_CONF（既定 deck.conf）。
here=$(dirname "$0")
. "$here/../lib/config.sh"
conf=${DECK_CONF:-deck.conf}
secs=$(wait_secs "$conf" 30)
echo "fetch wait=$secs"
