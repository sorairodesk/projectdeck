//! 看板の振り分け。Issue の「採用」ラベルを Todo（採用・未着手）の列にし、看板にない Issue を看板に
//! 足す。利用者に聞かずに行う。
//!
//! 採用するかを決めるのは bot（統括 dot。止めているあいだは Duet）で、判断は2つの経路で届く。
//!
//! - bot が `move_track` に理由を添えて Track を Idea から Todo に動かす（`dot_writes.rs`）。
//! - Issue に「採用」ラベルを付ける。GitHub の REST だけで書けるので、GitHub Projects を直接書けない
//!   エージェント（クラウドの Duet や Muse）も判断を残せる。ここがそのラベルを列にする。
//!
//! 決まり（どれも前へ進める向きだけで、列を戻すことはしない）。
//!
//! - 開いた Issue に「採用」ラベルがあり、「見送り」ラベルがなく、Idea（候補）にあれば Todo にする。
//!   Track につないだ Issue なら Track を動かし、理由を Track のスレッドに1行書く。
//! - 看板にない開いた Issue は看板に足す。Track につないでいれば Track の列、「採用」ラベルがあれば
//!   Todo、ほかは Idea（候補）。「見送り」ラベルの Issue は足さない（Deck には「見送り」の列がない）。
//! - 列を書く待ちが残っている項目と、Status が空か読めない名前（Blocked など）の項目には触らない。
//! - 戻すのは利用者。ラベルが判断の元なので、戻すときは「採用」ラベルを外してから列を戻す。ラベルを
//!   残したまま列だけ戻すと、次の回にまた Todo になる。
//! - GitHub Projects の取得が成功したあとだけ行う（看板にあるかを古い値で決めない）。
//!   `github_projects_write` が `false` なら何もしない。

use std::collections::{BTreeMap, HashMap, HashSet};

use deck_api::*;
use deck_store::{BoardMove, BoardRef, StoreError, StoreWrite, StoredState};

use super::super::tracks::column_name;
use super::super::{Service, batch, lock};

/// 採用の判断を表す Issue のラベル。
pub(crate) const ADOPTED_LABEL: &str = "採用";
/// 見送りの判断を表す Issue のラベル。
pub(crate) const DECLINED_LABEL: &str = "見送り";

/// 振り分けの結果。
#[derive(Debug, Default, PartialEq)]
pub(super) struct Plan {
    /// Todo に動かす Track と、スレッドに書く理由。
    pub tracks: Vec<(Track, String)>,
    /// GitHub Projects へ書く列（Track を動かした分も含む）。
    pub moves: Vec<BoardMove>,
}

fn has_label(work: &WorkSummary, name: &str) -> bool {
    work.tags.iter().any(|tag| tag.0 == name)
}

fn issue_item(work: &WorkSummary) -> GitHubItem {
    GitHubItem::new(work.work.repo.clone(), work.work.issue)
}

/// 今の記録から、振り分けで行うことを決める。
///
/// `on_board` は看板にある項目と Status（空か読めない名前は `None`）、`pending` は列を書く待ちが
/// 残っている項目。
pub(super) fn plan(
    state: &StoredState,
    boards: &HashMap<ProjectId, BoardRef>,
    on_board: &HashMap<(BoardRef, GitHubItem), Option<Column>>,
    pending: &HashSet<(BoardRef, GitHubItem)>,
) -> Plan {
    let mut plan = Plan::default();
    let projects: BTreeMap<&ProjectId, &BoardRef> = boards.iter().collect();
    for (project, board) in projects {
        let tracks: Vec<&Track> = state
            .tracks
            .iter()
            .filter(|t| &t.project == project && t.archived_at.is_none())
            .collect();
        let track_of = |item: &GitHubItem| {
            tracks
                .iter()
                .copied()
                .find(|t| t.links.iter().any(|l| l.item.github() == Some(item)))
        };
        let mut works: Vec<&WorkSummary> = state
            .works
            .iter()
            .filter(|w| &w.work.project == project && w.column != Column::Done)
            .collect();
        works.sort_by_key(|w| {
            (
                w.work.repo.owner.clone(),
                w.work.repo.name.clone(),
                w.work.issue.0,
            )
        });
        // Track ごとに、採用ラベルのある Issue。
        let mut adopted: BTreeMap<TrackId, Vec<u32>> = BTreeMap::new();
        // Track につないだ Issue のうち、看板にないもの。Track の列が決まってから足す。
        let mut off_board: Vec<(TrackId, GitHubItem)> = Vec::new();
        for work in works {
            let item = issue_item(work);
            let key = (board.clone(), item.clone());
            let is_adopted = has_label(work, ADOPTED_LABEL) && !has_label(work, DECLINED_LABEL);
            if let Some(track) = track_of(&item) {
                if is_adopted && track.column == Column::Idea {
                    adopted
                        .entry(track.id.clone())
                        .or_default()
                        .push(work.work.issue.0);
                } else if !on_board.contains_key(&key)
                    && !pending.contains(&key)
                    && !has_label(work, DECLINED_LABEL)
                {
                    off_board.push((track.id.clone(), item));
                }
                continue;
            }
            if pending.contains(&key) {
                continue;
            }
            let column = match on_board.get(&key) {
                None if has_label(work, DECLINED_LABEL) => continue,
                None if is_adopted => Column::Todo,
                None => Column::Idea,
                Some(Some(Column::Idea)) if is_adopted => Column::Todo,
                Some(_) => continue,
            };
            plan.moves.push(BoardMove {
                board: board.clone(),
                item,
                column,
            });
        }
        for (id, numbers) in &adopted {
            let Some(track) = tracks.iter().find(|t| &t.id == id) else {
                continue;
            };
            let mut track = (*track).clone();
            track.column = Column::Todo;
            for item in track.links.iter().filter_map(|l| l.item.github()) {
                let key = (board.clone(), item.clone());
                let ahead = on_board
                    .get(&key)
                    .is_some_and(|c| c.is_some_and(|c| c != Column::Idea));
                if !ahead {
                    plan.moves.push(BoardMove {
                        board: board.clone(),
                        item: item.clone(),
                        column: Column::Todo,
                    });
                }
            }
            let issues = numbers
                .iter()
                .map(|n| format!("#{n}"))
                .collect::<Vec<_>>()
                .join("、");
            let reason = format!(
                "{issues} に「{ADOPTED_LABEL}」ラベルがあるので、採用として列を「{}」に動かした。\
                 戻すときは、ラベルを外してから列を戻す",
                column_name(Column::Todo)
            );
            plan.tracks.push((track, reason));
        }
        for (id, item) in off_board {
            if adopted.contains_key(&id) {
                // 動かす Track の項目として、上で Todo に書いた。
                continue;
            }
            let Some(track) = tracks.iter().find(|t| t.id == id) else {
                continue;
            };
            plan.moves.push(BoardMove {
                board: board.clone(),
                item,
                column: track.column,
            });
        }
    }
    plan
}

impl Service {
    /// 看板の振り分け（[`plan`]）を行う。GitHub Projects の取得のあとに、定期の処理から呼ぶ。
    pub fn triage_board(&self) -> Result<(), StoreError> {
        if !self.github_projects_write || self.boards.is_empty() {
            return Ok(());
        }
        let now = self.clock.now();
        let moved: Vec<(Track, String)> = {
            let _sync = lock(&self.board_sync);
            let mut inner = lock(&self.inner);
            if inner.board_fetch.at.is_none() || inner.board_fetch.error.is_some() {
                return Ok(());
            }
            let state = inner.store.state()?;
            let on_board: HashMap<(BoardRef, GitHubItem), Option<Column>> = inner
                .store
                .board_items()?
                .into_iter()
                .map(|row| ((row.board, row.item), row.status))
                .collect();
            let pending: HashSet<(BoardRef, GitHubItem)> = inner
                .store
                .outbox()?
                .into_iter()
                .map(|entry| (entry.board, entry.item))
                .collect();
            let Plan { tracks, moves } = plan(&state, &self.boards, &on_board, &pending);
            if tracks.is_empty() && moves.is_empty() {
                return Ok(());
            }
            let events = tracks
                .iter()
                .map(|(track, _)| {
                    let mut track = track.clone();
                    track.updated_at = now;
                    DeckEvent::TrackUpdated(track)
                })
                .collect();
            let events = batch(&inner, now, events)?;
            let count = events.len();
            let rev = inner.store.write(
                now,
                StoreWrite {
                    events,
                    moves,
                    response: None,
                },
            )?;
            self.publish(&inner, rev, count)?;
            tracks
        };
        if moved.is_empty() {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        for (track, reason) in moved {
            let key = format!("triage:{}", now.unix_secs());
            if let Err(error) = self.post_milestone(&state, &track, &reason, &key) {
                eprintln!(
                    "deck-service: Track {} の採用の理由を書けない: {}",
                    track.id, error.message
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
