//! GitHub Projects との同期。Deck の列の変更（outbox）を送り、Project の Status を読んで Deck の写しに
//! そろえる。元のデータは deck-store の Track で、GitHub Projects はその写し（`docs/github.md`）。
//!
//! - GitHub の Status は Track の列を動かさない。Status を Todo にしただけで実装の許可にならない
//!   ようにするため（#299）。列が変わるのは Deck の操作と、Issue の close・PR のマージなどの事実
//!   （作業の取得から `tracks/done.rs` が動かす）だけ。
//! - GitHub で Status が変わり、Track の列と違えば、Deck の値で書き直す。ただし GitHub が Done の
//!   ときは書き直さない。GitHub の「閉じたら Done」の自動化と、Deck が close を取得するまでの間で
//!   揺れないため。初めて見た項目は覚えるだけにし、Deck の記録を作り直しても GitHub を上書きしない。
//! - 送信と読み取りは `board_sync` のロックで1つずつにする。Status を取得している間に待ちを送り
//!   終え、古い値と比べることがないようにするため。GitHub を呼ぶ間は `inner` を取らない。
//! - 送れなければ間隔を倍に延ばして再試行し、[`OUTBOX_MAX_ATTEMPTS`] 回で諦める。諦めた待ちは
//!   `last_error` を持ったまま残り、[`GIVEN_UP_RETRY_SECS`] たったら積み直す。もう書くことがなければ
//!   （GitHub が同じ列か Done、書き直す先の Track がない）消す。
//! - 送り終えていない（諦めていない）待ちがある項目には触らない。その間は `board_items` も書き換えない。
//! - `github_projects_write` が `false` なら列は送らず、書き直しも積まない。送っていない件数は取得元の
//!   `held_writes` に出す。
//! - 「採用」ラベルは、`github_adopted_label_write` が `true` なら看板を止めていても書く（#775）。
//!   看板は読み書きしないので、項目が見つからなくても書ける。書けた待ちはラベルだけ済みにし、列は
//!   残す。看板への書き込みを戻せば、残った列を送る。

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use deck_api::{Column, DeckEvent, FetchState, GitHubItem, PrState, SourceStatus, Timestamp};
use deck_sources::{GitHubBoard, ProjectItem};
use deck_store::{
    BoardItem, BoardMove, BoardRef, OUTBOX_MAX_ATTEMPTS, OutboxEntry, StoreError, StoreWrite,
};

use super::{Inner, REFRESH_MIN_SECS, Service, lock};

/// 1回目の再試行までの秒数。失敗のたびに倍にし、[`RETRY_MAX_SECS`] で止める。
const RETRY_FIRST_SECS: i64 = 30;
const RETRY_MAX_SECS: i64 = 3_600;
/// 諦めた待ちを積み直すまでの、`next_at` からの秒数。諦めた待ちの `next_at` は最後の失敗の
/// [`RETRY_MAX_SECS`] あとなので、最後の失敗から1日になる。
const GIVEN_UP_RETRY_SECS: i64 = 86_400 - RETRY_MAX_SECS;
/// `Inner::sources` の中の GitHub Projects の位置。Project の設定がなければ、この要素はない。
pub(super) const SOURCE: usize = 2;

/// Status を読んだ Project を次に読むまでの、項目 100 件あたりの秒数。変わった分だけを読めず、100 件で GraphQL の
/// 1 点を使うので、項目が増えたら間を空けて、使う点数を1時間に 600 点までにする。
const REST_SECS_PER_100_ITEMS: usize = 6;

/// GitHub Projects の取得の状態。
#[derive(Debug, Default)]
pub(super) struct BoardFetch {
    /// Project ごとの、次に読んでよい時刻（UNIX 秒）。
    next: HashMap<BoardRef, i64>,
    /// 前回、読む時期の来た Project の Status をすべて取得できた時刻。
    at: Option<Timestamp>,
    /// 直前の取得か、利用枠の確認の失敗。
    error: Option<String>,
    /// `error` が利用枠の確認の失敗か。
    no_quota: bool,
}

/// `attempts` 回失敗した待ちがもう一度失敗したときに、次に送るまでの秒数。
fn retry_after(attempts: u32) -> i64 {
    (RETRY_FIRST_SECS << attempts.min(7)).min(RETRY_MAX_SECS)
}

pub(super) fn live(entry: &OutboxEntry) -> bool {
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

/// Project の1つ分の、前に見た値と送る待ち。
struct Seen {
    before: HashMap<GitHubItem, BoardItem>,
    entries: HashMap<GitHubItem, OutboxEntry>,
}

/// Deck で Track の列を変えたときに、つないだ Issue の採用のラベルをどうするか（[`BoardMove::label`]）。
/// `before` は変える前の列で、新しい Track なら `None`。
///
/// - 採用・未着手から先（Todo、作業中、Preview）なら付ける。Deck で上げたことが承認なので。
/// - 採用から Idea へ戻したときだけ外す。もとから Idea の Track（GitHub で人が付けたラベルが残る、
///   復旧の手がかり）には触らない。
/// - Done では触らない。
pub(super) fn adopted_label(before: Option<Column>, after: Column) -> Option<bool> {
    match after {
        Column::Todo | Column::InProgress | Column::Preview => Some(true),
        Column::Idea => before.filter(|c| *c != Column::Idea).map(|_| false),
        Column::Done => None,
    }
}

/// 諦めた待ちを、もう一度積んでよいか。諦めてから [`GIVEN_UP_RETRY_SECS`] たったら積み直す。
/// 諦めたままにすると、看板に足す項目（`triage`）は利用者が手を出せないので、ずっと足されないため。
pub(super) fn retry_given_up(entry: &OutboxEntry, now: Timestamp) -> bool {
    !live(entry) && now.unix_secs() >= entry.next_at.unix_secs() + GIVEN_UP_RETRY_SECS
}

impl Service {
    /// 「採用」ラベルを書くか（設定の `github_adopted_label_write`）を、看板への書き込みと別に決める。
    /// 起動のときに1回だけ呼ぶ。
    pub fn set_adopted_label_write(&self, write: bool) {
        let _ = self.adopted_label_write.set(write);
    }

    fn writes_labels(&self) -> bool {
        self.adopted_label_write
            .get()
            .copied()
            .unwrap_or(self.github_projects_write)
    }

    /// 看板には書かず、「採用」ラベルだけを書く。
    fn only_labels(&self) -> bool {
        self.writes_labels() && !self.github_projects_write
    }

    /// 今送る待ち。看板への書き込みを止めていれば、ラベルを書く待ちだけ。
    fn due_moves(&self, inner: &mut Inner, now: Timestamp) -> Result<Vec<OutboxEntry>, StoreError> {
        let entries = inner.store.outbox()?;
        let on_time = |e: &OutboxEntry| live(e) && e.next_at.unix_secs() <= now.unix_secs();
        if !self.only_labels() {
            return Ok(entries.into_iter().filter(on_time).collect());
        }
        // 諦めた待ちは、看板の取得（`import_board`）が積み直すのを待たず、時期が来たらここで送る。
        // 看板を読めなくてもラベルを書けるようにするため。
        let (due, given_up): (Vec<_>, Vec<_>) = entries
            .into_iter()
            .filter(|e| e.label.is_some() && (on_time(e) || retry_given_up(e, now)))
            .partition(live);
        if given_up.is_empty() {
            return Ok(due);
        }
        let tracks = inner.store.state()?.tracks;
        let linked = |item: &GitHubItem| {
            let mut open = tracks.iter().filter(|t| t.archived_at.is_none());
            open.any(|t| t.links.iter().any(|l| l.item.github() == Some(item)))
        };
        let mut due = due;
        for entry in given_up {
            if linked(&entry.item) {
                due.push(entry);
            } else {
                // つなぐ Track がもうない。列もラベルも書く先がない。
                inner.store.finish_outbox(&entry)?;
            }
        }
        Ok(due)
    }

    /// 期限の来た列の変更を GitHub Projects へ、「採用」ラベルを Issue へ送る。どちらも止めていれば、
    /// 件数を配るだけにする。
    pub fn send_board_moves(&self) -> Result<(), StoreError> {
        let _sync = lock(&self.board_sync);
        let (columns, labels) = (self.github_projects_write, self.writes_labels());
        if !columns && !labels {
            return self.report_boards(&mut lock(&self.inner));
        }
        let due = self.due_moves(&mut lock(&self.inner), self.clock.now())?;
        if due.is_empty() {
            // 書く先のない待ちを消していれば、失敗の知らせと件数を直す。
            return match self.only_labels() {
                true => self.report_boards(&mut lock(&self.inner)),
                false => Ok(()),
            };
        }
        // 利用枠がない間は送らず、失敗の回数にも数えない。
        if let Err(error) = self.board_reader.check_quota() {
            let mut inner = lock(&self.inner);
            inner.board_fetch.error = Some(error.to_string());
            inner.board_fetch.no_quota = true;
            return self.report_boards(&mut inner);
        }
        let label = self.pickup_label();
        for entry in due {
            // 看板を止めていれば `None`。
            let sent = columns.then(|| {
                let board = github_board(&entry.board);
                self.board_writer
                    .set_column(&board, &entry.item, entry.column)
            });
            // ラベルは列を書けたあとに書く。ラベルを書けなくても列は写し、ラベルだけを再試行する。
            let labeled = match (&sent, entry.label.filter(|_| labels)) {
                (None | Some(Ok(_)), Some(present)) => self
                    .board_writer
                    .set_label(&entry.item, &label, present)
                    .map_err(|error| format!("採用のラベルを書けない: {error}")),
                _ => Ok(()),
            };
            let now = self.clock.now();
            let next = now.unix_secs() + retry_after(entry.attempts);
            let next = Timestamp::from_unix_secs(next).unwrap_or(now);
            let mut inner = lock(&self.inner);
            match (sent, labeled) {
                (None, Ok(())) => {
                    inner.store.settle_outbox_label(&entry)?;
                }
                (None, Err(error)) => {
                    inner.store.retry_outbox(&entry, next, &error)?;
                }
                (Some(Ok(written)), labeled) => {
                    inner
                        .store
                        .put_board_item(&board_item(entry.board.clone(), written))?;
                    match labeled {
                        Ok(()) => inner.store.finish_outbox(&entry)?,
                        Err(error) => inner.store.retry_outbox(&entry, next, &error)?,
                    };
                }
                (Some(Err(error)), _) => {
                    inner.store.retry_outbox(&entry, next, &error.to_string())?;
                }
            }
        }
        self.report_boards(&mut lock(&self.inner))
    }

    /// 企画の GitHub Projects の Status を取得して覚え、Track の列と違う項目を Deck の値で書き直す。
    pub fn fetch_boards(&self) -> Result<(), StoreError> {
        if self.boards.is_empty() {
            return Ok(());
        }
        let _sync = lock(&self.board_sync);
        let mut boards: Vec<&BoardRef> = self.boards.values().collect();
        boards.sort_by_key(|board| (board.owner(), board.number()));
        boards.dedup();
        let started = self.clock.now().unix_secs();
        // 利用枠が切れていれば、戻ったことをすぐ伝えられるように、間を空けない（切れている間は読まない）。
        let next = {
            let inner = lock(&self.inner);
            (!inner.board_fetch.no_quota).then(|| inner.board_fetch.next.clone())
        };
        if let Some(next) = next {
            boards.retain(|board| next.get(board).is_none_or(|next| started >= *next));
            if boards.is_empty() {
                return Ok(());
            }
        }
        let mut error = self.board_reader.check_quota().err();
        let no_quota = error.is_some();
        let mut fetched = Vec::new();
        if error.is_none() {
            for board in boards {
                match self.board_reader.fetch_items(&github_board(board)) {
                    Ok(items) => fetched.push((board, items)),
                    Err(failed) => {
                        // 休ませずに、次の回にまた読む。
                        lock(&self.inner).board_fetch.next.remove(board);
                        error = Some(failed);
                    }
                }
            }
        }
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        for (board, items) in &fetched {
            let rest = items.len() / 100 * REST_SECS_PER_100_ITEMS;
            let rest = i64::try_from(rest).unwrap_or(i64::MAX);
            // 定期の処理の間隔と合うように、読み始めた時刻から数える。
            let next = started.saturating_add(rest);
            inner.board_fetch.next.insert((*board).clone(), next);
            self.import_board(&mut inner, now, board, items)?;
        }
        if error.is_none() {
            inner.board_fetch.at = Some(now);
        }
        inner.board_fetch.no_quota = no_quota;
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
        };
        let state = inner.store.state()?;
        // 項目ごとの書き直す列。保存は1つの項目を2つの Track に入れないが、もし列のそろわない
        // Track が同じ項目を持っていたら `None` にし、交互に書き直し続けないようにする。
        let mut targets: HashMap<&GitHubItem, Option<Column>> = HashMap::new();
        let tracks = state
            .tracks
            .iter()
            .filter(|t| self.boards.get(&t.project) == Some(board) && t.archived_at.is_none());
        for track in tracks {
            for item in track.links.iter().filter_map(|l| l.item.github()) {
                targets
                    .entry(item)
                    .and_modify(|column| {
                        if *column != Some(track.column) {
                            *column = None;
                        }
                    })
                    .or_insert(Some(track.column));
            }
        }
        let mut moves = Vec::new();
        for found in items {
            let item = &found.item;
            let entry = seen.entries.get(item);
            if entry.is_some_and(live) {
                continue;
            }
            let target = targets.get(item).copied().flatten();
            let differs = target.is_some_and(|column| found.status != Some(column));
            let done = found.status == Some(Column::Done);
            let due = match entry {
                // 諦めた待ちは、時期が来たら積み直す。
                Some(entry) => retry_given_up(entry, at),
                // 前に見た値から変わったときだけ書き直す。初めて見た項目は覚えるだけにする。Deck の
                // 記録を作り直したとき、GitHub に残る列（復旧の手がかり）を上書きしないため。
                None => seen
                    .before
                    .get(item)
                    .is_some_and(|before| before.status != found.status),
            };
            // 諦めた待ちがラベルを書くなら、列が同じでも積み直す（ラベルは積み直しで引き継ぐ）。
            let label = entry.is_some_and(|entry| entry.label.is_some());
            // 看板を止めている間は、看板の Status を見て待ちを消さない。ラベルは `due_moves` が送り直す。
            let kept = label && self.only_labels();
            match (target, entry) {
                (Some(column), _)
                    if self.github_projects_write && (differs || label) && !done && due =>
                {
                    moves.push(BoardMove {
                        board: board.clone(),
                        item: item.clone(),
                        column,
                        label: None,
                    });
                }
                // 諦めた待ちで、もう書くことがない（同じ列でラベルもない、Done、書き直す先がない）なら消す。
                (_, Some(entry)) if target.is_none() || (done && !kept) || (!differs && !label) => {
                    inner.store.finish_outbox(entry)?;
                }
                _ => {}
            }
        }
        if !moves.is_empty() {
            let rev = inner.store.write(
                at,
                StoreWrite {
                    events: Vec::new(),
                    moves,
                    response: None,

                    ..StoreWrite::default()
                },
            )?;
            self.publish(inner, rev, 0)?;
        }
        // 書き直しを積んだあとで、見た値を覚える。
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

    /// 取得と書き込みの失敗を、取得元の状態にして配る。
    fn report_boards(&self, inner: &mut Inner) -> Result<(), StoreError> {
        if inner.sources.len() <= SOURCE {
            return Ok(());
        }
        let outbox = inner.store.outbox()?;
        let held_writes = (!self.github_projects_write).then(|| count(outbox.len()));
        // 書き込みを止めている間は、前に残った書き込みの失敗を出さない。件数に含まれる。ラベルだけを書く
        // ときは、ラベルを書く待ちの失敗を出す。
        let only_labels = self.only_labels();
        let mut failed = outbox.iter().filter(|entry| {
            entry.last_error.is_some()
                && (self.github_projects_write || (only_labels && entry.label.is_some()))
        });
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
                "{} へ書けない（{}回失敗{end}{others}）: {}",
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
        let removed = self.removed_projects();
        let heads: Vec<_> = lock(&self.inner)
            .store
            .state()?
            .works
            .into_iter()
            .filter(|work| !removed.contains(&work.work.project))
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

mod drift;
mod triage;

#[cfg(test)]
pub(super) mod tests;
