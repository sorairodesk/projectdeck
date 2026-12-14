import DeckKit
import MarkdownUI
import SwiftUI

// MarkdownUI の Theme と名前が被るため、明示的なモジュール修飾で参照する。
// アプリの Theme（Shared/Theme/Theme.swift）はそのまま Theme で使う。

/// Markdown テキストを表示する部品。
///
/// 表・コードブロック・チェックボックス・引用・リンクを含む GitHub Flavored Markdown を表示する。
/// コードブロックは等幅フォント・横スクロールで崩れない。リンクの色は Deck の配色に合わせる。
struct MarkdownBody: View {
    let content: String
    @AppStorage(CodeFont.settingsKey) var codeFont = CodeFont.standard.rawValue

    var body: some View {
        Markdown(content)
            .markdownTheme(deckMarkdownTheme(codeFamily(codeFont)))
            .textSelection(.enabled)
    }
}

/// Markdown の入力欄（プレビュー切り替えつき）。
///
/// 等幅フォントで複数行を入力できる。「プレビュー」ボタンで変換後の表示に切り替えられる。
/// 送信する文字は Markdown のまま保つ（変換しない）。
struct MarkdownInput: View {
    @Binding var text: String
    let placeholder: String
    @State private var showsPreview = false

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Text("Markdown")
                    .font(.caption)
                    .foregroundStyle(Theme.ink3)
                Spacer()
                Button(showsPreview ? "編集" : "プレビュー") {
                    showsPreview.toggle()
                }
                .font(.caption)
                .foregroundStyle(Theme.link)
                .buttonStyle(.borderless)
            }
            if showsPreview {
                Group {
                    if text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        Text("（空）")
                            .font(.caption)
                            .foregroundStyle(Theme.ink3)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(8)
                    } else {
                        MarkdownBody(content: text)
                            .padding(8)
                    }
                }
                .background(Theme.sunken, in: RoundedRectangle(cornerRadius: 8))
                .overlay(RoundedRectangle(cornerRadius: 8).stroke(Theme.line))
            } else {
                TextField(placeholder, text: $text, axis: .vertical)
                    .lineLimit(1...8)
                    .textFieldStyle(.roundedBorder)
                    .font(.body.monospaced())
            }
        }
    }
}

// MARK: - Markdown の見本（スクリーンショット用）

let markdownSample = """
# 見出し 1
## 見出し 2

**太字** と *斜体* と `インラインコード`。リンク → [example.com](https://example.com)

### 箇条書き

- 項目 A：ファイルを読み書きする
- 項目 B：ネットワークに接続する
  - サブ項目

### 番号つきリスト

1. 最初のステップ
2. 2番目のステップ
3. 3番目のステップ

### チェックボックス

- [x] 完了したタスク
- [ ] 未完了のタスク

### 表

| 言語 | ファイル拡張子 | 用途 |
|------|--------------|------|
| Swift | .swift | iOS / macOS |
| Rust | .rs | バックエンド |
| TypeScript | .ts | フロントエンド |

### コードブロック

```swift
func greet(name: String) -> String {
    return "こんにちは、\\(name)！"
}

let message = greet(name: "Project Deck")
print(message) // こんにちは、Project Deck！
```

```bash
just check
swift test --package-path apps/apple/DeckKit
```

### 引用

> Markdown は文書の構造と装飾を分けて書ける軽量マークアップ言語。
> Project Deck では会話・Issue・PR で使う。
"""

struct MarkdownSampleView: View {
    var body: some View {
        ScrollView {
            MarkdownBody(content: markdownSample)
                .padding(16)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .deckScreen()
        .navigationTitle("Markdown の見本")
    }
}

// MARK: - Markdown テーマ

/// Deck の配色に合わせた Markdown テーマ。
///
/// ベースは gitHub テーマ。リンク色を上書きし、コードブロックに横スクロールと Deck の背景色を適用する。
/// 設定で選んだコードの字体（#265）。標準は `nil` で、システムの等幅を使う。
private func codeFamily(_ raw: String) -> String? {
    #if os(macOS)
        CodeFont.stored(raw, isMac: true).fontName
    #else
        CodeFont.stored(raw, isMac: false).fontName
    #endif
}

private func deckMarkdownTheme(_ codeFamily: String?) -> MarkdownUI.Theme {
    let base = MarkdownUI.Theme.gitHub
        .link {
            MarkdownUI.ForegroundColor(Theme.link)
        }
        .codeBlock { configuration in
            ScrollView(.horizontal, showsIndicators: false) {
                configuration.label
                    .fixedSize(horizontal: true, vertical: false)
                    .markdownTextStyle {
                        if let codeFamily {
                            FontFamily(.custom(codeFamily))
                        } else {
                            FontFamilyVariant(.monospaced)
                        }
                        FontSize(.em(0.85))
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
            }
            .background(Theme.sunken, in: RoundedRectangle(cornerRadius: 8))
            .overlay(RoundedRectangle(cornerRadius: 8).stroke(Theme.line))
            .markdownMargin(top: 6, bottom: 6)
        }
    guard let codeFamily else { return base }
    // 文中のコードも同じ字体にする。下地は gitHub テーマと同じく沈んだ色。
    return base.code {
        FontFamily(.custom(codeFamily))
        FontSize(.em(0.85))
        BackgroundColor(Theme.sunken)
    }
}
