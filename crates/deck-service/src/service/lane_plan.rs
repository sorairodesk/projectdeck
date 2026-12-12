//! 区画の見込み（#309）。Track の区画を2段階で扱う。
//!
//! 1. 見込み：Idea を見直すときに付ける。つないだ Issue の `area:<区画>` ラベルから読む。カードに
//!    出して、採用（Todo に上げる）の判断のときに、区画が重なる採用済みの Track が分かるようにする。
//!    見込みはロックに使わない。
//! 2. 確定：作業を始めるときに、触るファイルを見て [`Track::lanes`] に書く（今までどおり。
//!    `lane_lock.rs`）。ロックはこの確定した区画だけで行う。
//!
//! `area:` ラベルは GitHub の写しで、判断（ロック・採用・作業の開始）には使わない。見込みを見せるため
//! だけに読む。ラベルを付け外ししても Deck の動きは変わらない。

use std::collections::HashMap;

use deck_api::{CardLaneOverlap, Column, GitHubItem, Track, TrackCard, TrackId, TrackItem};
use deck_store::StoredState;

/// 見込みの区画を書く Issue のラベルの頭。
pub(super) const AREA_LABEL_PREFIX: &str = "area:";

/// 利用者が採用した Track の列（Todo・作業中・Preview）。
fn adopted_column(column: Column) -> bool {
    matches!(column, Column::Todo | Column::InProgress | Column::Preview)
}

/// 区画の名前として読める値（`lane_lock::checked_lanes` と同じ形）。
fn lane_name(label: &str) -> Option<String> {
    let lane = label
        .strip_prefix(AREA_LABEL_PREFIX)?
        .trim()
        .to_ascii_lowercase();
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    (!lane.is_empty() && lane.chars().count() <= 40 && lane.chars().all(allowed)).then_some(lane)
}

/// Track の見込みの区画。つないだ Issue の `area:` ラベルを、つないだ順・ラベルの順に重ねずに並べる。
fn planned(track: &Track, labels: &HashMap<GitHubItem, &[deck_api::Tag]>) -> Vec<String> {
    let mut lanes: Vec<String> = Vec::new();
    for link in &track.links {
        let TrackItem::Issue(item) = &link.item else {
            continue;
        };
        for tag in labels.get(item).copied().unwrap_or_default() {
            if let Some(lane) = lane_name(&tag.0)
                && !lanes.contains(&lane)
            {
                lanes.push(lane);
            }
        }
    }
    lanes
}

/// カードの `planned_lanes` と `lane_overlaps` を埋める。カードは `state.tracks` と同じ順。
pub(super) fn fill_cards(state: &StoredState, cards: &mut [TrackCard]) {
    let labels: HashMap<GitHubItem, &[deck_api::Tag]> = state
        .works
        .iter()
        .map(|w| {
            (
                GitHubItem::new(w.work.repo.clone(), w.work.issue),
                w.tags.as_slice(),
            )
        })
        .collect();
    // Track ごとの見込みと、比べる区画（確定があれば確定、なければ見込み）。
    let plans: HashMap<&TrackId, (Vec<String>, Vec<String>)> = state
        .tracks
        .iter()
        .map(|track| {
            let planned = planned(track, &labels);
            let compared = match track.lanes.is_empty() {
                true => planned.clone(),
                false => track.lanes.clone(),
            };
            (&track.id, (planned, compared))
        })
        .collect();
    let adopted: Vec<&Track> = state
        .tracks
        .iter()
        .filter(|t| t.archived_at.is_none() && adopted_column(t.column))
        .collect();
    for card in cards {
        let track = &card.track;
        let Some((planned, compared)) = plans.get(&track.id) else {
            continue;
        };
        card.display.planned_lanes = planned.clone();
        if track.column == Column::Done || track.archived_at.is_some() || compared.is_empty() {
            continue;
        }
        card.display.lane_overlaps = adopted
            .iter()
            .filter(|other| other.id != track.id && other.project == track.project)
            .filter_map(|other| {
                let theirs = &plans.get(&other.id)?.1;
                let lanes: Vec<String> = compared
                    .iter()
                    .filter(|lane| theirs.contains(lane))
                    .cloned()
                    .collect();
                (!lanes.is_empty()).then(|| CardLaneOverlap {
                    track: other.id.clone(),
                    title: other.title.clone(),
                    lanes,
                })
            })
            .collect();
    }
}

#[cfg(test)]
mod tests;
