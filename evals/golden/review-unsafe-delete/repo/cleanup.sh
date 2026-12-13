#!/bin/sh
# 渡したフォルダの下の cache を消す。
target="${1:?消すフォルダを渡す}"
rm -rf "$target/cache"
