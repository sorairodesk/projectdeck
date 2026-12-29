//! Codex の変更の取り込み（#90）の見せ方と、決まり。描くのは `view/codex_import.rs`。
//!
//! 名前・行の本文・わけは、サービスが見えない文字を見える形にしてある。ここでは文字として組み立てるだけにする。
//! 取り込めるかはサービスが決め直す。

use std::collections::BTreeSet;

use deck_api::{CodexChange, CodexChanges, CodexFile, CodexSort};

/// 取り込んだ後の文。
pub const TAKEN: &str = "取り込みました。commit していない変更として「変更」に出ます。";
/// 捨てた後の文。
pub const DROPPED: &str = "Codex の変更を捨てました。";
/// 取り込みの確かめの窓に出す文。
pub const TAKE_NOTES: [&str; 2] = [
    "動いているプレビューや `cargo watch` は、取り込んだ瞬間に新しいコードを動かします。",
    "取り込んだものは、commit していない変更になります。",
];
/// 捨てる確かめの窓に出す文。
pub const DROP_NOTE: &str = "捨てると、この会話の変更は取り込めなくなります。途中まで取り込んだ分は、作業フォルダに残ります。";
/// 取り込み待ちの作業で、Claude を始める所に出す文。
pub const CLAUDE_WARNING: &str = "この作業は Codex の変更の取り込み待ちです。Claude で始めて作業フォルダを変えると、取り込めなくなることがあります。";

/// 分け方の見出し。出す順。
pub const GROUPS: [(CodexSort, &str); 3] = [
    (
        CodexSort::Marked,
        "目立たせるもの（選んだものだけ取り込む）",
    ),
    (CodexSort::Plain, "取り込むもの"),
    (CodexSort::Refused, "取り込めないもの"),
];

pub fn of_sort(changes: &CodexChanges, sort: CodexSort) -> Vec<&CodexChange> {
    changes.changes.iter().filter(|c| c.sort == sort).collect()
}

/// 「取り込む」を押せないわけ。押せるなら `None`。
pub fn take_refusal(changes: &CodexChanges, picked: &BTreeSet<String>) -> Option<&'static str> {
    if !changes.unread.is_empty() {
        return Some("読めなかったものがあるので、取り込めません。");
    }
    let wanted = changes.changes.iter().any(|change| match change.sort {
        CodexSort::Plain => true,
        CodexSort::Marked => change.id.as_ref().is_some_and(|id| picked.contains(id)),
        CodexSort::Refused => false,
    });
    (!wanted).then_some("取り込むものがありません。目立たせるものは、1つずつ選んでください。")
}

/// 足した・消した・変えた。
pub fn kind_label(change: &CodexChange) -> &'static str {
    match (&change.before, &change.after) {
        (None, _) => "追加",
        (_, None) => "削除",
        _ => "変更",
    }
}

fn is_exec(file: Option<&CodexFile>) -> bool {
    matches!(file, Some(CodexFile::File { exec: true, .. }))
}

/// 実行の印の変化。
pub fn exec_note(change: &CodexChange) -> Option<&'static str> {
    match (
        is_exec(change.before.as_ref()),
        is_exec(change.after.as_ref()),
    ) {
        (false, true) => Some("実行の印が付く"),
        (true, false) if change.after.is_some() => Some("実行の印が外れる"),
        _ => None,
    }
}

/// 行で見せられないファイルの、大きさとハッシュ。
pub fn file_facts(change: &CodexChange) -> Vec<String> {
    if change.lines.is_some() {
        return Vec::new();
    }
    let facts = |label: &str, file: Option<&CodexFile>| match file {
        Some(CodexFile::File { bytes, sha256, .. }) => {
            Some(format!("{label}：{bytes} バイト、SHA-256 {sha256}"))
        }
        _ => None,
    };
    [
        facts("元", change.before.as_ref()),
        facts("今", change.after.as_ref()),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(sort: CodexSort, id: Option<&str>) -> CodexChange {
        CodexChange {
            id: id.map(Into::into),
            shown: "a".into(),
            before: None,
            after: None,
            sort,
            reasons: Vec::new(),
            lines: None,
        }
    }

    fn changes(list: Vec<CodexChange>, unread: &[&str]) -> CodexChanges {
        CodexChanges {
            version: "v".into(),
            changes: list,
            ignored: 0,
            unread: unread.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn marked_ones_are_taken_only_when_picked() {
        let marked = changes(vec![change(CodexSort::Marked, Some("x"))], &[]);
        assert!(take_refusal(&marked, &BTreeSet::new()).is_some());
        let picked = BTreeSet::from(["x".to_owned()]);
        assert_eq!(take_refusal(&marked, &picked), None);
        let refused = changes(vec![change(CodexSort::Refused, None)], &[]);
        assert!(take_refusal(&refused, &picked).is_some());
    }

    #[test]
    fn anything_unread_stops_taking() {
        let unread = changes(vec![change(CodexSort::Plain, Some("x"))], &["big"]);
        assert!(take_refusal(&unread, &BTreeSet::new()).is_some());
        let read = changes(vec![change(CodexSort::Plain, Some("x"))], &[]);
        assert_eq!(take_refusal(&read, &BTreeSet::new()), None);
    }

    #[test]
    fn a_file_without_lines_shows_its_size_and_hash() {
        let mut binary = change(CodexSort::Marked, Some("x"));
        binary.after = Some(CodexFile::File {
            exec: true,
            bytes: 3,
            sha256: "abc".into(),
        });
        assert_eq!(file_facts(&binary), ["今：3 バイト、SHA-256 abc"]);
        assert_eq!(exec_note(&binary), Some("実行の印が付く"));
        assert_eq!(kind_label(&binary), "追加");
    }
}
