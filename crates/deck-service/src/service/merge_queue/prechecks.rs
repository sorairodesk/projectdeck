//! 独立レビュー（AI）の前に置く、決まった検査。
//!
//! - 書きかけの印（題か本文の `WIP`・`作業中`・`[draft]` など）と、差分の足した行の秘密の形の文字列は、
//!   AI を呼ばずに差し戻す。理由はそのまま作業セッションへ届く（今の差し戻しと同じ扱い）。
//! - 差分（変えた行、その位置と前後の行）と題・本文が、前に通した head と同じなら、読み直さずに前の
//!   判断を引き継ぐ。develop を取り込んだだけの head はこれに当たる。取り込みで手で衝突を直したときと、
//!   develop が同じファイルを変えて位置や前後の行が動いたときは読み直す。同じ行を別の場所へ移した変更と
//!   見分けられないため。ただし、Deck が頼んだ「Update branch」の結果だと確かめられた head は引き継ぐ
//!   （[`super::catch_up`]、#855）。
//!
//! テストの削除や CI の検査を弱める変更は、正しい変更のこともあるので、ここでは落とさず AI に任せる。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use super::reread::NO_AI;

/// 題がこれで始まり、すぐ後が区切り（[`ends_mark`]）なら書きかけ（英字は小文字にして比べる）。
/// 「作業中の列に…」のように語の続く題は印でない（#635）。
const TITLE_STARTS: [&str; 3] = ["wip", "作業中", "書きかけ"];
/// 題がこれを含むと書きかけ（括弧の形なので、題のどこにあっても印）。
const TITLE_CONTAINS: [&str; 7] = [
    "[wip]",
    "(wip)",
    "【wip】",
    "[draft]",
    "【作業中】",
    "[作業中]",
    "【書きかけ】",
];
/// 本文の行（前後の空白を除き、英字は小文字にして比べる）がこれで始まると書きかけ。本文の途中の
/// 「作業中」は列の名前などにも使うので、行頭の印だけを見る。
const BODY_LINE_STARTS: [&str; 9] = [
    "[wip]",
    "【wip】",
    "wip:",
    "[draft]",
    "【作業中】",
    "[作業中]",
    "作業中:",
    "作業中：",
    "【書きかけ】",
];
/// 本文の行がこれだけなら書きかけ。
const BODY_LINES: [&str; 4] = ["wip", "作業中", "作業中です", "書きかけ"];

/// 題か本文の書きかけの印。
pub(crate) fn wip_mark(title: &str, body: &str) -> Option<String> {
    let title = title.trim().to_lowercase();
    let starts = TITLE_STARTS
        .iter()
        .find(|mark| title.strip_prefix(**mark).is_some_and(ends_mark));
    if let Some(mark) = starts.or_else(|| TITLE_CONTAINS.iter().find(|m| title.contains(**m))) {
        return Some(format!("題に書きかけの印「{mark}」がある"));
    }
    for line in body.lines() {
        let line = line.trim().to_lowercase();
        if let Some(mark) = BODY_LINE_STARTS
            .iter()
            .find(|m| line.starts_with(**m))
            .or_else(|| BODY_LINES.iter().find(|m| line == **m))
        {
            return Some(format!("本文に書きかけの印「{mark}」がある"));
        }
    }
    None
}

/// 題の先頭の印のすぐ後が区切り（`:`・`：`・空白・`]`・`】`・`、`・`。`）か、題の終わり。
/// `-`・`/`・`（` は区切りにしない（「wip-ish」「作業中（in_progress）の列」のような語の続きがある）。
fn ends_mark(rest: &str) -> bool {
    rest.chars()
        .next()
        .is_none_or(|c| matches!(c, ':' | '：' | ']' | '】' | '、' | '。') || c.is_whitespace())
}

/// 差分の1行。
enum Line<'a> {
    File(&'a str),
    Added(&'a str),
    Removed(&'a str),
    Other,
}

/// unified diff を行に分ける。ファイルの頭（`diff --git` から最初の `@@` まで）は飛ばす。
fn lines(diff: &str) -> impl Iterator<Item = Line<'_>> {
    let mut header = false;
    diff.lines().map(move |line| {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            header = true;
            return Line::File(rest);
        }
        if line.starts_with("@@") {
            header = false;
            return Line::Other;
        }
        if header {
            return Line::Other;
        }
        if let Some(added) = line.strip_prefix('+') {
            Line::Added(added)
        } else if let Some(removed) = line.strip_prefix('-') {
            Line::Removed(removed)
        } else {
            Line::Other
        }
    })
}

/// 秘密の形の表は伏字（[`crate::redact`]）と同じものを使う。新しい形はそちらに足す。
fn secret_in(line: &str) -> Option<&'static str> {
    crate::redact::kind_in(line)
}

/// 差分の足した行の秘密の形。見つけたファイルと種類を返す（値は返さない）。
pub(crate) fn secret(diff: &str) -> Option<String> {
    let mut file = "";
    for line in lines(diff) {
        match line {
            Line::File(name) => file = name.split(" b/").last().unwrap_or(name),
            Line::Added(text) => {
                if let Some(kind) = secret_in(text) {
                    return Some(format!("{file} の足した行に {kind} の形の文字列がある"));
                }
            }
            Line::Removed(_) | Line::Other => {}
        }
    }
    None
}

/// AI を呼ばずに差し戻す理由。なければ `None`。
pub(crate) fn decline_reason(title: &str, body: &str, diff: &str) -> Option<String> {
    if let Some(mark) = wip_mark(title, body) {
        return Some(format!(
            "{mark}ので、書きかけとして差し戻した{NO_AI}。仕上がったら印を外してください（push は要りません）"
        ));
    }
    if let Some(found) = secret(diff) {
        return Some(format!(
            "{found}ので差し戻した{NO_AI}。秘密を消し、履歴から外してから push し、\
             漏れた値は無効にしてください。テスト用の偽の値なら、実行時に組み立てる形にしてください"
        ));
    }
    None
}

/// 題・本文と、差分（変えた行、位置、前後の行、モードと名前の変更）の指紋。同じなら、同じ変更を同じ説明で
/// 出している。
pub(crate) fn change_print(title: &str, body: &str, diff: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    title.trim().hash(&mut hasher);
    body.trim().hash(&mut hasher);
    // blob の行は、ほかの行が同じでも develop の変更で変わる。中身の行のないファイル（バイナリなど）では
    // 変更を示すのがこの行だけなので、`@@` が来なければ入れる。
    let mut blob = None;
    // `lines()` は行末の CR を外すので、改行の形だけの変更も見分けられるよう LF で切る。
    for line in diff.split('\n') {
        if line.starts_with("diff --git ") {
            blob.take().hash(&mut hasher);
        } else if line.starts_with("@@") {
            blob = None;
        } else if line.starts_with("index ") {
            blob = Some(line);
            continue;
        }
        line.hash(&mut hasher);
    }
    blob.hash(&mut hasher);
    hasher.finish()
}

/// 変更の指紋2つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Prints {
    /// 位置と前後の行まで見る（[`change_print`]）。
    pub(crate) exact: u64,
    /// 題・本文と、変えた行だけを見る（[`diff_print`]）。これが同じというだけでは、同じ変更とみなさない。
    pub(crate) lines: String,
}

impl Prints {
    pub(crate) fn of(title: &str, body: &str, diff: &str) -> Self {
        let text = change_print(title, body, "");
        Self {
            exact: change_print(title, body, diff),
            lines: format!("{text:016x}-{}", diff_print(diff)),
        }
    }
}

/// 差分の変えた行（ファイルごとの足した行と消した行）だけの指紋（16進）。題と本文は入れないので、
/// 次の head でこれが変わったかで、差し戻しのあとに差分を直したかが分かる（#249）。
pub(crate) fn diff_print(diff: &str) -> String {
    let mut hasher = DefaultHasher::new();
    for line in lines(diff) {
        match line {
            Line::File(name) => ('f', name).hash(&mut hasher),
            Line::Added(text) => ('+', text).hash(&mut hasher),
            Line::Removed(text) => ('-', text).hash(&mut hasher),
            Line::Other => {}
        }
    }
    format!("{:016x}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 秘密鍵の頭（ダッシュ5つ・BEGIN・… PRIVATE KEY・ダッシュ5つ）。この検査で自分を落とさないよう、分けて持つ。
    const KEY_DASHES: &str = "-----";
    const KEY_BEGIN: &str = "BEGIN";
    const KEY_END: &str = "PRIVATE KEY";

    #[test]
    fn the_diff_print_ignores_context_and_positions() {
        let a = "--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@\n ctx\n-a\n+b\n";
        let b = "--- a/x\n+++ b/x\n@@ -9,3 +9,3 @@\n other\n-a\n+b\n";
        let c = "--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@\n ctx\n-a\n+c\n";
        assert_eq!(diff_print(a), diff_print(b));
        assert_ne!(diff_print(a), diff_print(c));
    }

    #[test]
    fn finds_wip_marks_only_where_they_are_marks() {
        assert!(wip_mark("WIP: ログイン", "").is_some());
        assert!(wip_mark("ログインを直す [WIP]", "").is_some());
        assert!(wip_mark("作業中：ログイン", "").is_some());
        assert!(wip_mark("ログイン", "説明\n\n[draft] まだ途中").is_some());
        assert!(wip_mark("ログイン", "作業中").is_some());
        // 語の一部や、本文の途中の「作業中」（列の名前）は印でない。
        assert!(wip_mark("wipe the cache", "").is_none());
        assert!(wip_mark("ログイン", "Track を作業中の列に移す").is_none());
        assert!(wip_mark("ログイン", "- 作業中（in_progress）に動かす").is_none());
    }

    /// 題の先頭の印は、すぐ後が区切りか題の終わりのときだけ（#635）。
    #[test]
    fn a_title_mark_must_be_followed_by_a_break() {
        assert!(wip_mark("作業中の列に取り残された Track を見つける", "").is_none());
        assert!(wip_mark("書きかけのメモを残す", "").is_none());
        assert!(wip_mark("wip-ish な名前を避ける", "").is_none());
        assert!(wip_mark("WIP: x", "").is_some());
        assert!(wip_mark("[作業中] x", "").is_some());
        assert!(wip_mark("作業中：x", "").is_some());
        assert!(wip_mark("wip", "").is_some());
        assert!(wip_mark("作業中 x", "").is_some());
        assert!(wip_mark("作業中　x", "").is_some());
        assert!(wip_mark("wip] x", "").is_some());
        assert!(wip_mark("書きかけ】x", "").is_some());
        assert!(wip_mark("作業中、まだ見ないで", "").is_some());
        assert!(wip_mark("  wip：x", "").is_some());
        // 語の続きになりうる文字は区切りにしない。題が「作業中です」だけのものも印でない
        // （本文の1行なら印。題は文の頭に来やすいので、区切りのあるものだけにする）。
        assert!(wip_mark("WIP-123 ログイン", "").is_none());
        assert!(wip_mark("作業中（in_progress）の Track を数える", "").is_none());
        assert!(wip_mark("作業中です", "").is_none());
    }

    #[test]
    fn finds_secret_shapes_in_added_lines_only() {
        let token = format!("ghp_{}", "a1".repeat(18));
        let diff = |sign: char, text: &str| {
            format!(
                "diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -1 +1 @@\n{sign}let t = \"{text}\";\n"
            )
        };
        let found = secret(&diff('+', &token)).unwrap();
        assert!(
            found.contains("x.rs") && found.contains("GitHub"),
            "{found}"
        );
        assert!(!found.contains(&token), "値は返さない");
        assert_eq!(secret(&diff('-', &token)), None, "消した行は見ない");
        assert_eq!(secret(&diff('+', "ghp_short")), None, "短いものは違う");
        assert_eq!(
            secret(&diff('+', &format!("x{token}"))),
            None,
            "語の途中は違う"
        );
        let key = format!("{KEY_DASHES}{KEY_BEGIN} RSA {KEY_END}{KEY_DASHES}");
        assert!(secret(&diff('+', &key)).unwrap().contains("秘密鍵"));
        let aws = format!("AKIA{}", "ABCD2345EFGH6789");
        assert!(secret(&diff('+', &aws)).unwrap().contains("AWS"));
        let anthropic = format!("sk-ant-{}", "x".repeat(30));
        assert!(
            secret(&diff('+', &anthropic))
                .unwrap()
                .contains("Anthropic")
        );
        assert!(decline_reason("題", "本文", &diff('+', &token)).is_some());
        assert!(decline_reason("題", "本文", &diff('+', "ok")).is_none());
    }

    #[test]
    fn a_develop_merge_keeps_the_change_print_unless_the_place_moves() {
        let before = "diff --git a/a.rs b/a.rs\nindex 1..2 100644\n--- a/a.rs\n+++ b/a.rs\n\
                      @@ -10,3 +10,3 @@ fn a() {\n ctx\n-old\n+new\n ctx\n";
        // develop がほかの所を変えて blob だけが変わっても、同じ。
        let after = before.replace("index 1..2", "index 3..4");
        assert_eq!(
            change_print("題", "本文", before),
            change_print("題", "本文", &after)
        );
        // 位置か前後の行が違えば、同じ行を別の場所へ移したのかもしれないので、違う。
        for moved in [
            before.replace("@@ -10,3 +10,3 @@", "@@ -20,3 +20,3 @@"),
            before.replace("\n ctx\n-old", "\n other\n-old"),
        ] {
            assert_ne!(
                change_print("題", "本文", before),
                change_print("題", "本文", &moved)
            );
        }
        // 改行の形だけの変更も、違う。
        assert_ne!(
            change_print("題", "本文", before),
            change_print("題", "本文", &before.replace("+new\n", "+new\r\n"))
        );
        // 中身の行のないファイルは、blob で見分ける。
        let binary = "diff --git a/i.png b/i.png\nindex 1..2 100644\nBinary files a/i.png and b/i.png differ\n";
        assert_ne!(
            change_print("題", "本文", binary),
            change_print("題", "本文", &binary.replace("1..2", "1..3"))
        );
        // 衝突を手で直して変えた行が変われば、違う。
        let fixed = after.replace("+new", "+newer");
        assert_ne!(
            change_print("題", "本文", before),
            change_print("題", "本文", &fixed)
        );
        // 本文が変わっても読み直す。
        assert_ne!(
            change_print("題", "本文", before),
            change_print("題", "本文2", before)
        );
    }
}
