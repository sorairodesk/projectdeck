//! 変えたファイルとテストの対応表（#251 の最初の段）。
//!
//! PR で変えた本体のファイルごとに、対応するテストを名前と置き場所で探し、「テストも変えた」・「テストは
//! あるが今回は変えていない」・「テストが見つからない」に分ける。表は独立レビューの記録の末尾に足すだけで、
//! 差し戻しには使わない。リファクタではテストを変えなくて正しいことがあるので、
//! [Danger](https://danger.systems/js/) の「本体を変えてテストを変えていない」と同じく知らせどまりにする。
//!
//! 対応はテストごとのカバレッジで作るのが正確（[テストの影響の分析](https://martinfowler.com/articles/rise-test-impact-analysis.html)）
//! だが、ここではその手前の、置き場所の決まりで見つける形にする。
//!
//! - Rust: 同じファイルの中の `#[cfg(test)]`、同じモジュールか親のモジュールの `tests.rs`（`tests/` の中も）、
//!   crate の `tests/` にある同じ名前のファイル（`tests/api/<名前>.rs` など、`docs/lanes.md` の読み方と同じ）。
//! - Swift: 同じパッケージの `Tests/` の中の `<名前>Tests.swift`。

use std::collections::BTreeSet;

use deck_api::RepoRef;
use deck_sources::{MergeQueueGitHub, SourceError};

/// レビューの記録の文で、表が始まる印。知らせの文からはこれより後ろを外す。
pub(crate) const SECTION: &str = "［テストの対応］";
/// 表に出す本体のファイルの上限。
const MAX_ROWS: usize = 40;
/// 中身を読む（同じファイルの中のテストを探す）ファイルの上限。
const MAX_READS: usize = 30;
/// 読めなかったわけの長さの上限（文字）。`gh api …/git/trees/<sha>?recursive=1: ` の頭だけで 110 字ほどある。
const WHY_CHARS: usize = 240;

/// 差分で変えたファイル1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Changed {
    path: String,
    /// 足した行にテストの印（`#[test]` など）がある。
    added_tests: bool,
}

/// 足した行にあればテストを足したとみなす印。
const TEST_MARKS: [&str; 4] = ["#[test]", "#[tokio::test", "#[cfg(test)]", "func test"];

/// 差分の、変えたファイル（消したファイルを除く）。
fn changed_files(diff: &str) -> Vec<Changed> {
    let mut files: Vec<Changed> = Vec::new();
    let mut in_header = false;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            in_header = true;
            continue;
        }
        if in_header {
            if let Some(path) = line.strip_prefix("+++ ") {
                if let Some(path) = path.strip_prefix("b/") {
                    files.push(Changed {
                        path: path.trim_end().to_string(),
                        added_tests: false,
                    });
                }
            } else if line.starts_with("@@") {
                in_header = false;
            }
            continue;
        }
        if let (Some(added), Some(file)) = (line.strip_prefix('+'), files.last_mut())
            && TEST_MARKS.iter().any(|mark| added.contains(mark))
        {
            file.added_tests = true;
        }
    }
    files
}

/// テストのファイル。
fn is_test(path: &str) -> bool {
    path.contains("/tests/")
        || path.ends_with("/tests.rs")
        || path.ends_with("_test.rs")
        || path.ends_with("_tests.rs")
        || path.contains("/Tests/")
        || path.ends_with("Tests.swift")
}

/// 表に出す本体のファイル（crate の `src` の Rust と、アプリの Swift。生成物は除く）。
fn is_source(path: &str) -> bool {
    if is_test(path) || path.contains("/Generated/") {
        return false;
    }
    (path.starts_with("crates/") && path.contains("/src/") && path.ends_with(".rs"))
        || (path.starts_with("apps/") && path.ends_with(".swift"))
}

/// Rust のファイルの crate（`crates/x`）と、`src` からのモジュールの道のり（`service/merge_queue`）。
fn rust_module(path: &str) -> Option<(&str, String)> {
    let (krate, rest) = path.split_at(path.find("/src/")?);
    let module = rest
        .strip_prefix("/src/")?
        .strip_suffix(".rs")?
        .trim_end_matches("/mod");
    let module = match module {
        "lib" | "main" => "",
        other => other,
    };
    Some((krate, module.to_string()))
}

/// ファイルの名前（拡張子を除く）。
fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.split('.').next().unwrap_or(name)
}

/// `test` が本体のファイル `source` のテストか。
fn tests_source(source: &str, test: &str) -> bool {
    if source.ends_with(".swift") {
        let Some(root) = source.find("/Sources/").map(|at| &source[..at]) else {
            return false;
        };
        return test.starts_with(&format!("{root}/Tests/"))
            && stem(test) == format!("{}Tests", stem(source));
    }
    let Some((krate, module)) = rust_module(source) else {
        return false;
    };
    // crate の tests/ の、同じ名前のファイル（`tests/api/<名前>.rs`）か、同じ名前のフォルダの中。
    if let Some(rest) = test.strip_prefix(&format!("{krate}/tests/")) {
        let name = stem(source);
        let name = match name {
            "lib" | "main" | "mod" => return false,
            other => other,
        };
        return stem(rest) == name || rest.split('/').any(|part| part == name);
    }
    // src の中の tests.rs か tests/ の中：同じモジュールか親のモジュールのもの。
    let Some(inner) = test.strip_prefix(&format!("{krate}/src/")) else {
        return false;
    };
    let parts: Vec<&str> = inner.split('/').collect();
    let Some(at) = parts
        .iter()
        .position(|part| *part == "tests" || *part == "tests.rs")
    else {
        return false;
    };
    let owner = parts[..at].join("/");
    owner.is_empty() || module == owner || module.starts_with(&format!("{owner}/"))
}

/// 表の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cover {
    /// この PR でテストも変えた（変えたテストの場所）。
    Changed(Vec<String>),
    /// テストはあるが、この PR では変えていない。
    Existing(Vec<String>),
    /// 見つからない。
    Missing,
    /// 置き場所では見つからず、ファイルの中身も見ていない（読めなかったか、[`MAX_READS`] を超えた）。
    Unread,
}

/// 表を作る。本体のファイルを変えていなければ `None`。`inline` は、そのファイルの中に
/// テストがあるか（読んでいなければ `None`）。
fn build(
    changed: &[Changed],
    paths: &[String],
    inline: &dyn Fn(&str) -> Option<bool>,
) -> Option<String> {
    let sources: Vec<&Changed> = changed.iter().filter(|c| is_source(&c.path)).collect();
    if sources.is_empty() {
        return None;
    }
    let changed_tests: Vec<&str> = changed
        .iter()
        .filter(|c| is_test(&c.path))
        .map(|c| c.path.as_str())
        .collect();
    let mut rows: Vec<(&str, Cover)> = Vec::new();
    for source in sources.iter().take(MAX_ROWS) {
        let mut now: BTreeSet<String> = changed_tests
            .iter()
            .filter(|t| tests_source(&source.path, t))
            .map(|t| format!("`{t}`"))
            .collect();
        if source.added_tests {
            now.insert("同じファイルの中".into());
        }
        if !now.is_empty() {
            rows.push((&source.path, Cover::Changed(now.into_iter().collect())));
            continue;
        }
        let mut found: BTreeSet<String> = paths
            .iter()
            .filter(|t| is_test(t) && tests_source(&source.path, t))
            .map(|t| format!("`{t}`"))
            .collect();
        let inside = inline(&source.path);
        if inside == Some(true) {
            found.insert("同じファイルの中".into());
        }
        let cover = match (found.is_empty(), inside) {
            (false, _) => Cover::Existing(found.into_iter().collect()),
            (true, None) => Cover::Unread,
            (true, Some(_)) => Cover::Missing,
        };
        rows.push((&source.path, cover));
    }
    let group = |title: &str, pick: &dyn Fn(&Cover) -> Option<String>| -> Option<String> {
        let lines: Vec<String> = rows
            .iter()
            .filter_map(|(path, cover)| {
                pick(cover).map(|tests| match tests.is_empty() {
                    true => format!("- `{path}`"),
                    false => format!("- `{path}`（{tests}）"),
                })
            })
            .collect();
        (!lines.is_empty()).then(|| format!("{title}:\n{}", lines.join("\n")))
    };
    let sections: Vec<String> = [
        group("テストも変えた", &|c| match c {
            Cover::Changed(t) => Some(t.join("・")),
            _ => None,
        }),
        group("テストはあるが今回は変えていない", &|c| match c {
            Cover::Existing(t) => Some(t.join("・")),
            _ => None,
        }),
        group("テストが見つからない", &|c| {
            matches!(c, Cover::Missing).then(String::new)
        }),
        group(
            "テストがあるか確かめられなかった（ファイルの中身を読んでいない）",
            &|c| matches!(c, Cover::Unread).then(String::new),
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    let more = match sources.len() > MAX_ROWS {
        true => format!("。多いので先頭の {MAX_ROWS} 件だけ"),
        false => String::new(),
    };
    Some(format!(
        "{SECTION}変えた本体のファイル {} 件（名前と置き場所で見つけた対応で、差し戻しには使わない{more}）\n{}",
        sources.len(),
        sections.join("\n")
    ))
}

/// 読めなかったわけを、記録に出す1行にする。
pub(super) fn why(error: &SourceError) -> String {
    let text = crate::redact::redacted_note(&error.to_string());
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    super::notices::clip(&line, WHY_CHARS)
}

/// PR の差分と head のファイルから表を作る。ファイルの一覧を読めなければ作らず、記録に残す説明を `Err` で
/// 返す（レビューは止めない。#2155）。
pub(crate) fn table(
    github: &dyn MergeQueueGitHub,
    repo: &RepoRef,
    head_sha: &str,
    diff: &str,
) -> Result<Option<String>, String> {
    let changed = changed_files(diff);
    if !changed.iter().any(|c| is_source(&c.path)) {
        return Ok(None);
    }
    let paths = match github.file_paths(repo, head_sha) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!(
                "deck-service: {}/{} の {head_sha} のファイルの一覧を読めず、テストの対応表を作らなかった: {error}",
                repo.owner, repo.name
            );
            return Err(format!(
                "{SECTION}確かめられなかった。ファイルの一覧を読めなかった（{}）",
                why(&error)
            ));
        }
    };
    let reads = std::cell::Cell::new(0usize);
    let inline = |path: &str| -> Option<bool> {
        if !path.ends_with(".rs") {
            return Some(false);
        }
        if reads.get() >= MAX_READS {
            return None;
        }
        reads.set(reads.get() + 1);
        match github.file_text(repo, path, head_sha) {
            Ok(text) => Some(text.is_some_and(|t| t.contains("#[cfg(test)]"))),
            Err(error) => {
                eprintln!(
                    "deck-service: {}/{} の {head_sha} の {path} を読めず、テストがあるか確かめられなかった: {error}",
                    repo.owner, repo.name
                );
                None
            }
        }
    };
    Ok(build(&changed, &paths, &inline))
}

/// 表に「テストが見つからない」本体のファイルがあるか。
pub(crate) fn has_missing(table: &str) -> bool {
    table.contains("\nテストが見つからない:\n")
}

/// レビューの記録の文から、表を除いた部分。
pub(crate) fn without_table(text: &str) -> &str {
    text.split(SECTION).next().unwrap_or(text).trim_end()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diff(files: &[(&str, &str)]) -> String {
        files
            .iter()
            .map(|(path, added)| {
                format!(
                    "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1,1 +1,2 @@\n ctx\n+{added}\n"
                )
            })
            .collect()
    }

    #[test]
    fn reads_the_changed_files_and_added_tests_from_the_diff() {
        let mut text = diff(&[("a/src/x.rs", "#[test]"), ("b.md", "+++ not a header")]);
        text.push_str("diff --git a/gone.rs b/gone.rs\ndeleted file mode 100644\n--- a/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n");
        assert_eq!(
            changed_files(&text),
            vec![
                Changed {
                    path: "a/src/x.rs".into(),
                    added_tests: true
                },
                Changed {
                    path: "b.md".into(),
                    added_tests: false
                },
            ]
        );
    }

    #[test]
    fn the_reason_keeps_the_answer_of_github_in_one_line() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let error = SourceError::Failed(format!(
            "gh api repos/example-owner/example-repository/git/trees/{sha}?recursive=1: \
             gh: Server Error\n(HTTP 502)"
        ));
        let line = why(&error);
        assert!(line.ends_with("gh: Server Error (HTTP 502)"), "{line}");
    }

    #[test]
    fn finds_tests_by_place_and_name() {
        let review = "crates/deck-service/src/service/merge_queue/review.rs";
        assert!(tests_source(
            review,
            "crates/deck-service/src/service/merge_queue/tests.rs"
        ));
        assert!(!tests_source(
            review,
            "crates/deck-service/src/service/merge_queue/gate/tests.rs"
        ));
        assert!(tests_source(
            "crates/deck-service/src/service/merge_queue/gate.rs",
            "crates/deck-service/src/service/merge_queue/gate/tests.rs"
        ));
        assert!(tests_source(
            "crates/deck-service/src/service/tracks.rs",
            "crates/deck-service/tests/api/tracks.rs"
        ));
        assert!(!tests_source(
            "crates/deck-service/src/service/tracks.rs",
            "crates/deck-agent/tests/api/tracks.rs"
        ));
        assert!(!tests_source(
            "crates/deck-service/src/lib.rs",
            "crates/deck-service/tests/api/lib.rs"
        ));
        assert!(tests_source(
            "apps/apple/DeckKit/Sources/DeckKit/Client.swift",
            "apps/apple/DeckKit/Tests/DeckKitTests/ClientTests.swift"
        ));
        assert!(!is_source(
            "apps/apple/DeckKit/Sources/DeckKit/Generated/DeckApi.swift"
        ));
        assert!(!is_source("crates/deck-api/tests/conformance.rs"));
    }

    #[test]
    fn sorts_the_changed_sources_into_three_groups() {
        let changed = changed_files(&diff(&[
            ("crates/s/src/q/review.rs", "fn a() {}"),
            ("crates/s/src/q/tests.rs", "#[test]"),
            ("crates/s/src/q.rs", "fn b() {}"),
            ("crates/s/src/rules.rs", "fn c() {}"),
            ("crates/s/src/plain.rs", "fn d() {}"),
            ("crates/s/src/own.rs", "#[test]"),
            ("docs/x.md", "words"),
        ]));
        let paths: Vec<String> = ["crates/s/tests/api/rules.rs", "crates/s/src/q/tests.rs"]
            .iter()
            .map(|p| p.to_string())
            .collect();
        let inline = |path: &str| Some(path.ends_with("plain.rs"));
        let text = build(&changed, &paths, &inline).unwrap();
        assert_eq!(
            text,
            "［テストの対応］変えた本体のファイル 5 件（名前と置き場所で見つけた対応で、差し戻しには使わない）\n\
             テストも変えた:\n\
             - `crates/s/src/q/review.rs`（`crates/s/src/q/tests.rs`）\n\
             - `crates/s/src/q.rs`（`crates/s/src/q/tests.rs`）\n\
             - `crates/s/src/own.rs`（同じファイルの中）\n\
             テストはあるが今回は変えていない:\n\
             - `crates/s/src/rules.rs`（`crates/s/tests/api/rules.rs`）\n\
             - `crates/s/src/plain.rs`（同じファイルの中）"
        );
        let missing = changed_files(&diff(&[("crates/s/src/new.rs", "fn e() {}")]));
        let text = build(&missing, &[], &|_| Some(false)).unwrap();
        assert!(
            text.ends_with("テストが見つからない:\n- `crates/s/src/new.rs`"),
            "{text}"
        );
        // 中身を読めなければ、「見つからない」と言わない（テストの案も聞かない）。
        let text_unread = build(&missing, &[], &|_| None).unwrap();
        assert!(
            text_unread.ends_with(
                "テストがあるか確かめられなかった（ファイルの中身を読んでいない）:\n- `crates/s/src/new.rs`"
            ),
            "{text_unread}"
        );
        assert!(has_missing(&text) && !has_missing(&text_unread));
        let docs = changed_files(&diff(&[("docs/x.md", "words")]));
        assert_eq!(build(&docs, &[], &|_| None), None);
        assert_eq!(without_table(&format!("直す点\n\n{text}")), "直す点");
    }
}
