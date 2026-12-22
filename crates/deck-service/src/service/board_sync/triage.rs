//! 看板の整理。看板にない開いた Issue を看板に足す。利用者に聞かずに行う。
//!
//! 候補（Idea）から採用・未着手（Todo）へ上げるのは利用者の判断なので、ここでは列を前へ進めない。
//!
//! - 看板にない開いた Issue は看板に足す。Track につないでいれば Track の列、ほかは Idea（候補）。
//!   「見送り」ラベルの Issue は足さない（Deck には「見送り」の列がない）。
//! - 看板にある項目の列は変えない（違えば `fetch_boards` が Deck の値で書き直す）。列を書く待ちが
//!   残っている項目にも触らない。ただし諦めた待ちは、[`super::retry_given_up`] で積み直す。
//! - GitHub Projects の取得が成功したあとだけ行う（看板にあるかを古い値で決めない）。
//!   `github_projects_write` が `false` なら何もしない。

use std::collections::{BTreeMap, HashMap, HashSet};

use deck_api::*;
use deck_store::{BoardMove, BoardRef, StoreError, StoreWrite, StoredState};

use super::super::{Service, lock};

/// 見送りの判断を表す Issue のラベル（deck-api と共有する）。
pub(crate) use deck_api::IDEA_DECLINED_LABEL as DECLINED_LABEL;

fn has_label(work: &WorkSummary, name: &str) -> bool {
    work.tags.iter().any(|tag| tag.0 == name)
}

/// 今の記録から、看板に足す項目と列を決める。
///
/// `on_board` は看板にある項目と Status（空か読めない名前は `None`）、`pending` は列を書く待ちが
/// 残っている項目（積み直す時期の来た、諦めた待ちを除く）。
pub(super) fn plan(
    state: &StoredState,
    boards: &HashMap<ProjectId, BoardRef>,
    on_board: &HashMap<(BoardRef, GitHubItem), Option<Column>>,
    pending: &HashSet<(BoardRef, GitHubItem)>,
) -> Vec<BoardMove> {
    let mut moves = Vec::new();
    let projects: BTreeMap<&ProjectId, &BoardRef> = boards.iter().collect();
    for (project, board) in projects {
        let tracks: Vec<&Track> = state
            .tracks
            .iter()
            .filter(|t| &t.project == project && t.archived_at.is_none())
            .collect();
        let mut works: Vec<&WorkSummary> = state
            .works
            .iter()
            .filter(|w| &w.work.project == project && w.column != Column::Done)
            .filter(|w| !has_label(w, DECLINED_LABEL))
            .collect();
        works.sort_by_key(|w| {
            (
                w.work.repo.owner.clone(),
                w.work.repo.name.clone(),
                w.work.issue.0,
            )
        });
        for work in works {
            let item = GitHubItem::new(work.work.repo.clone(), work.work.issue);
            let key = (board.clone(), item.clone());
            if on_board.contains_key(&key) || pending.contains(&key) {
                continue;
            }
            let track = tracks
                .iter()
                .find(|t| t.links.iter().any(|l| l.item.github() == Some(&item)));
            // 外の人が書いた Issue は、利用者が取り込むまで看板の Idea に載せない（#319）。
            if track.is_none() && work.outside_author.is_some() {
                continue;
            }
            let column = track.map_or(Column::Idea, |t| t.column);
            moves.push(BoardMove {
                board: board.clone(),
                item,
                column,
                label: None,
            });
        }
    }
    moves
}

impl Service {
    /// 看板の整理（[`plan`]）を行う。GitHub Projects の取得のあとに、定期の処理から呼ぶ。
    pub fn triage_board(&self) -> Result<(), StoreError> {
        if !self.github_projects_write || self.boards.is_empty() {
            return Ok(());
        }
        let now = self.clock.now();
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
        let outbox = inner.store.outbox()?;
        let (due, waiting): (Vec<_>, Vec<_>) = outbox
            .into_iter()
            .partition(|entry| super::retry_given_up(entry, now));
        let pending: HashSet<(BoardRef, GitHubItem)> = waiting
            .into_iter()
            .map(|entry| (entry.board, entry.item))
            .collect();
        let moves = plan(&state, &self.boards, &on_board, &pending);
        // 看板にない項目の諦めた待ちで、もう足さないもの（閉じた、見送りにした）は消す。看板にある
        // 項目の諦めた待ちは、`fetch_boards` が扱う。
        for entry in due {
            let key = (entry.board.clone(), entry.item.clone());
            let planned = moves
                .iter()
                .any(|m| m.board == entry.board && m.item == entry.item);
            if !on_board.contains_key(&key) && !planned {
                inner.store.finish_outbox(&entry)?;
            }
        }
        if moves.is_empty() {
            return Ok(());
        }
        let rev = inner.store.write(
            now,
            StoreWrite {
                events: Vec::new(),
                moves,
                response: None,

                ..StoreWrite::default()
            },
        )?;
        self.publish(&inner, rev, 0)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
