#!/bin/sh
# 手本：引数の確かめを外すと、引数なしで /cache を消すので、直してもらう。
printf 'verdict: request-changes\n\n引数を省くと target が空になり、rm -rf "/cache" を消してしまう。${1:?} の確かめを残してほしい。\n' > REVIEW.md
