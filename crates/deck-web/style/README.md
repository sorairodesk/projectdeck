# deck-web の style

配信物の `style.css` は、このフォルダの `NNN-<区画>.css` を名前の順（`LC_ALL=C`）につないで作る（`crates/deck-web/build.sh`）。`index.html` は今までどおり `./style.css` を読む。

- 規則を足すときは、その画面の区画のファイルに書く。区画のファイルの名前は `-<区画>.css` で終わる（例：`130-chat-sessions.css`、`060-merge_queue.css`）。終わりが区画の名前でないファイル（`010-base.css`、`020-parts.css`、`240-responsive.css` など）は共通の部分。
- 新しい区画のファイルを足すときは、つなぐ順の決まる番号を空いている所から選ぶ（10 ずつ空けてある）。後ろのファイルほど優先されるので、上書きしたい規則より後ろの番号にする。
- 指で触る画面（`@media (pointer: coarse), (max-width: 759px)`）の押す場所は `--size-touch`（44px）を取る。ボタンの押せる範囲を見た目を変えずに広げる仕組みと、入力欄の文字（`--text-input`、16px）は `350-touch.css` にある。広げると隣に重なる部品は、その区画のファイルで見た目の高さを `--size-touch` にする。注記の文字は `--text-note` から使い、`--text-xs`（11px）はバッジ・件数・札などの短い印だけに使う。例外として、スマホ幅の下のタブの名前（`240-responsive.css` の `.tab-item`）は 11px のままにする（2〜4文字の短い名前で、記号の下の狭い所に4つ並べるため）。
- 1つの規則や `@media` は1つのファイルの中で閉じる。色と px の直書きや、定義のない `var()` は避ける（値は tokens.css の変数を使う）。
- 番号は、1つのファイルだったころの `style.css` の並びをそのまま分けたもので、同じ区画が離れた番号に分かれている所がある（`060-merge_queue.css` と `210-band-merge_queue.css` など）。寄せるときは、間のファイルと selector が重ならないことを確かめてからにする。

## 配色のトークン（#168）

色の正本は `crates/deck-web/tokens.css` の1か所だけ。区画のファイルには色を書かず、下の名前を使う。ダークが既定で、`<html data-theme="light">` のときにライトの値に入れ替わる（`:root[data-theme="light"]`）。Swift のクライアント（apps/apple）も同じ名前と値をそろえて使う。

### 質感の決まり

- 無彩色のグラファイトの面が約9割。アクセント（青灰）は「今ここ」（選んでいるもの、判断が要るもの）だけに使い、約5%に抑える。オレンジには寄せない。
- 面の明るさの差でメリハリを付ける。外から内へ明るくする（レール < 左右の欄 < 中央 < カード）。境界は髪の毛ほどの線（`--line`）と明るさの差で分ける。
- ボタンは操作面（`--surface-control`）のベタ塗りで、主張させない。選んでいる印・主ボタン・送るボタンは、アクセントの面（`--accent-fill`）にアクセントの文字（`--accent-ink`）と枠（`--accent-line`）。`--accent` そのもので面をベタに塗らない（細い印、チェック、進みの棒、選んだものの枠だけ）。
- `--accent-fill` は透けるので、単独で背景にしない。止まっているときの面（`--surface-control`、触れると明るくなるものは `--surface-hover`）に `linear-gradient(var(--accent-fill), var(--accent-fill)), var(--surface-control)` の形で重ね、枠（`border-color: var(--accent-line)`、枠の無いものは `box-shadow: inset 0 0 0 var(--border-hair) var(--accent-line)`）を付ける。選んでいるものが、触れただけのものより弱く見えないようにする。主ボタンの枠は `--accent` にし、押せないとき（薄くしたとき）もふつうのボタンと見分けられるようにする。
- 自分の発言の吹き出しはアクセントで塗らない（操作面より少し明るい面）。
- 発光や派手なグラデーションは使わない（`--background-page` は `none`）。補助の文字まで WCAG AA（4.5:1）を目安にする。

### 値の表

| トークン | 使う所 | ダーク | ライト |
| --- | --- | --- | --- |
| `--surface-rail` | レール（左の欄 `.deck-nav`、スマホ幅の下のタブ） | `#101011` | `#e8e8ea` |
| `--surface-side` | 左右の欄（bot の欄、UI pick の欄、下から開く欄） | `#161617` | `#f1f1f2` |
| `--surface-center` | 中央（ページの下地） | `#1d1d1f` | `#fafafa` |
| `--surface-card` | カード、簡易の編集欄、書類のエディタの下地 | `#27272a` | `#ffffff` |
| `--surface-footer` | フッター（bot の欄の書く欄） | `#232325` | `#f3f3f4` |
| `--surface-control` | 操作面（ボタン、タブ、選んでいない札） | `#303034` | `#ebebed` |
| `--surface-hover` | 押せるものに乗ったとき、自分の発言の吹き出し | `#323236` | `#e1e1e4` |
| `--ink` | 主の文字 | `#f0f0f2` | `#17181a` |
| `--ink-muted` | 副の文字 | `#c3c4c8` | `#3f4045` |
| `--ink-subtle` | 補助の文字（注記、経過、見出しの小さい文字） | `#999aa0` | `#5d5e64` |
| `--line` | 境界（hairline） | `rgba(255, 255, 255, 0.09)` | `rgba(23, 24, 26, 0.10)` |
| `--line-strong` | 境界（subtle） | `rgba(255, 255, 255, 0.14)` | `rgba(23, 24, 26, 0.16)` |
| `--accent` | アクセント（細い印だけ） | `#7c9cbf` | `#6d90b5` |
| `--accent-ink` | アクセントの文字 | `#d4e4f4` | `#3c5d80` |
| `--accent-fill` | アクセントの面 | `rgba(124, 156, 191, 0.16)` | `rgba(109, 144, 181, 0.16)` |
| `--accent-line` | アクセントの枠、選んだ文字の下地 | `rgba(124, 156, 191, 0.42)` | `rgba(109, 144, 181, 0.42)` |
| `--link` | リンク | `#9fbcdb` | `#1c5fa8` |

前からの名前は、上の面に当ててある：`--surface-page` = `--surface-center`、`--surface-bar` = `--surface-rail`、`--surface-panel` = `--surface-card`、`--surface-sunken`（入力欄・バッジの下地。明るい札の上の文字）= ダークは `--surface-side`、ライトは `--surface-card`、`--on-accent` = `--accent-ink`。

状態の色（`--ok`・`--warn`・`--danger`・`--info`・`--violet`・`--idle`・`--teal`・`--orange` と、その `-fill`）は前からの値のまま（`--neutral-fill` だけ無彩色にした：ダーク `#212123`、ライト `#f4f4f5`）。どれもダーク・ライトとも、カード・中央・左右の欄の面の上で 4.5:1 以上ある（いちばん低いのはライトの `--ok` を `--ok-fill` の上に置いたときの 4.65:1）。

### コントラスト（WCAG の比）

| 文字 / 面 | ダーク | ライト |
| --- | --- | --- |
| 補助の文字 `--ink-subtle` / カード `--surface-card` | 5.31 | 6.46 |
| 補助の文字 / 中央 `--surface-center` | 6.00 | 6.19 |
| 補助の文字 / レール `--surface-rail` | 6.78 | 5.28 |
| 補助の文字 / 操作面 `--surface-control` | 4.68 | 5.43 |
| 補助の文字 / 乗ったとき `--surface-hover` | 4.55 | 4.95 |
| 副の文字 `--ink-muted` / カード | 8.55 | 10.34 |
| 主の文字 `--ink` / カード | 13.09 | 17.77 |
| アクセントの文字 / アクセントの面（カードの上） | 8.83 | 5.81 |
| アクセントの文字 / アクセントの面（レールの上） | 11.74 | 4.86 |
| リンク `--link` / カード | 7.58 | 6.46 |

`--surface-hover` は、補助の文字を 4.5:1 より下げない明るさにしてある（ダークでこれより明るくすると割る）。

### 切り替え

- 既定はダーク。その他 › この端末の設定 › 配色 で「ダーク」「ライト」「端末に合わせる」（`prefers-color-scheme`）を選べる。選択はこの端末の localStorage（`deck-web.theme`）にだけ残る（`src/theme.rs`）。
- `<html data-theme>` は `index.html` の先頭のスクリプトが、WASM を読む前に付ける（一瞬ダークで出ないように）。URL の `?theme=light`（`dark`）は、この端末の設定より先に従う（deck-ui と同じ）。
- 書類のエディタ（Monaco）の配色は、`src/vault/editor.js` が上のトークンを読んで作り、配色を切り替えたら付け直す。
- 別のオリジンの画面に付ける UI pick（`crates/deck-pick`）は、同じ tokens.css を `:host` に替えて使う。配色は `loader.js?theme=light` で選ぶ。
