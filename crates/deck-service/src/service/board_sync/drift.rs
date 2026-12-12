//! GitHub の看板と Track の列のずれの一覧（`GET /v2/board/drift`）。Deck は GitHub の値で Track を
//! 動かさないので、Deck の記録を作り直したときなどに、管理者がこの一覧を見て選んで取り込む（#299）。
//!
//! - Status は、最後に取得した値（`board_items`）を使う。GitHub を呼ばない。
//! - Status が Done の項目は出さない。Done は Issue の close・PR のマージを取得して Deck が動かす。
//! - Deck の書き込みの待ちがある項目は出さない。送り終えていなければ GitHub はまだ古い値で、送るのを
//!   諦めた待ちでも、GitHub に残るのは Deck が書けなかった古い値のため。
//! - Done の Track は出さない。Done は close・merge の事実から来るので、古い Status で開き直さない。
//! - 採用のラベルは、Track が Idea のときだけ Todo のずれとして出す。

use std::collections::{BTreeMap, HashMap, HashSet};

use deck_api::{
    ApiError, BoardDrift, BoardDriftItem, BoardDriftList, BoardDriftSource, Column, GitHubItem,
    Track, WorkRef,
};
use deck_store::StoredState;

use super::{Service, lock};
use crate::service::dot_writes::picked_up;
use crate::service::internal;

impl Service {
    pub fn board_drift(&self) -> Result<BoardDriftList, ApiError> {
        let label = self.pickup_label();
        let inner = lock(&self.inner);
        let state = inner.store.state().map_err(internal)?;
        let pending: HashSet<_> = inner
            .store
            .outbox()
            .map_err(internal)?
            .into_iter()
            .map(|entry| (entry.board, entry.item))
            .collect();
        let statuses: HashMap<_, _> = inner
            .store
            .board_items()
            .map_err(internal)?
            .into_iter()
            .filter(|row| !pending.contains(&(row.board.clone(), row.item.clone())))
            .filter_map(|row| Some(((row.board, row.item), row.status?)))
            .collect();
        let mut drifts = Vec::new();
        for track in state
            .tracks
            .iter()
            .filter(|t| t.archived_at.is_none() && t.column != Column::Done)
        {
            let board = self.boards.get(&track.project);
            // 列の並び（Idea から Done）で持つ。
            let mut found: BTreeMap<u8, (Column, Vec<BoardDriftItem>)> = BTreeMap::new();
            for item in github_items(track) {
                let status = board.and_then(|b| statuses.get(&(b.clone(), item.clone())));
                if let Some(&column) = status
                    && column != track.column
                    && column != Column::Done
                {
                    found
                        .entry(rank(column))
                        .or_insert((column, Vec::new()))
                        .1
                        .push(BoardDriftItem {
                            item: item.clone(),
                            source: BoardDriftSource::Status,
                        });
                }
                if track.column == Column::Idea && adopted(&state, track, &item, &label) {
                    found
                        .entry(rank(Column::Todo))
                        .or_insert((Column::Todo, Vec::new()))
                        .1
                        .push(BoardDriftItem {
                            item,
                            source: BoardDriftSource::AdoptedLabel,
                        });
                }
            }
            drifts.extend(found.into_values().map(|(github, items)| BoardDrift {
                track: track.id.clone(),
                project: track.project.clone(),
                title: track.title.clone(),
                column: track.column,
                github,
                items,
            }));
        }
        drifts.sort_by(|a, b| {
            (&a.project.0, &a.track.0, rank(a.github)).cmp(&(
                &b.project.0,
                &b.track.0,
                rank(b.github),
            ))
        });
        Ok(BoardDriftList {
            drifts,
            checked_at: inner.board_fetch.at,
        })
    }
}

fn github_items(track: &Track) -> Vec<GitHubItem> {
    track
        .links
        .iter()
        .filter_map(|link| link.item.github().cloned())
        .collect()
}

fn adopted(state: &StoredState, track: &Track, item: &GitHubItem, label: &str) -> bool {
    let work = WorkRef {
        project: track.project.clone(),
        repo: item.repo().clone(),
        issue: item.number(),
    };
    picked_up(state, &work, label)
}

/// 列の並び（Idea から Done）。
fn rank(column: Column) -> u8 {
    match column {
        Column::Idea => 0,
        Column::Todo => 1,
        Column::InProgress => 2,
        Column::Preview => 3,
        Column::Done => 4,
    }
}
