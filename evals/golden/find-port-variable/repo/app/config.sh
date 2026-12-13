#!/bin/sh
# 待ち受けの設定。環境変数がなければ既定の値を使う。
HOST="${APP_HOST:-127.0.0.1}"
PORT="${APP_LISTEN_PORT:-8080}"
LOG_LEVEL="${APP_LOG:-info}"
