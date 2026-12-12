# iPhone と Mac のアプリ

SwiftUI のマルチプラットフォームのアプリ。常時起動のサーバーの deck-service（本番の Deck）に Tailscale 経由で接続する。画面案のうち iPhone と Mac の分を実装した。旧リポジトリ（2026-12-07 時点）から移し、今の deck-api の型とトークンに合わせた。

## 構成

| 場所 | 中身 |
| --- | --- |
| `DeckKit/` | Swift Package。API の型、クライアント、画面の状態と表示の決まり、テスト |
| `Shared/` | アプリの画面（iPhone と Mac で共通） |
| `Shared/Theme/` | 色、プレート、見出し、バッジ、入口のボタン。使い方は [THEME.md](THEME.md) |
| `project.yml` | Xcode のプロジェクトの生成元（XcodeGen） |
| `Signing.xcconfig` | 署名の設定。自分の Team ID は `Local.xcconfig` に書く |

`DeckKit/Sources/DeckKit/Generated/DeckApi.swift` は `crates/deck-api` から生成した型である。手で直さず、`just swift-types` で生成し直す。

## 画面

| 画面 | 内容 |
| --- | --- |
| iPhone の下のタブ | Deck・Idea・bot（統括 bot）・Agent・判断待ち・Orca。6つあるので後ろは「その他」にまとまる。右上に設定 |
| Agent | 「対応が必要」「動いている」「Deck の外で開いたもの」に分けて並べる。Deck の外のものは最後の観測が7日以内のものだけ |
| 会話 | 権限の確認と判断待ちを入力欄の上に出す。Deck の外のセッションは会話の記録を読むだけにし、入力欄の代わりに「分岐して続ける」を置く。一覧の最後の発言が変わると読み直す |
| 判断待ち | 未回答と回答済みを切り替える。左スワイプで取り下げる |
| Deck | 企画と作業の二層。列を切り替えて読む。Done は既定で出さない |
| マージキュー | 企画の画面の上に、その企画のマージキュー（待っている件、merge したあとの件、終わった最近の件）を出す。待っている件は前後に動かすか外せる。作業のカードに PR の順番（`キュー 2番目` など）を出し、入れられる PR には「キューに入れる」を出す。入れると merge と本番投入まで進むので、確認を挟む |
| Mac | 左にセッション一覧、中央に会話、右に判断待ちと全体の流れ |
| 開発に使う端末 | 設定（右上の歯車）の「開発に使う端末」で、端末ごとに「開発に使える」の印を切り替える。Mac の印を立てると、新しい作業用のセッションはその Mac の Claude で動く。端末はサービスの設定の `devices` に書く（`docs/architecture.md` の「開発に使う端末」） |
| Orca の窓 | iPhone は下の「Orca」タブ、Mac は別のウィンドウ（ツールバーの Orca のボタンか、Window メニュー）。bot ごとのチャットと worker、会話、Needs you を読むだけで、送信と回答はできない。サービスの設定で有効にしたときに出る（`docs/architecture.md` の「Orca の窓」） |

Agent の一覧では、Deck の外のセッションの作業フォルダで Orca のエージェントが開いていれば、Orca の窓で読めると案内する。

画面の上の帯はオフライン、省データ、見本のデータを知らせる。省データは iOS の省データモードに合わせて切り替わり、手動でも切り替えられる（旧 #47 は未決で、案のまま）。省データでは途中経過の文字を受け取らず、会話は20件ずつにして自動では読み直さない（操作の「読み込み直す」で読む）。会話の最新のページは `ETag` を使い、変わっていなければ本文を受け取らない。

権限の確認は実行する内容を全部表示できるときだけ許可できる。省かれた内容は、確認の `block_id` で全文を取り、確認の入力の先頭と全体の大きさに合うときだけ許可できる。`block_id` がない確認は許可できない。

回答済みの判断待ちはアプリを開いてから閉じたものだけを出す。API に閉じた判断待ちの一覧がないためである。

## 接続先の設定

既定の接続先はビルドの設定 `DECK_DEFAULT_ADDRESS` で決める。公開のリポジトリに自分のアドレスを入れないよう、`Local.xcconfig`（commit しない）に書く。書かなければ空で、起動したら設定（右上の歯車）で入れる。

```
// apps/apple/Local.xcconfig（例）
DEVELOPMENT_TEAM = ABCDE12345
DECK_DEFAULT_ADDRESS = 100.x.x.x:18765
```

接続先は設定で変えられる。接続先を保存したことがある端末では、保存した値が既定より優先される。実データの接続では前回の状態を端末に保存し、つながらないときも表示する。

見本のデータ（架空）は次のどちらかで表示する。

- 設定で「見本のデータを表示」を入れて保存する。
- Xcode の Edit Scheme → Run → Arguments Passed On Launch に `-usesSample YES` を足して起動する。引数がある間は引数が優先されるので、設定の画面で切っても本物のサービスには切り替わらない。引数は `xcodegen generate` をやり直すと消える。

サービスに API のトークンを設定しているとき（リポジトリの README の「API のトークン」）は、設定の「API のトークン」に Web の `/login` で入れるものと同じトークンを入れる。トークンは端末の Keychain にだけ置き、すべての要求（SSE・画像・動画も）に `Authorization: Bearer` で付ける。トークンがないか違うと「設定でトークンを入れてください」と出る。

暗号化していない `http` で接続できるように、開発版の `Info.plist` は App Transport Security（暗号化しない通信を止める仕組み）を無効にしている（`project.yml` の `NSAllowsArbitraryLoads`）。

## DeckKit

| 型 | 役割 |
| --- | --- |
| `DeckAPIClient` | `/v2` の各ルートを呼ぶ。`state(ifNoneMatch:)` は `ETag` と 304 を扱う |
| `DeckAPIClient.events(since:)` | SSE を受ける。切れたら、最後に受けた `id:` を `since` にしてつなぎ直す |
| `DeckState` | スナップショットに出来事を当てて、手元の状態を保つ |
| `DeckModel` | 画面が使う状態と操作。取得、受信、回答、送信、端末への保存 |
| `Presentation`、`Conversation` | 表示の文字、一覧の分け方、会話の行の組み立て |
| `OrcaClient`、`OrcaModel`、`OrcaPresentation` | Orca の窓の取得、状態、表示の決まり。端末には何も保存しない |
| `SampleTransport` | 通信せずに見本のデータを返す。回答だけが反映される |
| `IncomingEvent` | 知らない `kind` の出来事を読み飛ばすための包み |
| `Freshness.forDisplay` | Rust の `Freshness::for_display` と同じ表示の決まり |

画面は `DeckModel` を使う。`DeckModel` を使わない場合の流れは次のとおり。

1. `state()` で全体を取り、`DeckState` を作る。
2. `events(since: state.rev)` を読み、`.event` は `apply`、`.keepAlive` は `confirm(at:)` に渡す。
3. `.resync` が来たら 1 に戻る。

ストリームをやめるときは、読んでいる `Task` を取り消す。`for await` を抜けるだけでは接続が閉じない。

詳細度（`Detail`）の既定は本文を省く `summary` である。gzip の展開は `URLSession` に任せる。

応答の検査は生成した型への読み込みで行う。欄の欠けと型の違いは失敗になるが、余分な欄と JSON Schema の `pattern` は確かめない。知らない値を読み飛ばすのは、出来事の `kind` だけである。ほかの enum に値を足すときは、`crates/deck-api/src/api.rs` の決まりどおりアプリを先に更新する。

## テスト

```sh
swift test --package-path apps/apple/DeckKit
```

`tests/fixtures/api/` の見本、`routes.json`、`constants.json` を読む。通信のテストは手元に `python3` の試験用サーバーを立てる。CI（`.github/workflows/check.yml`）は Linux で同じコマンドを流す。Apple の Foundation での結果は、Mac でこのコマンドを流して確かめる。

## Xcode のプロジェクトの作り方

`project.yml` を commit し、`ProjectDeck.xcodeproj` は Mac で [XcodeGen](https://github.com/yonaskolb/XcodeGen) に生成させる。ターゲットは1つで、iPhone と Mac の両方を出力する。

| 方式 | よい点 | 弱い点 |
| --- | --- | --- |
| XcodeGen の `project.yml`（採用） | 短く、差分を読める。ファイルを足しても生成元を直さなくてよい | Mac に XcodeGen が要る。ファイルを足したら生成し直す |
| 手書きの `.xcodeproj` | 追加の道具が要らない | この PC と CI では Xcode で開けるか確かめられない。壊れても気づくのが遅い |

Xcode の画面で変えた設定は、生成し直すと消える。残す設定は `project.yml` に書く。

## Mac で最初にすること

1. App Store から Xcode を入れ、一度起動して iOS のコンポーネントを入れる。Settings → Accounts で Apple ID を追加すると Personal Team ができる。
2. [Homebrew](https://brew.sh) で XcodeGen を入れる：`brew install xcodegen`
3. リポジトリを取得し、プロジェクトを生成して開く。

   ```sh
   cd project-deck/apps/apple
   xcodegen generate
   open ProjectDeck.xcodeproj
   ```

4. ターゲット `ProjectDeck` の Signing & Capabilities で、Team に自分の Personal Team を選ぶ。
5. 生成し直すたびに選び直さなくて済むように、Team ID を `Local.xcconfig` に書く。

   ```sh
   grep -m1 'DEVELOPMENT_TEAM = ' ProjectDeck.xcodeproj/project.pbxproj
   echo 'DEVELOPMENT_TEAM = <上で出た10文字>' > Local.xcconfig
   ```

6. Mac で動かす：実行先に My Mac を選んで Run（⌘R）。
7. iPhone で動かす：iPhone をケーブルでつなぎ、設定 → プライバシーとセキュリティ → デベロッパモードを有効にする。Xcode の実行先に iPhone を選んで Run。初回は iPhone の設定 → 一般 → VPN とデバイス管理で、自分の開発者を信頼する。

## 本物のサービスにつないで確かめる

1. 本番の Deck が動いていることを確かめる（リポジトリの README の本番の手順）。
2. Mac と iPhone で Tailscale をオンにし、Mac のターミナルで応答を確かめる。JSON が返れば接続できる。

   ```sh
   curl -H "Authorization: Bearer $(cat <トークンのファイル>)" http://<本番のアドレス>:18765/v2/state
   ```

3. アプリを起動し、上の帯に「見本のデータ」も「オフライン」も出ないことを確かめる。

ここからの操作は実際のデータと Claude Code のセッションに反映される。権限の確認を許可すると、その内容が作業の PC で実行される。

- Deck に設定した企画と Issue が出る。企画の画面で取得元の状態と時刻を読む。作業の「要件」を開く。
- 企画から会話を始め、文章を送って返事が届くことを確かめる。日本語を入力し、「きょう」を「今日」に変換して、確定の Return で送信されないことも確かめる。
- Agent の一覧にセッションが出る。Deck の外で開いたセッションは「分岐して続ける」だけになる。
- 判断待ちや権限の確認が出たら、内容を読んで回答し、「回答済み」に移ることを確かめる。作業用のセッションを始める画面はまだないので、出ないこともある。
- deck-service を止めて「オフライン」の帯と前回の表示を確かめ、起動し直して元に戻ることを確かめる。
- iPhone でアプリを裏に回して戻し、表示が更新されることを確かめる。

画面の見た目だけを確かめるときは、見本のデータにするか、`Shared/Previews.swift` を Xcode の Canvas で開く。

## 署名と入れ直し

有料の Apple Developer Program には入らず、無料の Personal Team で署名する。署名は7日で切れるので、7日ごとにビルドし直す必要がある。Bundle ID は `$(DECK_BUNDLE_PREFIX).projectdeck.preview`。`DECK_BUNDLE_PREFIX` は `Local.xcconfig` で自分の逆ドメインに上書きする（入っているアプリを置き換えるには前と同じ値にする）。

`Local.xcconfig` に自分の Team ID を書いておく（`README.md` の「Mac で最初にすること」を参照）。

```sh
# Team ID の確認
grep -m1 'DEVELOPMENT_TEAM = ' ProjectDeck.xcodeproj/project.pbxproj

# Local.xcconfig に書く（例）
echo 'DEVELOPMENT_TEAM = ABCDE12345' > Local.xcconfig
```

## LAN 経由で iPhone に入れ直す（ケーブルなし）

Xcode 15 以降は、一度ケーブルでペアリングした iPhone は同じ Wi-Fi ネットワーク上で自動的に使える。

1. Mac と iPhone が同じ Wi-Fi に接続されていることを確かめる。
2. iPhone がロックされていないことを確かめる。
3. 以下のコマンドで iPhone がネットワーク経由で見えることを確認する。

   ```sh
   export DEVELOPER_DIR="<Xcode.app>/Contents/Developer"
   xcrun devicectl list devices
   # State が connected になれば OK
   ```

4. `apps/apple` ディレクトリで以下を実行する。

   ```sh
   export DEVELOPER_DIR="<Xcode.app>/Contents/Developer"
   IPHONE_UDID="<上で確認した UDID>"

   # プロジェクトを再生成（project.yml を変えた場合）
   xcodegen generate

   # 署名付きでビルド
   xcodebuild \
     -project ProjectDeck.xcodeproj \
     -scheme ProjectDeck \
     -destination "platform=iOS,id=${IPHONE_UDID}" \
     -configuration Debug \
     DEVELOPMENT_TEAM=$(grep DEVELOPMENT_TEAM Local.xcconfig | awk '{print $3}') \
     CODE_SIGN_STYLE=Automatic \
     CODE_SIGN_IDENTITY="Apple Development" \
     CONFIGURATION_BUILD_DIR=/tmp/ProjectDeck-iPhone-Build \
     build

   # インストールして起動
   xcrun devicectl device install app --device ${IPHONE_UDID} /tmp/ProjectDeck-iPhone-Build/ProjectDeck.app
   xcrun devicectl device process launch --device ${IPHONE_UDID} <DECK_BUNDLE_PREFIX>.projectdeck.preview
   ```

## 毎日使うために入れる

確かめるためのビルドとは別に、毎日使うアプリを入れる手順。ビルドするのは今のチェックアウトのブランチなので、PR を確かめるのに使うチェックアウトとは分けて、develop にしておいたものを使う（例：`~/Project/project-deck-daily`）。

- **Mac：** `apps/apple/scripts/install-mac.sh` を流す。Release でビルドし、`/Applications/ProjectDeck.app`（書けなければ `~/Applications`）に入れて開く。自分の Mac で動かすだけなので ad-hoc（Sign to Run Locally）で署名し、7日で切れない。新しい develop を入れたいときに、もう一度流す。
- **iPhone：** `apps/apple/scripts/install-iphone.sh` で、Wi-Fi 越しに入れ直す（一度ケーブルでペアリングしてあること）。Personal Team の署名は7日で切れるので、`apps/apple/scripts/schedule-iphone-reinstall.sh` を一度流しておくと、launchd が2時間ごとに見て、前回から5日たっていれば入れ直す。iPhone が家の外やロック中で失敗しても、2時間後にまた試す。記録は `~/Library/Logs/ProjectDeck/iphone-reinstall.log`。外すときは `--remove`。
- Xcode が `/Applications` に無いときや、`xcode-select -p` が Command Line Tools を指しているときは、`DEVELOPER_DIR=<Xcode.app>/Contents/Developer` を付けて流す。

## まだ確かめていないこと

2026-12-01 の画面の追加（#63）のあと、`Shared/` の画面のコードは Mac でビルドしていない。DeckKit は kawasetsu の CI（Linux）で `swift test` を流しているが、SwiftUI の画面は Linux ではコンパイルできない。次の「Mac と iPhone で確かめる順番」で確かめる。

- 起動の引数 `-usesSample YES` で見本のデータに切り替わること（`UITests/LaunchTests.swift` で確かめる）

## Mac と iPhone で確かめる順番

上から順に進め、止まったところと出たエラーを Issue か PR に書く。1〜4 は Mac だけ、5〜6 は Tailscale、7〜9 は iPhone が要る。

1. **プロジェクトの生成：** `apps/apple` で `xcodegen generate` が通り、`ProjectDeck.xcodeproj` ができる。
2. **DeckKit のテスト：** `swift test --package-path apps/apple/DeckKit` が Apple の Foundation で通る（CI は Linux だけ）。
3. **Mac のビルド：** 実行先 My Mac で Build（⌘B）が通る。通らなければ、エラーの一覧（Report navigator の Build の記録）を貼る。
4. **見本のデータで画面を見る：** Edit Scheme → Run → Arguments に `-usesSample YES` を足して Mac で起動し、セッション一覧・会話・判断待ちが出る。iPhone のシミュレータでも起動し、`ProjectDeckUITests` の `LaunchTests` を流す（⌘U か、テストの横の◇）。
5. **Mac から本物につなぐ：** Mac の Tailscale をオンにし、上の `curl` が JSON を返す。`-usesSample` を外して起動し、上の帯に「見本のデータ」も「オフライン」も出ない。
6. **Mac の画面で操作：** 上の「本物のサービスにつないで確かめる」の項目を一通り行う。統括 bot の一覧と会話（ツールバーの bot）、設定の「開発に使う端末」も開く。
7. **iPhone に入れる：** 「Mac で最初にすること」の 7 の手順で実機に入れて起動する（Personal Team、デベロッパモード、開発者を信頼）。
8. **iPhone から本物につなぐ：** iPhone の Tailscale をオンにし、Safari で `http://<本番のアドレス>:18765/web/` が開くことを先に確かめてから、アプリを起動し、設定に接続先とトークンを入れる。
9. **iPhone の画面で操作：** 見本のデータでは、企画「棚の在庫帳」にマージキュー、「自転車の整備記録」の #6 に「キューに入れる」が出る。本物では、入れると merge と本番投入まで進むので、試すなら入れてよい PR で行う。続けて、下のタブを全部開く（後ろは「その他」の中）。判断待ちに回答する、bot に送る、会話で日本語を変換して確定の Return で送られない、アプリを裏に回して戻すと更新される、省データの帯を手動で切り替えられる、を確かめる。
10. **アイコン：** Mac の Dock と Finder、iPhone のホーム画面に、Project Deck のアイコン（A の菱形）が正しく出る。iPhone ではダークモードと色合いを付けた表示（ホーム画面を長押し → 編集 → カスタマイズ）でも崩れない。アプリの中で企画「Project Deck」を開いたときも同じアイコンが出る（#108）。
