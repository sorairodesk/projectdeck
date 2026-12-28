//! 依存の更新の PR（Dependabot）に、更新の大きさのラベルを付ける（#93）。
//!
//! Dependabot の PR は自動マージしない（`.github/workflows/auto-merge.yml` の許可リストに入れていない）。
//! Deck の作業セッションのブランチから出ていないので、外部 PR として独立レビューにもキューにも自動では
//! 入れない（[`super::gate`]）。ここでは中身を読む人のために、大きさを `deps:major`・`deps:minor`・
//! `deps:patch` のどれか1つのラベルで示すだけにする。将来 minor と patch だけを自動にするなら、この
//! ラベルを条件にする。
//!
//! - 見分け方：作者が `dependabot[bot]` で、head が同じリポジトリの `dependabot/` のブランチ。
//! - 大きさ：題と、本文の最初の `<details>` より前の行にある「from 〈版〉 to 〈版〉」を比べ、いちばん
//!   大きいものにする（まとめた PR は複数の更新を本文に並べる）。版が読めない（SHA・`stable` など）、
//!   比べるものがない、`0.x` の minor が変わる、のどれかは major にする（人が中身を読む側に寄せる）。
//!
//! Dependabot の PR では Actions のトークンが読み取りだけになり、`pull_request` の workflow ではラベルを
//! 付けられないので、Deck の定期の処理で付ける。GitHub の失敗はログに出すだけにする。設定の `merge_queue`
//! の項目に `"dependency_labels": false` を書くと止まる。

use deck_sources::QueuePr;

use super::super::bot_control::{Tracked, WriteOp};
use super::take_off::log_write;
use super::*;

/// 更新の大きさのラベル。大きい順。
pub(crate) const DEPENDENCY_LABELS: [&str; 3] = ["deps:major", "deps:minor", "deps:patch"];

/// 更新の大きさ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum UpdateSize {
    Patch,
    Minor,
    Major,
}

impl UpdateSize {
    pub(crate) fn label(self) -> &'static str {
        match self {
            UpdateSize::Major => DEPENDENCY_LABELS[0],
            UpdateSize::Minor => DEPENDENCY_LABELS[1],
            UpdateSize::Patch => DEPENDENCY_LABELS[2],
        }
    }
}

/// Dependabot が出した依存の更新の PR か。
pub(crate) fn is_dependency_update(pr: &QueuePr) -> bool {
    pr.author.eq_ignore_ascii_case("dependabot[bot]")
        && !pr.from_fork
        && pr.head_branch.starts_with("dependabot/")
}

/// 題と本文から、更新の大きさを決める。
pub(crate) fn update_size(title: &str, body: &str) -> UpdateSize {
    let summary = body.split("<details>").next().unwrap_or("");
    let pairs: Vec<(String, String)> = std::iter::once(title)
        .chain(summary.lines())
        .flat_map(version_pairs)
        .collect();
    if pairs.is_empty() {
        return UpdateSize::Major;
    }
    pairs
        .iter()
        .map(|(from, to)| compare(from, to))
        .max()
        .unwrap_or(UpdateSize::Major)
}

/// 1行の中の「from 〈A〉 to 〈B〉」の組。版の前後の記号（`` ` ``・`.`・`,`）は外す。
fn version_pairs(line: &str) -> Vec<(String, String)> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let clean = |w: &str| {
        w.trim_matches(|c: char| matches!(c, '`' | ',' | '.' | ')' | '(' | '"' | '\''))
            .to_owned()
    };
    words
        .windows(4)
        .filter(|w| w[0].eq_ignore_ascii_case("from") && w[2].eq_ignore_ascii_case("to"))
        .map(|w| (clean(w[1]), clean(w[3])))
        .collect()
}

/// 版を数の並びにする。頭の `v` は外す。数でない部分があれば `None`。
fn numbers(version: &str) -> Option<Vec<u64>> {
    let version = version.strip_prefix(['v', 'V']).unwrap_or(version);
    let core = version.split(['-', '+']).next()?;
    let parts: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

fn compare(from: &str, to: &str) -> UpdateSize {
    let (Some(from), Some(to)) = (numbers(from), numbers(to)) else {
        return UpdateSize::Major;
    };
    let at = |v: &[u64], i: usize| v.get(i).copied().unwrap_or(0);
    if at(&from, 0) != at(&to, 0) {
        return UpdateSize::Major;
    }
    if at(&from, 1) != at(&to, 1) {
        // 0.x は minor が変わると互換が崩れる決まり（semver）なので、major と同じに扱う。
        return match at(&from, 0) {
            0 => UpdateSize::Major,
            _ => UpdateSize::Minor,
        };
    }
    UpdateSize::Patch
}

impl Service {
    /// `open`（この回に読んだ開いている PR）の依存の更新の PR に、大きさのラベルを1つだけ付ける。
    pub(super) fn label_dependency_updates(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
    ) {
        for pr in open.iter().filter(|pr| is_dependency_update(pr)) {
            let want = update_size(&pr.title, &pr.body).label();
            let has = |label: &str| pr.labels.iter().any(|l| l.eq_ignore_ascii_case(label));
            let write = |add: bool, name: &str| {
                let target = queue.write_target(config, pr.number, &pr.head_sha);
                let result = self.bot_tracked_write(
                    WriteOp::DepLabel { add, name },
                    &target,
                    || match add {
                        true => queue.github.add_label(&config.repo, pr.number, name),
                        false => queue.github.remove_label(&config.repo, pr.number, name),
                    },
                );
                log_write(config, pr.number, "依存の更新のラベル", &result);
                result == Tracked::Applied
            };
            // 付けたと確かめられなければ、前のラベルは外さない（次の回に足りない分だけを行う）。
            if !has(want) && !write(true, want) {
                continue;
            }
            for other in DEPENDENCY_LABELS.iter().filter(|l| **l != want) {
                if has(other) && !write(false, other) {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn reads_the_size_of_single_and_grouped_updates() {
        let single =
            "Bumps [actions/checkout](https://github.com/actions/checkout) from 4.2.1 to 4.2.2.";
        assert_eq!(
            update_size("Bump actions/checkout from 4.2.1 to 4.2.2", single),
            UpdateSize::Patch
        );
        assert_eq!(
            update_size("Bump actions/labeler from v5.0.0 to v5.1.0", ""),
            UpdateSize::Minor
        );
        let grouped = "Bumps the actions group with 2 updates:\n\
            Updates `actions/checkout` from 4.4.0 to 4.5.0\n\
            Updates `actions/labeler` from 5.0.0 to 6.0.0\n\
            <details>\nBump node from 16 to 99\n</details>";
        assert_eq!(
            update_size("Bump the actions group with 2 updates", grouped),
            UpdateSize::Major
        );
        // `<details>` の中（変更履歴）の「from … to …」は見ない。
        let notes = "Updates `actions/checkout` from 4.4.0 to 4.4.1\n<details>\nBump x from 1 to 9\n</details>";
        assert_eq!(
            update_size("Bump the actions group", notes),
            UpdateSize::Patch
        );
    }

    #[test]
    fn unreadable_or_zero_minor_updates_count_as_major() {
        assert_eq!(
            update_size("Bump x from 11d5960a to 22e6a71b", ""),
            UpdateSize::Major
        );
        assert_eq!(
            update_size("Bump x from stable to nightly", ""),
            UpdateSize::Major
        );
        assert_eq!(update_size("Bump the actions group", ""), UpdateSize::Major);
        assert_eq!(
            update_size("Bump x from 0.3.1 to 0.4.0", ""),
            UpdateSize::Major
        );
        assert_eq!(
            update_size("Bump x from 0.3.1 to 0.3.2", ""),
            UpdateSize::Patch
        );
        assert_eq!(
            update_size("Bump x from 1.2.3-rc.1 to 1.2.3", ""),
            UpdateSize::Patch
        );
    }
}
