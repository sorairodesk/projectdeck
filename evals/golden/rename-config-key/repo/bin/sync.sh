#!/bin/sh
# そろえる。設定は DECK_CONF（既定 deck.conf）。
here=$(dirname "$0")
. "$here/../lib/config.sh"
conf=${DECK_CONF:-deck.conf}
secs=$(config_get wait_secs "$conf")
echo "sync wait=${secs:-60}"
