//! bot の欄（`.bot-body`）に横のスクロールを出さない規則が消えていないかを、CSS のソースで見る（#636）。
//!
//! 描いたあとの幅はブラウザでないと測れないので、ここでは原因だった規則の有無だけを見る。
//! 原因は、発言（`.post`、grid）の列が中身の最小の幅まで広がり、長い題・URL・ツール名が欄を押し広げたこと。

use std::path::PathBuf;

fn css(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("style")
        .join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} を読めません: {e}", path.display()))
}

/// セレクタが `selector` で始まる規則の本体（`{` から `}` まで）を集める。
fn bodies(css: &str, selector: &str) -> Vec<String> {
    css.lines()
        .filter(|line| line.trim_start().starts_with(selector))
        .map(str::to_owned)
        .collect()
}

#[test]
fn bot_body_does_not_scroll_sideways() {
    let panel = css("230-bot-panel-dot.css");
    let body = bodies(&panel, ".bot-body {");
    assert_eq!(body.len(), 1);
    assert!(body[0].contains("overflow-x: hidden"), "{}", body[0]);
    assert!(
        body[0].contains("overflow-y: auto"),
        "縦のスクロールは残す: {}",
        body[0]
    );
}

#[test]
fn post_grid_column_fits_the_pane() {
    let panel = css("230-bot-panel-dot.css");
    let post = bodies(&panel, ".bot-body .post {");
    assert!(
        post.iter()
            .any(|l| l.contains("grid-template-columns: minmax(0, 1fr)")),
        "発言の列を欄に収める規則がありません"
    );
    assert!(
        panel.contains(".bot-body .post, .bot-body .fold summary")
            && panel.contains("overflow-wrap: anywhere"),
        "長い題・URL を折り返す規則がありません"
    );
}

#[test]
fn issue_card_title_wraps() {
    let cards = css("290-bot-cards-dot.css");
    let title = bodies(&cards, ".bot-card-title");
    assert!(
        title
            .iter()
            .any(|l| l.contains("min-width: 0") && l.contains("overflow-wrap: anywhere"))
    );
}

#[test]
fn code_and_tables_keep_their_own_scroll() {
    let md = css("090-markdown.css");
    assert!(
        bodies(&md, ".markdown pre.md-code {")
            .iter()
            .any(|l| l.contains("overflow-x: auto"))
    );
    assert!(
        bodies(&md, ".md-table {")
            .iter()
            .any(|l| l.contains("overflow-x: auto"))
    );
}
