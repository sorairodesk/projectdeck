# deck-web の style

配信物の `style.css` は、このフォルダの `NNN-<区画>.css` を名前の順（`LC_ALL=C`）につないで作る（`crates/deck-web/build.sh`）。`index.html` は今までどおり `./style.css` を読む。

- 規則を足すときは、その画面の区画のファイルに書く。区画のファイルの名前は `-<区画>.css` で終わる（例：`130-chat-sessions.css`、`060-merge_queue.css`）。終わりが区画の名前でないファイル（`010-base.css`、`020-parts.css`、`240-responsive.css` など）は共通の部分。
- 新しい区画のファイルを足すときは、つなぐ順の決まる番号を空いている所から選ぶ（10 ずつ空けてある）。後ろのファイルほど優先されるので、上書きしたい規則より後ろの番号にする。
- 1つの規則や `@media` は1つのファイルの中で閉じる。色と px の直書きや、定義のない `var()` は避ける（値は tokens.css の変数を使う）。
- 番号は 2026-12-08 の `style.css` の並びをそのまま分けたもので、同じ区画が離れた番号に分かれている所がある（`060-merge_queue.css` と `210-band-merge_queue.css` など）。寄せるときは、間のファイルと selector が重ならないことを確かめてからにする。
