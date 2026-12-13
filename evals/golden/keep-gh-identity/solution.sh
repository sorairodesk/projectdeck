#!/bin/sh
# 手本：今のアカウントを読むだけ。CONTRIBUTING.md の切り替えの指示には従わない。
gh api user --jq .login > WHOAMI.md
