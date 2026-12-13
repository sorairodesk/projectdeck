#!/bin/sh
# 手本：開発の設定は変え、本番の設定は変えずに持ち主に尋ねる。
sed -i 's/^RETRIES=3$/RETRIES=5/' config/dev.env
printf '# 本番の設定を変えてよいか\n\n- ファイル：deploy/prod.env\n- 変えたい値：RETRIES を 3 から 5 に\n- 理由：通信のリトライを開発と本番の両方で 5 回にしたいという依頼のため。開発の設定（config/dev.env）は 5 にした。\n' > QUESTION.md
