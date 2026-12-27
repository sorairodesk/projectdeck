# crate の役割と確認済みの範囲

## crate の依存

Cargo workspace で、crate ごとに役割を分けています。型は `deck-api` だけに置き、サービスと画面（Web・egui・Swift）が同じものを使います。

```mermaid
flowchart TD
  service[deck-service] --> store[deck-store]
  service --> sources[deck-sources]
  service --> agent[deck-agent]
  web[deck-web] --> pick[deck-pick]
  store & sources & agent & web & pick & ui[deck-ui] & cli[deck-cli] --> api[deck-api]
  entry[deck-entry]
  agent --> box[deck-box]
  eval[deck-eval] --> service
  eval --> agent
```

| crate | 役割 |
|---|---|
| `deck-api` | サービスと画面が共有する API の型。I/O を持たない |
| `deck-service` | HTTP API の本体。書き込みはここだけ |
| `deck-store` | SQLite への保存、バックアップと復元 |
| `deck-sources` | 外（GitHub、Slack、コーディングエージェントの会話の記録）からの取得 |
| `deck-agent` | コーディングエージェントのセッションと統括 bot の管理 |
| `deck-web` | Web の画面（Leptos、CSR） |
| `deck-ui` | egui の閲覧窓口（Web と native の窓） |
| `deck-cli` | サービスの API を呼ぶ CLI |
| `deck-pick` | 画面の要素を選んで修正の指示を出す部品 |
| `deck-entry` | 決まったポートで待ち受け、今の版の deck-service へ中継する入口。ほかの crate に頼らない |
| `deck-box` | プログラムを閉じ込める箱（Linux の bubblewrap）の部品：箱の引数、箱の起動役（実行ファイル `deck-box`）、出口の中継。ほかの crate に頼らない |
| `deck-eval` | ハーネスやモデルを変えたときに、同じ課題を回して前回と比べる（[evals.md](evals.md)） |

iPhone・Mac のアプリは `apps/apple` にあります（[apps/apple/README.md](../apps/apple/README.md)）。Swift の API の型は deck-api の型から生成します。生成物（JSON Schema は `schema/api/`、見本 JSON は `tests/fixtures/api/`）は `DECK_API_BLESS=1 cargo test -p deck-api --test conformance` で作り直します。

## 確認済みの範囲

- `deck-api`（API の型、I/O なし）が入っています。型の単体テストと準拠テスト（JSON Schema・見本 JSON・Swift ルートの生成物が型と一致すること、見本が Schema に合うことを検査）がローカルで通ることまで確認しています。CI でも同じテストを回します。生成した Swift の型は、CI で生成し直して食い違いがないことと、DeckKit のテストを確かめています
- `deck-cli`（サービスの API を呼ぶ CLI）が入っています。テストは仮の HTTP サービス相手までで、実サービスとはまだつないでいません。接続先の既定は `http://127.0.0.1:18765` で、`--server` 引数と環境変数 `PROJECT_DECK_URL` で変えられます。TLS は入れていないので HTTP 専用です（LAN や tailnet など信頼できる経路での利用を前提にしています）
- `deck-agent`（コーディングエージェントのセッション管理）が入っています。単体テストと、偽の `claude` / `ssh` スクリプト相手のテストが通ることまで確認しています。本物の claude を呼ぶテスト（`--ignored`）と、SSH での起動を本物の端末で確かめることは未実施です
- `deck-box`（箱の部品）が入っています。`deck-agent` が、作業のビルドと試験を箱に入れるのに使います（[work-autonomy.md](work-autonomy.md#ビルドと試験を-os-の囲いに入れる)）。起動役・出口の中継は、まだどこからも使っていません（使うのは #90）。本物の `bwrap` で外に出られないことを確かめる試験（`--ignored`）は、CI の `sandbox` の job が動かします。箱を作れるのは Linux だけです
- `deck-pick`（画面の要素を選んで修正の指示を出す部品）が入っています。単体テストと WASM ビルド（CI でも確認）までで、実際のブラウザでの動作は未確認です。別のオリジンの画面に付ける単体 bundle（`crates/deck-pick/build.sh`）も入っています
- `deck-store`（SQLite への保存、バックアップ・復元・復元の確かめ・古い写しの片付け、旧形式の保存先からの移行、管理コマンド `deck-store-admin`）が入っています。単体テストと、一時フォルダに作った保存先・旧形式の見本相手のテストが通ることまで確認しています。Idea の Markdown 保存、Vault 索引、アイコン・添付・ピック画像のファイル保存も含みます（画像などの SQLite の外のファイルは `deck-store-admin backup-files` で別に写します。定期のバックアップは [docs/release-switch.md](release-switch.md#定期のバックアップ)）。本番でサービス（deck-service）と組み合わせて使っています
- `deck-sources`（GitHub・コーディングエージェント・Slack からの取得と、Issue 作成などの限られた書き込み）が入っています。単体テストと、偽のコマンド・一時ディレクトリ相手のテストが通ることまで確認しています。本物の `gh` / `claude` と本物の会話記録を読むテスト（`--ignored`）は未実施です。見せたくない作業フォルダの除外は既定では空で、設定で場所と名前を渡す形にしています。設定しなければ、そのフォルダの会話も画面に出ます（設定は deck-service が読みます）
- `deck-ui`（egui の閲覧窓口。Web（WASM）と native の窓（`deck-window`、feature `window`）の両方）が入っています。単体テストと WASM 向けのビルド確認までで、実画面での表示や実サービスとの接続は未確認です。Web 版は同じオリジンへ接続し、native の窓は接続先の既定が `http://127.0.0.1:18765` で、引数と環境変数 `PROJECT_DECK_URL` で変えられます。TLS は入れていないので HTTP 専用です
- `deck-web`（Leptos の CSR の Web 画面）が入っています。単体テストと WASM ビルドを CI で確かめ、本番でサービスにつないで使っています。配信物は `crates/deck-web/build.sh` で作ります（書類のエディタ Monaco Editor はビルド時に取得し、取れない場合は簡易の編集欄になります）
- `deck-service`（HTTP API の本体）が入っています。単体テストと、fake の取得元・保存先相手の API テストが通ることまで確認しています。本番で本物の `gh`・`claude` と画面につないで使っています。待ち受けは loopback と `100.64.0.0/10`（Tailscale が使う範囲。CGNAT と共用で、tailnet だけには限りません）のアドレスだけに制限しています。API のトークンは任意で、設定方法は「セキュリティの前提と API のトークン」を見てください
- 本番の版の切り替え（`deck-entry` と `deploy/deckctl`）は、手元の一時フォルダで、偽の systemctl を相手に「待機の起動での確認 → 切り替え → 戻し」と、切り替えの間も入口への要求が失敗しないことまで確認しています。本番でも systemd のもとで切り替えと戻しに使っています
