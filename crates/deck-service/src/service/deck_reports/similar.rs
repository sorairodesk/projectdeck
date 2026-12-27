//! 題の似た Issue を探す。Deck の不具合の報告（`report_deck_issue`）と、企画の Issue を作る `create_issue`（#969）が
//! 使う。比べるのは Deck が取り込んでいる題なので、GitHub を読めないときも同じに働く。
//!
//! 題の文字の2つ組の重なり（Dice 係数）で比べる。形態素解析も埋め込みも使わない。短い題が長い題に
//! 含まれるときのために、短いほうに対する重なりも見る。
//!
//! [`SIMILAR`] は、このリポジトリの Issue の題（2026-12-22 までの 347 件）で決めた。初めの 40 件を除く
//! 307 件を古い順に入れると、前の Issue に似ているとされるのは 16 件で、ほとんどが内容の近い組だった。

use std::collections::BTreeSet;

use deck_api::{Column, ProjectId, RepoRef, WorkSummary};
use deck_store::StoredState;
use serde_json::{Value, json};

use super::super::dot_writes::same_repo;
use super::screen::compact;

/// 似た Issue があったときの結果の `status`。
pub(super) const STATUS: &str = "similar";
/// 似ているとみなす重なり。
const SIMILAR: f64 = 0.35;
/// 同じ報告とみなす重なり（承認待ちとの比べ）。
const CLOSE: f64 = 0.5;
/// 短いほうに対する重なりに掛ける重みと、それを見る短いほうの2つ組の数の下限。
const CONTAINED: f64 = 0.6;
const CONTAINED_MIN: usize = 6;
/// 返す数。
const SHOWN: usize = 3;

fn pairs(text: &str) -> BTreeSet<(char, char)> {
    let chars: Vec<char> = compact(text).chars().collect();
    chars.windows(2).map(|w| (w[0], w[1])).collect()
}

fn score(a: &str, b: &str) -> f64 {
    let (a, b) = (pairs(a), pairs(b));
    let shorter = a.len().min(b.len());
    if shorter == 0 {
        return 0.0;
    }
    let common = a.intersection(&b).count() as f64;
    let dice = 2.0 * common / (a.len() + b.len()) as f64;
    let contained = match shorter >= CONTAINED_MIN {
        true => CONTAINED * common / shorter as f64,
        false => 0.0,
    };
    dice.max(contained)
}

/// 同じ報告とみなせるほど近い題か。
pub(super) fn close(a: &str, b: &str) -> bool {
    score(a, b) >= CLOSE
}

/// 企画 `project` のリポジトリ `repo` の、題の似た Issue（似た順に3件まで。終わったものも含む）。外の人が書いた Issue の題は
/// エージェントに見せないので入れない（#319）。`distinct` は、別のものだと確かめた番号。
pub(in crate::service) fn issues(
    state: &StoredState,
    project: &ProjectId,
    repo: &RepoRef,
    title: &str,
    distinct: &[u32],
) -> Vec<Value> {
    let mut found: Vec<(f64, &WorkSummary)> = state
        .works
        .iter()
        .filter(|w| &w.work.project == project && same_repo(&w.work.repo, repo))
        .filter(|w| w.outside_author.is_none() && !distinct.contains(&w.work.issue.0))
        .map(|w| (score(title, &w.title), w))
        .filter(|(score, _)| *score >= SIMILAR)
        .collect();
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    found
        .into_iter()
        .take(SHOWN)
        .map(|(_, w)| {
            json!({
                "number": w.work.issue.0,
                "title": w.title,
                "url": format!(
                    "https://github.com/{}/{}/issues/{}",
                    w.work.repo.owner, w.work.repo.name, w.work.issue.0
                ),
                "column": w.column,
                // 終わった Issue と同じことが起きたなら、直しがまだ動いている版に入っていないか、再発。
                "done": w.column == Column::Done,
            })
        })
        .collect()
}

/// 似た Issue を見せる返事。`distinct_from` に、出し直すときに渡す番号（前に確かめたものと、今回のもの）を入れる。
/// 見せるのは一度に3件までなので、前の番号を落とすと同じものを見せ続けることになる。
pub(in crate::service) fn reply(message: &str, found: &[Value], distinct: &[u32]) -> Value {
    let shown = found.iter().filter_map(|issue| issue["number"].as_u64());
    let next: BTreeSet<u64> = distinct
        .iter()
        .map(|n| u64::from(*n))
        .chain(shown)
        .collect();
    json!({ "status": STATUS, "message": message, "similar": found, "distinct_from": next })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_trouble_in_other_words_is_similar() {
        for (a, b) in [
            (
                "bot との会話の欄に横のスクロールが出る",
                "Web 版の bot との会話の欄で、横のスクロールが出ないようにする",
            ),
            (
                "PR が merge 済みなのに Track が Done に移らない",
                "PR が merge 済みの Track が Done に移らず残るのを直す（変わった回だけでなく定期に見直す）",
            ),
            (
                "看板は動いているセッションがないと言うが、Agent 一覧にはある",
                "看板は「動いているセッションがない」と言うのにAgent一覧にはセッションがある",
            ),
        ] {
            assert!(score(a, b) >= SIMILAR, "{} {a}", score(a, b));
        }
    }

    #[test]
    fn different_troubles_are_not() {
        for (a, b) in [
            (
                "判断待ちの答えを送ると、画面が先頭に戻る",
                "Web 版の bot との会話の欄で、横のスクロールが出ないようにする",
            ),
            (
                "Track を Done に動かすと、看板から消えない",
                "マージキューの順番が画面に出ない",
            ),
            ("", "題"),
        ] {
            assert!(score(a, b) < SIMILAR, "{} {a}", score(a, b));
        }
    }
}
