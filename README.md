# ProjectDeck

複数の企画・リポジトリ・コーディングエージェントのセッションを、1つの画面で束ねて回すための開発用ダッシュボードです。

> **開発段階です。** 既存の個人用実装からモジュール単位で移植している最中で、現在このリポジトリにあるのは骨格（Cargo workspace と CI）のみです。機能はまだ移植されていません。ライセンスは未設定（全権利留保）で、成熟した段階で付ける予定です。サポートはベストエフォートです。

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

- 現在は骨格のみで、各 crate は最小の `lib.rs` とテスト1件だけです
- 機能の移植はこれからモジュール単位で行い、移植した範囲をここに追記していきます

## 開発の進め方

- ブランチは `main` / `develop` / 作業ブランチの3層です。作業ブランチは develop から切り、PR で develop へ入れます。develop で動作確認が取れたものを main へ上げます
- フォーマットは rustfmt（設定はリポジトリ直下の `rustfmt.toml`）で統一し、CI でチェックします
- CI（GitHub Actions）ではフォーマットチェック、Clippy、テストが走り、すべて通らないと develop / main へは入れません

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
