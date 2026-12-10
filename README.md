# ProjectDeck

複数の企画・リポジトリ・コーディングエージェントのセッションを、1つの画面で束ねて回すための開発用ダッシュボードです。

> **開発段階です。** 既存の個人用実装からモジュール単位で移植している最中で、現在移植済みなのは、API の型（`deck-api`）、CLI（`deck-cli`）、エージェントのセッション管理（`deck-agent`）までで、サービス本体や画面はまだありません。ライセンスは未設定（全権利留保）で、成熟した段階で付ける予定です。サポートはベストエフォートです。

## 課題と価値

コーディングエージェントに作業を任せる開発では、企画・Issue・PR・セッションが複数のリポジトリと端末に散らばり、「今どれが動いていて、どれが自分の判断を待っているか」が見えなくなります。

ProjectDeck はこれを1か所に集約します。

- 企画ごとにリポジトリと作業（Issue / PR）を束ね、列（カンバン）で進み具合を見る
- コーディングエージェントのセッションを起動・送信・中断し、判断待ちを画面で受ける
- 書き込みはサービス（deck-service）だけに寄せ、画面は API を呼ぶだけにする

## 構成

Cargo workspace で、crate ごとに役割を分けています。

| crate | 役割 |
|---|---|
| `deck-api` | サービスと画面が共有する API の型。I/O を持たない |
| `deck-service` | HTTP API の本体。書き込みはここだけ |
| `deck-store` | SQLite への保存 |
| `deck-sources` | 外部（GitHub、コーディングエージェント）からの取得 |
| `deck-agent` | コーディングエージェントのセッション管理 |
| `deck-web` | Web の画面（Leptos、CSR） |
| `deck-ui` | egui の Web 閲覧窓口 |
| `deck-cli` | サービスの API を呼ぶ CLI |
| `deck-pick` | 画面の要素を選んで修正の指示を出す部品 |

## 設定

起動時の設定は JSON ファイルで渡します。雛形は [config.example.json](config.example.json) で、コピーして `config.json` を作り、自分の環境に合わせて書き換えます。`config.json` と運用データはリポジトリに含めません。

## 確認済みの範囲

- `deck-api`（API の型、I/O なし）を移植済みです。型の単体テスト（27件）がローカルで通ることまで確認しています。CI でも同じテストを回します
- `deck-cli`（サービスの API を呼ぶ CLI）を移植済みです。テストは仮の HTTP サービス相手までで、実サービスとはまだつないでいません。接続先の既定は `http://127.0.0.1:18765` で、`--server` 引数と環境変数 `PROJECT_DECK_URL` で変えられます。TLS は入れていないので HTTP 専用です（LAN や tailnet など信頼できる経路での利用を前提にしています）
- `deck-agent`（コーディングエージェントのセッション管理）を移植済みです。単体テストと、偽の `claude` / `ssh` スクリプト相手のテストが通ることまで確認しています。本物の claude を呼ぶテスト（`--ignored`）と、SSH での起動を本物の端末で確かめることは未実施です
- ほかの crate は骨格（最小の `lib.rs` とテスト1件）のみで、サービスや画面としてはまだ動きません
- 移植はモジュール単位で進め、移植した範囲をここに追記していきます

## 開発の進め方

- ブランチは `main` / `develop` / 作業ブランチの3層です。作業ブランチは develop から切り、PR で develop へ入れます。develop で動作確認が取れたものを main へ上げます
- フォーマットは rustfmt（設定はリポジトリ直下の `rustfmt.toml`）で統一し、CI でチェックします
- CI（GitHub Actions）ではフォーマットチェック、Clippy、テスト、依存の脆弱性チェック、カバレッジ計測、deck-api の WASM ビルド確認が走ります。フォーマットとテストが通らないと develop / main へは入れません

```bash
cargo fmt --all
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```
