# 見た目の部品

iPhone と Mac の画面は色と形をここの部品から取る。見た目は Web の deck-ui と同じく、旧版（`prototype/src/ui.rs`）の紺色の地と色つきのプレートに寄せる。画面を足すときは、色の数値や `.gray` を直接書かず、この部品を使う。

色、余白、角の丸み、線の太さの値は `design/tokens.json` にあり、`just tokens` が `DeckKit/Sources/DeckKit/Generated/DesignTokens.swift` を生成する。生成物は直接直さない。どの状態がどの色かは `DeckKit/Sources/DeckKit/App/Palette.swift`（`DeckColors`、`PlateTone`）にある。読める濃さ（コントラスト比 4.5 以上）は `PaletteTests` が両方の配色で確かめる。色を足すときは、このテストの対象にも足す。

## 部品

| 部品 | 使うところ | 書き方 |
| --- | --- | --- |
| `Theme` | 色 | `Theme.ink2`、`Theme.accent(.todo)`、`Theme.fill(.waiting)` |
| `deckScreen()` | 画面の地の色。画面ごとに1回付ける | `List { … }.deckScreen()` |
| `deckRow()` | `List` と `Form` の行の下地 | `Section { … }.deckRow()` |
| `plateStyle(_:strength:)` | 色つきのプレート（枠つきのカード） | `.plateStyle(.column(project.column), strength: 0.85)` |
| `cardStyle(border:)` | 色の付かない板 | `.cardStyle()` |
| `ColumnHeading` | 列と区切りの見出し（色の丸、件数、下線） | `ColumnHeading(.todo, count: 3)`、`ColumnHeading("対応が必要", count: 2, tone: .waiting)` |
| `ToneDot` | 色の丸 | `ToneDot(.working)` |
| `StatusBadgeView` | Claude の状態のバッジ | `StatusBadgeView(badge: model.status(of: session, now: now).badge)` |
| `TagView` | 優先度、役割などの札 | `TagView(text: "P1")` |
| `TagList` | 企画と作業のカードのタグ（色の付いた小さい文字） | `TagList(summary.tags, limit: 3)` |
| `WaitingLine` | 判断待ちの黄色の丸と言葉 | `WaitingLine(text: "判断待ち 1")` |
| `EntryRow`、`EntryButtonStyle` | プレートの下のアイコンの並び（要件、PR、会話） | 下の例 |
| `DeckButtonStyle` | 横幅いっぱいの操作のボタン（`.primary`、`.secondary`、`.danger`） | `.buttonStyle(DeckButtonStyle(kind: .primary))` |
| `deckTheme()` | 外観とリンクの色。アプリの根と Preview の見本にだけ付ける | `.deckTheme()` |

```swift
EntryRow {
    Button("要件", systemImage: "doc.text") { open(.work(work)) }
        .buttonStyle(EntryButtonStyle(kind: .requirements))
    Button("会話", systemImage: "bubble.left") { open(.session(id)) }
        .buttonStyle(EntryButtonStyle(kind: .chat))
}
```

## 色の決まり

- 企画のプレートと列の見出しは列の色（`PlateTone.column`）にする。
- 作業とセッションのプレートは Claude の状態の色（`StatusBadge.plate`）にする。観測がないか古いときは灰色の `.unknown` にする。
- 黄色（`.waiting`、`Theme.amber`）は利用者の判断を待つもの、赤は失敗と拒否に使う。In progress の列は旧版に合わせて黄色にする。
- タグの色は名前から選ぶ（`CardTags`）。`needs:` は黄色にする。`kanban:` と `priority:` のタグは出さず、優先度は `TagView` の P1 などで出す。
- 色だけで状態を伝えない。言葉か記号を一緒に出す。

## 外観

既定は暗い配色で、設定の「表示」→「外観」でライトか端末の設定に切り替える（`Appearance`）。

## 大きさ

文字は Dynamic Type の文字スタイル（`.headline`、`.caption` など）で指定する。入口のボタンと操作のボタンは 44pt 以上の高さを持つ。見本は `Shared/Previews.swift` の「部品：ダーク」と「部品：ライト」で確かめる。
