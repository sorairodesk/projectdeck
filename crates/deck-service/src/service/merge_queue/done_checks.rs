//! 完了の条件（#146）。PR の作業の Issue に書いた「完了の条件」のコマンドの結果が、PR の本文にあるかを
//! AI を呼ばずに確かめる。
//!
//! - Issue の本文の見出し「完了の条件」（か `Done checks`）の下の箇条書きで、`` `コマンド` `` と期待する
//!   終わりのコード（`exit 0` の形、書かなければ 0）を1行に1つ書く。
//! - PR の本文には、同じコマンドを `` `コマンド` `` の形で書き、同じ行に結果（`exit 0` の形）を書く。
//! - Deck はコマンドを走らせない。本文に結果が書いてあるかと、期待と同じかだけを見る。実際に走らせて
//!   確かめるのは CI。本文に書いた結果がうそなら、CI と AI のレビューが止める。
//!
//! 一度に1つずつ試して直すより、終わったと言う前に決まった関門をすべて通す、という作り方にそろえた
//! （[Multivac](https://multivac-labs.com/blog/a-software-factory-that-closes-every-loop/)、
//! [aider の `--test-cmd`](https://aider.chat/docs/usage/lint-test.html)）。

use deck_api::RepoRef;
use deck_sources::MergeQueueGitHub;

use super::reread::NO_AI;

/// 1つの Issue から読む条件の数の上限。
const MAX_CHECKS: usize = 20;
/// コマンドの長さの上限（文字）。長いものは条件に数えない。
const MAX_COMMAND_CHARS: usize = 300;
/// 見出しがこれで始まると、完了の条件の節（英字は小文字にして比べる）。
const HEADINGS: [&str; 2] = ["完了の条件", "done checks"];
/// 終わりのコードの印（英字は小文字にして比べる）。長いものから探す。
const EXIT_MARKS: [&str; 3] = ["exit code", "終了コード", "exit"];

/// レビューの記録の文で、読めずに飛ばした確かめの印。
const UNREAD: &str = "［確かめられなかった］";

/// 完了の条件の1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DoneCheck {
    pub command: String,
    pub exit: i32,
}

/// 見出しの行なら、その文字（`#` を除いたもの）。
fn heading(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let level = line.chars().take_while(|c| *c == '#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = &line[level..];
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some(rest.trim().trim_end_matches('#').trim())
}

/// 箇条書きの行なら、印のあとの文字。
fn list_item(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let rest = ["- ", "* ", "+ "]
        .iter()
        .find_map(|mark| line.strip_prefix(mark))
        .or_else(|| {
            let digits = line.chars().take_while(char::is_ascii_digit).count();
            (digits > 0)
                .then(|| &line[digits..])
                .and_then(|rest| rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")))
        })?;
    let rest = rest.trim_start();
    Some(
        ["[ ] ", "[x] ", "[X] "]
            .iter()
            .find_map(|mark| rest.strip_prefix(mark))
            .unwrap_or(rest),
    )
}

/// 文の中の最初の `` `…` `` と、その後ろの文字。
fn code_span(text: &str) -> Option<(&str, &str)> {
    let start = text.find('`')? + 1;
    let len = text[start..].find('`')?;
    Some((&text[start..start + len], &text[start + len + 1..]))
}

/// 文の中の終わりのコード（`exit 0`・`exit: 1`・`exit code 2`・`終了コード 0` の形）。
pub(crate) fn exit_code_in(text: &str) -> Option<i32> {
    let lower = text.to_lowercase();
    for mark in EXIT_MARKS {
        let mut from = 0;
        while let Some(at) = lower[from..].find(mark) {
            let after = &lower[from + at + mark.len()..];
            let after = after.trim_start_matches([' ', ':', '：', '=', '(', '（']);
            let sign = usize::from(after.starts_with('-'));
            let digits = after[sign..]
                .chars()
                .take_while(char::is_ascii_digit)
                .count();
            if digits > 0
                && let Ok(code) = after[..sign + digits].parse()
            {
                return Some(code);
            }
            from += at + mark.len();
        }
    }
    None
}

/// Issue の本文の完了の条件。節がなければ空。
pub(crate) fn parse(body: &str) -> Vec<DoneCheck> {
    let mut checks = Vec::new();
    let mut inside = false;
    for line in body.lines() {
        if let Some(title) = heading(line) {
            let title = title.to_lowercase();
            inside = HEADINGS.iter().any(|h| title.starts_with(h));
            continue;
        }
        if !inside {
            continue;
        }
        let Some((command, rest)) = list_item(line).and_then(code_span) else {
            continue;
        };
        let command = command.trim();
        if command.is_empty() || command.chars().count() > MAX_COMMAND_CHARS {
            continue;
        }
        let check = DoneCheck {
            command: command.to_string(),
            exit: exit_code_in(rest).unwrap_or(0),
        };
        if !checks.contains(&check) {
            checks.push(check);
        }
        if checks.len() == MAX_CHECKS {
            break;
        }
    }
    checks
}

/// PR の本文に書いた、このコマンドの結果。書いていなければ `None`、書いた行がすべて期待と違えば
/// `Some(Some(その結果))`、コマンドだけで結果がなければ `Some(None)`。期待どおりなら `Ok`。
fn reported(check: &DoneCheck, body: &str) -> Result<(), Option<Option<i32>>> {
    let quoted = format!("`{}`", check.command);
    let mut found = None;
    for line in body.lines() {
        let Some(at) = line.find(&quoted) else {
            continue;
        };
        let rest = &line[at + quoted.len()..];
        match exit_code_in(rest) {
            Some(code) if code == check.exit => return Ok(()),
            Some(code) => found = Some(Some(code)),
            None => found = found.or(Some(None)),
        }
    }
    Err(found)
}

/// Issue ごとの完了の条件を、PR の本文と比べる。足りなければ差し戻しの理由。
pub(crate) fn decline_reason(checks: &[(u32, Vec<DoneCheck>)], body: &str) -> Option<String> {
    let mut lines = Vec::new();
    let mut issues = Vec::new();
    for (issue, list) in checks {
        for check in list {
            let Err(found) = reported(check, body) else {
                continue;
            };
            let what = match found {
                None => "本文に書いていない".to_string(),
                Some(None) => "本文に結果（exit の数）がない".to_string(),
                Some(Some(code)) => format!("本文の結果は exit {code}"),
            };
            lines.push(format!(
                "- `{}`（exit {} を期待。{what}）",
                check.command, check.exit
            ));
            if !issues.contains(issue) {
                issues.push(*issue);
            }
        }
    }
    if lines.is_empty() {
        return None;
    }
    let issues: Vec<String> = issues.iter().map(|n| format!("#{n}")).collect();
    Some(format!(
        "Issue {} の「完了の条件」のうち、PR の本文で確かめられないものがあるので差し戻した\
         {NO_AI}:\n{}\n各コマンドを手元で走らせ、本文に「`コマンド` → exit 0」の形で\
         1行ずつ結果を書いてください（本文だけの直しなら push は要りません。\
         Issue の条件の方を直したときも、PR の本文を1行変えると読み直します）。期待と違う結果なら、直して \
         push してから走らせ直してください",
        issues.join("・"),
        lines.join("\n")
    ))
}

/// PR の作業の Issue に書いた完了の条件と、本文を読めなかった Issue の説明（レビューの記録に足す文）。
/// 読めない Issue は、キューを止めずに飛ばす。確かめて足りていたのと区別できるように、飛ばしたことを残す（#2155）。
pub(crate) fn of_issues(
    github: &dyn MergeQueueGitHub,
    repo: &RepoRef,
    issues: &[u32],
) -> (Vec<(u32, Vec<DoneCheck>)>, Option<String>) {
    let mut checks = Vec::new();
    let mut unread = Vec::new();
    for &number in issues {
        match github.issue_body(repo, number) {
            Ok(body) => checks.push((number, parse(&body))),
            Err(error) => {
                eprintln!(
                    "deck-service: {}/{} の Issue #{number} の完了の条件を読めなかった: {error}",
                    repo.owner, repo.name
                );
                unread.push(format!(
                    "- Issue #{number} の完了の条件：Issue を読めなかった（{}）",
                    super::test_map::why(&error)
                ));
            }
        }
    }
    checks.retain(|(_, list)| !list.is_empty());
    let unread = (!unread.is_empty()).then(|| format!("{UNREAD}\n{}", unread.join("\n")));
    (checks, unread)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(command: &str, exit: i32) -> DoneCheck {
        DoneCheck {
            command: command.into(),
            exit,
        }
    }

    #[test]
    fn reads_checks_only_under_the_heading() {
        let body = "## やること\n- `cargo build` は別\n\n## 完了の条件\n\
                    前置きの文。`echo` は数えない\n\
                    - [ ] `cargo test -p deck-agent`\n\
                    - `cargo clippy -- -D warnings`（exit 0）\n\
                    1. `./scripts/fails.sh` → exit code 1\n\
                    - 説明だけの行\n\
                    - `cargo test -p deck-agent`\n\
                    ### 次の節\n- `not this`\n";
        assert_eq!(
            parse(body),
            vec![
                check("cargo test -p deck-agent", 0),
                check("cargo clippy -- -D warnings", 0),
                check("./scripts/fails.sh", 1),
            ]
        );
        assert_eq!(
            parse("# Done checks\n* `make check`: exit=2"),
            vec![check("make check", 2)]
        );
        assert!(parse("完了の条件\n- `cargo test`").is_empty());
    }

    #[test]
    fn reads_exit_codes_in_several_forms() {
        assert_eq!(exit_code_in("→ exit 0"), Some(0));
        assert_eq!(exit_code_in(" EXIT: 101"), Some(101));
        assert_eq!(exit_code_in("（終了コード 1）"), Some(1));
        assert_eq!(exit_code_in("exit code -1"), Some(-1));
        assert_eq!(exit_code_in("exited fine, then exit 3"), Some(3));
        assert_eq!(exit_code_in("passed"), None);
    }

    #[test]
    fn declines_until_every_check_is_reported_with_its_exit_code() {
        let checks = vec![
            (12, vec![check("cargo test", 0), check("./fails.sh", 1)]),
            (13, vec![check("cargo fmt --check", 0)]),
        ];
        let good = "## 確かめたこと\n- `cargo test` → exit 0\n- `./fails.sh` → exit 1\n\
                    - `cargo fmt --check` → exit 0\n";
        assert_eq!(decline_reason(&checks, good), None);
        let bad =
            "- `cargo test` → exit 101\n- `cargo test -q` → exit 0\n- `./fails.sh` を走らせた\n";
        let reason = decline_reason(&checks, bad).unwrap();
        assert!(reason.contains("Issue #12・#13"), "{reason}");
        assert!(reason.contains("`cargo test`（exit 0 を期待。本文の結果は exit 101）"));
        assert!(reason.contains("`./fails.sh`（exit 1 を期待。本文に結果（exit の数）がない）"));
        assert!(reason.contains("`cargo fmt --check`（exit 0 を期待。本文に書いていない）"));
        assert_eq!(decline_reason(&[], bad), None);
    }
}
