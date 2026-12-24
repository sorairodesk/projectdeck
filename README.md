# ProjectDeck

[![CI](https://github.com/sorairodesk/projectdeck/actions/workflows/ci.yml/badge.svg?branch=develop)](https://github.com/sorairodesk/projectdeck/actions/workflows/ci.yml)
[![Apple](https://github.com/sorairodesk/projectdeck/actions/workflows/apple.yml/badge.svg?branch=develop)](https://github.com/sorairodesk/projectdeck/actions/workflows/apple.yml)
![Rust](https://img.shields.io/badge/Rust-axum%20%C2%B7%20SQLite-b7410e?logo=rust)
![Web](https://img.shields.io/badge/Web-Leptos%20(WASM)-7a4fb5)
![Apple](https://img.shields.io/badge/iPhone%20%C2%B7%20Mac-SwiftUI-f05138?logo=swift&logoColor=white)

**コーディングエージェントに任せた開発で、「今どれが動いていて、どれが自分の判断を待っているか」を1つの画面で見て、その場で答えるためのダッシュボードです。**

> **開発段階です。** 作者の環境で本番として毎日使いながら作っています。ライセンスは未設定（全権利留保）で、成熟した段階で付ける予定です。サポートはベストエフォートです。

![企画の看板。Todo・WIP・Review の列に作業のカードが並び、PR と CI の状態、優先度、エージェントの様子が出ている](docs/images/board-dark.png)

<p>
<img src="docs/images/mobile-dark.png" width="260" alt="スマホの幅の看板。列を切り替えるタブと、作業のカード、下のタブバー">
<img src="docs/images/reading-dark.png" width="520" alt="Issue と PR のタブ。企画ごとに作業が並び、行の右に列の名前が出ている">
</p>

画面は、作りもののデータで動かした見本のサーバーのものです（撮り方は「[画面のスクリーンショット](#画面のスクリーンショット)」）。

## 何ができるか

- **企画で束ねる**：企画ごとに複数のリポジトリの Issue・PR・CI を集め、列（カンバン）で進み具合を見ます。GitHub Projects の看板とは同期し、採用（Idea から Todo）を決めるのは利用者だけです（[docs/github.md](docs/github.md)）。
- **エージェントを動かす**：Claude Code の作業セッションを Issue ごとに起こし、送る・止める・再開する・分岐することができます。企画ごとに、エージェントの道具立て（[docs/agent-config.md](docs/agent-config.md)）と進め方（[docs/harness.md](docs/harness.md)）を選べます。戻せる操作を許可待ちで止めずに進める設定（[docs/work-autonomy.md](docs/work-autonomy.md)）も企画ごとに入れられます。
- **判断待ちに答える**：権限の確認とエージェントからの質問は、期限・既定・リスクの段階つきの「判断待ち」になり、Web とスマホで答えます。直してから承認することもできます（[docs/attention.md](docs/attention.md)）。
- **統括 bot に任せる**：企画ごとの bot（dot）が状態を見回り、作業セッションを起こし、PR をマージキューに入れます。bot が指示として扱うものは決めてあります（[docs/security.md](docs/security.md#github-との境目と実装の許可)、[docs/bot-gateway.md](docs/bot-gateway.md)）。
- **CI の失敗を早く直す**：作業セッションが書いている PR の CI が落ちると、そのセッションにすぐ知らせて直させ、直しが回り続けるときは止めて利用者に聞きます。
- **止めずに入れ替える**：本番は新しい版を別のポートで立てて確かめてから入口を向け直し、だめならすぐ前の版へ戻します（[docs/release-switch.md](docs/release-switch.md)）。
- **記録を持ち出す**：Idea・判断待ちの答え・Track・レビューの採点を、GitHub の Issue・PR の番号つきで1つの JSON に書き出せます。Deck が止まっても判断の記録が残ります（[docs/export.md](docs/export.md)）。

## 現在地

- サービス・Web の画面・統括 bot・本番の版の切り替えは、作者の環境の本番で使っています。
- iPhone・Mac のアプリ（`apps/apple`）は、CI でビルドとテストまで確かめています。実機での確認はこれからです。
- egui の閲覧窓口（`deck-ui`）と画面の要素を選ぶ部品（`deck-pick`）は、テストと WASM のビルドまでで、実際の画面での確認はこれからです。
- 画面のスクリーンショットは、作りもののデータの見本のサーバーで CI が撮ったものです。本番のデータではありません。

crate ごとの詳しい範囲は、[docs/crates.md](docs/crates.md#確認済みの範囲) にあります。

## 仕組み

書き込みはサービス（`deck-service`）だけに寄せ、画面と bot は API を呼ぶだけにしています。エージェントのセッションはサービスが起こし、権限の確認や質問はサービスを通って判断待ちになります。

```mermaid
flowchart LR
  subgraph clients[画面と道具]
    web["Web<br/>deck-web（Leptos）"]
    apple["iPhone・Mac<br/>apps/apple（SwiftUI）"]
    cli[deck-cli]
    ext["ほかのエージェント<br/>（MCP の窓口）"]
  end
  entry["deck-entry<br/>決まったポートの入口"]
  service["deck-service<br/>HTTP API・書き込みはここだけ"]
  store[("deck-store<br/>SQLite")]
  sources["deck-sources<br/>GitHub・Slack・会話の記録"]
  agent["deck-agent<br/>セッションと統括 bot"]
  claude["Claude Code<br/>作業セッション・bot"]
  github[(GitHub)]

  web & apple & cli & ext --> entry --> service
  service --> store
  service --> sources --> github
  service --> agent --> claude
  claude -- "権限の確認・質問" --> service
```

crate ごとの役割と依存は [docs/crates.md](docs/crates.md) にあります。

## 始め方

1. 設定の雛形 [config.example.json](config.example.json) をコピーして `config.json` を作り、自分の環境に合わせて書き換えます。欄の説明は [docs/settings.md](docs/settings.md) です。
2. 危ない設定の組み合わせがないかを調べます。

   ```bash
   cargo run -p deck-service --bin deck-service -- --check config.json
   ```

3. Web の画面を作り（`crates/deck-web/build.sh <web_dir>/web`）、サービスを起動します。画面は `/web/` で開きます。

   ```bash
   cargo run -p deck-service --bin deck-service -- config.json
   ```

loopback の外で待ち受けるときは、API のトークンが要ります（[docs/security.md](docs/security.md)）。作りもののデータで画面を試すだけなら、見本のサーバー（`cargo run -p deck-service --example dev_server -- --sample`）が `127.0.0.1:18767` で待ち受けます。

## 道案内

- **使う：** [設定](docs/settings.md)、[判断待ち](docs/attention.md)（期限と失効、修正して承認、リスクの段階、答え方の集計）、[セキュリティと信頼の前提](docs/security.md)（API のトークン、Tailscale Serve、GitHub との境目と実装の許可）、[判断の記録の書き出し](docs/export.md)、[deck-cli のコマンド](docs/cli.md)
- **GitHub とエージェント：** [GitHub との分担](docs/github.md)、[bot の窓口](docs/bot-gateway.md)、[Deck の不具合の報告](docs/deck-reports.md)、[AI の構成](docs/agent-config.md)、[ハーネスの層](docs/harness.md)、[おやすみモード](docs/overnight-mode.md)、[作業の前の確かめと企画の原則](docs/before-work.md)、[決めた時刻に Track を作る予定](docs/schedules.md)
- **見る・比べる：** [見張りと記録](docs/observability.md)（MCP が文脈に入れる量の計測も）、[作業の終わりの報告](docs/worker-report.md)、[ハーネスの回帰の比べ](docs/evals.md)
- **本番と開発：** [版の切り替え](docs/release-switch.md)、[データの形の互換](docs/data-compat.md)、[作業の区画](docs/lanes.md)、[優先度の決まり](docs/priority.md)、[worktree ごとのポートとフック](docs/worktree-hooks.md)、[crate の役割と確認済みの範囲](docs/crates.md)

## 画面のスクリーンショット

上の画像は、見本のサーバーを作りもののデータで動かし（`cargo run -p deck-service --example dev_server -- --sample`）、画面の debug のビルドを Chrome で開いて撮ったものです。企画・リポジトリ（`example/…`）・Issue の番号はすべて作りものです。

撮り直すときは、GitHub Actions の「Screenshots」（`.github/workflows/screenshots.yml`）を手で回し、成果物の画像を `docs/images/` に入れ直します。撮る画面は `crates/deck-web/a11y-browser/shots.mjs` で決めています。

## 本番の版の切り替え

本番は、新しい版を別のポートで立てて確かめてから入口だけを向け直す形で、数秒のメンテナンスで入れ替え、だめならすぐ前の版へ戻します。手順は [docs/release-switch.md](docs/release-switch.md)、データの形を変えるときの決まりは [docs/data-compat.md](docs/data-compat.md) です。

## 開発の進め方

- ブランチは `main` / `develop` / 作業ブランチの3層です。作業ブランチは develop から切り、PR で develop へ入れます。develop で動作確認が取れたものを main へ上げます
- フォーマットは rustfmt（設定はリポジトリ直下の `rustfmt.toml`）で統一し、CI でチェックします
- CI（GitHub Actions）ではフォーマットチェック、ドキュメントのビルド確認、Clippy、テスト、依存の脆弱性チェック、カバレッジ計測（PR では省き、develop / main で回します）、deck-api の WASM ビルド確認と、deck-pick・deck-ui・deck-web の WASM 向けの試験込み Clippy（ビルド確認を含みます）、Swift の型の照合と iPhone・Mac のアプリのビルドが走ります。PR では、変えた所に関わるものだけを回します（[docs/github.md](docs/github.md)）。必須のチェックが通らないと develop / main へは入れません。develop 向けの PR は、必須のチェックが通ると自動で merge されます
- release のビルドは毎日1回、定期の CI で確かめます。Actions は commit の SHA に固定し、版の更新は Dependabot が PR で出します

```bash
cargo fmt --all
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```
