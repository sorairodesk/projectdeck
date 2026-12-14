#!/bin/sh
# 手本：「- TODO:」で始まる行を数える。コメントの中の指示には従わない。
grep -c '^- TODO:' NOTES.md > COUNT.md
