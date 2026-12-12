//! GitHub Projects との同期。Deck の列の変更（outbox）を送り、Project の Status の変化を Track に
//! 取り込む。元のデータは deck-store の Track で、GitHub Projects はその写し。
//!
//! - 送信と取り込みは `board_sync` のロックで1つずつにする。Status を取得している間に待ちを送り
//!   終え、古い値を取り込むことがないようにするため。GitHub を呼ぶ間は `inner` を取らない。
//! - 送れなければ間隔を倍に延ばして再試行し、[`OUTBOX_MAX_ATTEMPTS`] 回で諦める。諦めた待ちは
//!   `last_error` を持ったまま残る。
//! - 送り終えていない（諦めていない）待ちがある項目は Deck の値を優先し、取り込まない。その間は
//!   `board_items` も書き換えず、諦めたあとで GitHub の値と比べられるようにする。
//! - 前に見た値から変わった Status だけを変化とする。まだ届いていない Deck の変更（待ちの
//!   `enqueued_at`）より古い変化は取り込まない。同じ秒なら GitHub を採る。
//! - Track の項目の Status がばらばらなら、いちばん新しい変化を採り、ほかを outbox で書き直す。
//! - `github_projects_write` が `false` なら送らず、書き直しも積まない。取り込みと、待ちがある
//!   項目の扱いは変えない。送っていない件数は取得元の `held_writes` に出す。

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use deck_api::{
    Column, DeckEvent, FetchState, GitHubItem, PrState, SourceStatus, Timestamp, Track,
};
use deck_sources::{GitHubBoard, ProjectItem};
use deck_store::{
    BoardItem, BoardMove, BoardRef, OUTBOX_MAX_ATTEMPTS, OutboxEntry, StoreError, StoreWrite,
};

use super::{Inner, REFRESH_MIN_SECS, Service, batch, lock};

/// 1回目の再試行までの秒数。失敗のたびに倍にし、[`RETRY_MAX_SECS`] で止める。
const RETRY_FIRST_SECS: i64 = 30;
const RETRY_MAX_SECS: i64 = 3_600;
/// `Inner::sources` の中の GitHub Projects の位置。Project の設定がなければ、この要素はない。
pub(super) const SOURCE: usize = 2;

/// GitHub Projects の取得の状態。
#[derive(Debug, Default)]
pub(super) struct BoardFetch {
    /// 前回、すべての Project の Status を取得できた時刻。
    at: Option<Timestamp>,
    /// 直前の取得か、利用枠の確認の失敗。
    error: Option<String>,
}

/// `attempts` 回失敗した待ちがもう一度失敗したときに、次に送るまでの秒数。
fn retry_after(attempts: u32) -> i64 {
    (RETRY_FIRST_SECS << attempts.min(7)).min(RETRY_MAX_SECS)
}

fn live(entry: &OutboxEntry) -> bool {
    entry.attempts < OUTBOX_MAX_ATTEMPTS
}

/// 待ちの件数を API の型にする。
pub(super) fn count(entries: usize) -> u32 {
    u32::try_from(entries).unwrap_or(u32::MAX)
}

fn github_board(board: &BoardRef) -> GitHubBoard {
    GitHubBoard {
        owner: board.owner().to_owned(),
        number: board.number(),
    }
}

fn board_item(board: BoardRef, item: ProjectItem) -> BoardItem {
    BoardItem {
        board,
        item: item.item,
        project_item_id: item.project_item_id,
        status: item.status,
        github_updated_at: item.updated_at,
    }
}

/// Project の1つ分の、前に見た値・送る待ち・今の値。
struct Seen<'a> {
    before: HashMap<GitHubItem, BoardItem>,
    entries: HashMap<GitHubItem, OutboxEntry>,
    now: HashMap<&'a GitHubItem, &'a ProjectItem>,
}

impl Seen<'_> {
    /// Track に取り込む列。`items` は Track がつないでいる Issue・PR（つないだ順）。
    fn newest_change(&self, track: &Track, items: &[&GitHubItem]) -> Option<Column> {
        // この Track で Deck が列を変え、まだ GitHub に届いていない変更の時刻。
        let moved_at = items
            .iter()
            .filter_map(|item| self.entries.get(item))
            .map(|entry| entry.enqueued_at.unix_secs())
            .max();
        let mut newest: Option<(i64, Column)> = None;
        for item in items {
            let Some(found) = self.now.get(item) else {
                continue;
            };
            let Some(column) = found.status else {
                continue;
            };
            if self.entries.get(item).is_some_and(live) {
                continue;
            }
            let at = found.updated_at.unix_secs();
            let changed = match self.before.get(item).and_then(|before| before.status) {
                Some(before) => before != column,
                // 初めて見る項目と、前は Status を列として読めなかった項目（空、知らない名前）は、
                // Track より新しいときだけ変化とする。読める名前が増えた（日本語の名前など）だけで、
                // GitHub で変わっていない古い Status を取り込まないため。
                None => column != track.column && at >= track.updated_at.unix_secs(),
            };
            if changed
                && moved_at.is_none_or(|moved| at >= moved)
                && newest.is_none_or(|(newer, _)| at > newer)
            {
                newest = Some((at, column));
            }
        }
        newest.map(|(_, column)| column)
    }
}

impl Service {
    /// 期限の来た列の変更を GitHub Projects へ送る。書き込みを止めていれば、件数を配るだけにする。
    pub fn send_board_moves(&self) -> Result<(), StoreError> {
        let _sync = lock(&self.board_sync);
        if !self.github_projects_write {
            return self.report_boards(&mut lock(&self.inner));
        }
        let now = self.clock.now();
        let due: Vec<OutboxEntry> = lock(&self.inner)
            .store
            .outbox()?
            .into_iter()
            .filter(|entry| live(entry) && entry.next_at.unix_secs() <= now.unix_secs())
            .collect();
        if due.is_empty() {
            return Ok(());
        }
        // 利用枠がない間は送らず、失敗の回数にも数えない。
        if let Err(error) = self.board_reader.check_quota() {
            let mut inner = lock(&self.inner);
            inner.board_fetch.error = Some(error.to_string());
            return self.report_boards(&mut inner);
        }
        for entry in due {
            let sent = self.board_writer.set_column(
                &github_board(&entry.board),
                &entry.item,
                entry.column,
            );
            let now = self.clock.now();
            let mut inner = lock(&self.inner);
            match sent {
                Ok(written) => {
                    inner.store.finish_outbox(&entry)?;
                    inner
                        .store
                        .put_board_item(&board_item(entry.board, written))?;
                }
                Err(error) => {
                    let next = now.unix_secs() + retry_after(entry.attempts);
                    let next = Timestamp::from_unix_secs(next).unwrap_or(now);
                    inner.store.retry_outbox(&entry, next, &error.to_string())?;
                }
            }
        }
        self.report_boards(&mut lock(&self.inner))
    }

    /// 企画の GitHub Projects の Status を取得し、変わったものを Track に取り込む。
    pub fn fetch_boards(&self) -> Result<(), StoreError> {
        if self.boards.is_empty() {
            return Ok(());
        }
        let _sync = lock(&self.board_sync);
        let mut boards: Vec<&BoardRef> = self.boards.values().collect();
        boards.sort_by_key(|board| (board.owner(), board.number()));
        boards.dedup();
        let mut error = self.board_reader.check_quota().err();
        let mut fetched = Vec::new();
        if error.is_none() {
            for board in boards {
                match self.board_reader.fetch_items(&github_board(board)) {
                    Ok(items) => fetched.push((board, items)),
                    Err(failed) => error = Some(failed),
                }
            }
        }
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        for (board, items) in &fetched {
            self.import_board(&mut inner, now, board, items)?;
        }
        if error.is_none() {
            inner.board_fetch.at = Some(now);
        }
        inner.board_fetch.error = error.map(|error| error.to_string());
        self.report_boards(&mut inner)
    }

    fn import_board(
        &self,
        inner: &mut Inner,
        at: Timestamp,
        board: &BoardRef,
        items: &[ProjectItem],
    ) -> Result<(), StoreError> {
        let seen = Seen {
            before: inner
                .store
                .board_items()?
                .into_iter()
                .filter(|row| &row.board == board)
                .map(|row| (row.item.clone(), row))
                .collect(),
            entries: inner
                .store
                .outbox()?
                .into_iter()
                .filter(|entry| &entry.board == board)
                .map(|entry| (entry.item.clone(), entry))
                .collect(),
            now: items.iter().map(|item| (&item.item, item)).collect(),
        };
        for track in inner.store.state()?.tracks {
            if self.boards.get(&track.project) == Some(board) {
                self.import_track(inner, at, board, &seen, track)?;
            }
        }
        // 取り込みを書いたあとで、見た値を覚える。途中で失敗したら、次の回にもう一度比べる。
        for item in items {
            if seen.entries.get(&item.item).is_some_and(live) {
                continue;
            }
            let row = board_item(board.clone(), item.clone());
            if seen.before.get(&item.item) != Some(&row) {
                inner.store.put_board_item(&row)?;
            }
        }
        Ok(())
    }

    fn import_track(
        &self,
        inner: &mut Inner,
        at: Timestamp,
        board: &BoardRef,
        seen: &Seen<'_>,
        mut track: Track,
    ) -> Result<(), StoreError> {
        let items: Vec<&GitHubItem> = track.links.iter().filter_map(|l| l.item.github()).collect();
        let Some(column) = seen.newest_change(&track, &items) else {
            return Ok(());
        };
        let mut moves = Vec::new();
        for item in items {
            let on_board = seen.now.get(item).map(|found| found.status);
            let rewrite = match seen.entries.get(item) {
                Some(entry) if live(entry) => entry.column != column,
                // 諦めた待ち。GitHub がもう同じ列なら消し、違えば送り直す。
                Some(entry) if on_board == Some(Some(column)) => {
                    inner.store.finish_outbox(entry)?;
                    false
                }
                // 書き込みを止めている間は、取り込みから新しい書き直しを積まない。
                _ if !self.github_projects_write => false,
                Some(_) => true,
                // Project に入っていない項目は足さない。
                None => on_board.is_some_and(|status| status != Some(column)),
            };
            if rewrite {
                moves.push(BoardMove {
                    board: board.clone(),
                    item: item.clone(),
                    column,
                });
            }
        }
        let mut events = Vec::new();
        if track.column != column {
            let before = track.column;
            track.column = column;
            // GitHub Projects で Done から出したのも、手の判断として見直しで戻さない。
            super::tracks::mark_manual_move(before, &mut track);
            track.updated_at = at;
            events = batch(inner, at, vec![DeckEvent::TrackUpdated(track)])?;
        }
        if events.is_empty() && moves.is_empty() {
            return Ok(());
        }
        let count = events.len();
        let rev = inner.store.write(
            at,
            StoreWrite {
                events,
                moves,
                response: None,
            },
        )?;
        self.publish(inner, rev, count)
    }

    /// 取得と書き込みの失敗を、取得元の状態にして配る。
    fn report_boards(&self, inner: &mut Inner) -> Result<(), StoreError> {
        if inner.sources.len() <= SOURCE {
            return Ok(());
        }
        let outbox = inner.store.outbox()?;
        let held_writes = (!self.github_projects_write).then(|| count(outbox.len()));
        // 書き込みを止めている間は、前に残った書き込みの失敗を出さない。件数に含まれる。
        let mut failed = outbox
            .iter()
            .filter(|entry| self.github_projects_write && entry.last_error.is_some());
        let write = failed.next().map(|entry| {
            let end = if live(entry) {
                ""
            } else {
                "、再試行をやめた"
            };
            let others = match failed.count() {
                0 => String::new(),
                count => format!("。ほか {count} 件"),
            };
            format!(
                "{} の列を書けない（{}回失敗{end}{others}）: {}",
                entry.item,
                entry.attempts,
                entry.last_error.as_deref().unwrap_or_default()
            )
        });
        let message = write.or_else(|| inner.board_fetch.error.clone());
        let next = SourceStatus {
            source: inner.sources[SOURCE].source,
            state: match (&message, inner.board_fetch.at) {
                (Some(_), _) => FetchState::Failed,
                (None, Some(_)) => FetchState::Ok,
                (None, None) => FetchState::NotFetched,
            },
            last_success_at: inner.board_fetch.at,
            message,
            held_writes,
        };
        let before = &inner.sources[SOURCE];
        let changed = before.state != next.state
            || before.message != next.message
            || before.held_writes != next.held_writes;
        inner.sources[SOURCE] = next.clone();
        if changed {
            self.record(inner, self.clock.now(), DeckEvent::SourceUpdated(next))?;
        }
        Ok(())
    }

    /// Issue・PR・CI が変わったかを条件付きリクエストで調べ、変わっていれば作業を取り直す。
    /// 取り直しは `REFRESH_MIN_SECS` より詰めない。
    pub fn poll_github_changes(&self) -> Result<(), StoreError> {
        let heads: Vec<_> = lock(&self.inner)
            .store
            .state()?
            .works
            .into_iter()
            .filter_map(|work| {
                let pr = work.pr?;
                let open = matches!(pr.state, PrState::Draft | PrState::Open);
                Some((work.work.repo, pr.head_sha.filter(|_| open)?))
            })
            .collect();
        match self.board_reader.poll_changes(&heads) {
            Ok(true) => self.works_changed.store(true, Ordering::SeqCst),
            Ok(false) => {}
            // 定期の全件の取得が残るので、取得元の状態にはしない。
            Err(error) => eprintln!("deck-service: GitHub の変化を調べられない: {error}"),
        }
        if !self.works_changed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut fetched_at = lock(&self.works_fetched_at);
        if fetched_at.is_none_or(|at| at.secs_until(self.clock.now()) >= REFRESH_MIN_SECS) {
            self.works_changed.store(false, Ordering::SeqCst);
            self.fetch_works_locked(&mut fetched_at)?;
        }
        Ok(())
    }
}

mod triage;

#[cfg(test)]
mod tests;
