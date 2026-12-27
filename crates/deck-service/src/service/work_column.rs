//! 画面と bot に出す作業の列（#775）。
//!
//! 保存している作業の列（[`WorkSummary::column`]）は GitHub の看板の Status の写しで、列を決めるのは
//! Deck の Track。外へ出すときだけ、つないだ Track の列に置き換える。保存している値は変えない。閉じたかの
//! 判断（`tracks/done.rs`）と看板の書き込み（`board_sync.rs`）は、保存の値をそのまま読む。
//!
//! 出す列の決まり：
//!
//! 1. 閉じた Issue は Done。取得元は閉じた Issue だけを Done にするので、保存の値が Done なら閉じている。
//! 2. つないだ、しまっていない Track があれば、その Track の列。
//! 3. なければ Idea。
//!
//! 出口は、状態の全体（[`Service::snapshot`]）、作業の詳細（[`Service::work_detail`]）、進捗
//! （`progress.rs`）、流れの出来事（`WorkUpdated`、`http/state.rs`）。Track の列だけが動いたときに
//! `WorkUpdated` は流れないので、Web は `TrackUpdated` を当てるときに作業の列もそろえる
//! （deck-web の `deck.rs`）。

use std::cell::OnceCell;
use std::collections::HashMap;

use deck_api::{
    Column, DeckEvent, GitHubItem, Rev, TimelineEntry, TimelineKind, Timestamp, Track, TrackId,
    WorkRef, WorkSummary,
};
use deck_store::{StoreError, StoredState};

use super::{Service, lock};

/// Issue ごとの、つないだ Track の列。
#[derive(Debug, Default)]
pub(crate) struct WorkColumns(HashMap<GitHubItem, Column>);

impl WorkColumns {
    /// `tracks` にはしまった Track が混ざっていてよい（数えない）。
    pub(crate) fn of(tracks: &[Track]) -> Self {
        let mut columns = HashMap::new();
        for track in tracks.iter().filter(|t| t.archived_at.is_none()) {
            for item in track.links.iter().filter_map(|link| link.item.github()) {
                // 1つの Issue は高々1つの Track に入る。
                columns.entry(item.clone()).or_insert(track.column);
            }
        }
        Self(columns)
    }

    /// 出す列に置き換える。
    pub(crate) fn show(&self, work: &mut WorkSummary) {
        if work.column == Column::Done {
            return;
        }
        work.column = self.of_work(work).unwrap_or(Column::Idea);
    }

    /// つないだ、しまっていない Track の列。
    fn of_work(&self, work: &WorkSummary) -> Option<Column> {
        self.0.get(&item_of(work)).copied()
    }
}

fn item_of(work: &WorkSummary) -> GitHubItem {
    GitHubItem::new(work.work.repo.clone(), work.work.issue)
}

/// 出来事を続けて送る間に使い回す [`WorkColumns`]。版が進んだときだけ読み直すので、一度にたくさんの
/// 作業が変わっても、保存の全体を読むのは1回で済む。
#[derive(Debug, Default)]
pub(crate) struct HeldWorkColumns(Option<(Rev, WorkColumns)>);

/// 出来事を記録する前の状態と、それを引く表。作業は1000件まとめて変わることがあるので、読むのも表を作るのも、
/// 1回の記録につき1度だけにする（#2450）。
pub(super) struct Before<'a> {
    state: &'a StoredState,
    /// 一度でも取得した作業。
    fetched: HashMap<&'a WorkRef, &'a WorkSummary>,
    tracks: HashMap<&'a TrackId, &'a Track>,
    columns: OnceCell<WorkColumns>,
}

impl<'a> Before<'a> {
    pub(super) fn of(state: &'a StoredState) -> Self {
        let fetched = state.works.iter().filter(|w| w.updated_at.is_some());
        Self {
            state,
            fetched: fetched.map(|w| (&w.work, w)).collect(),
            tracks: state.tracks.iter().map(|t| (&t.id, t)).collect(),
            columns: OnceCell::new(),
        }
    }

    /// 前の値と比べてよい作業。初めて取得した作業は基準として保存するだけにし、変化として出さない。保存にない
    /// 作業と、旧データから移しただけで一度も取得していない作業（移行は `updated_at` を持たず、GitHub の
    /// 取得は必ず入れる）は `None`。
    pub(super) fn fetched(&self, work: &WorkRef) -> Option<&'a WorkSummary> {
        self.fetched.get(work).copied()
    }

    fn columns(&self) -> &WorkColumns {
        let columns = || WorkColumns::of(&self.state.tracks);
        self.columns.get_or_init(columns)
    }
}

/// 全体の流れの「〜が Todo に移った」の行。
///
/// 列を決めるのは Track なので、Track の列が変わったときに1行出す（つないだ Issue が複数でも1行）。
/// 看板の Status の変化では出さない。Track のない Issue だけは、閉じたか開き直したときに出す。
/// 閉じて Track も Done になるときは、Track の行だけになる。
pub(super) fn moved_line(
    before: &Before<'_>,
    at: Timestamp,
    event: &DeckEvent,
) -> Option<TimelineEntry> {
    let (title, column, work) = match event {
        DeckEvent::TrackUpdated(track) => {
            let old = before.tracks.get(&track.id)?;
            (old.column != track.column).then_some(())?;
            (&track.title, track.column, first_work(before.state, track))
        }
        DeckEvent::WorkUpdated(work) => {
            let old = before.fetched(&work.work)?;
            let columns = before.columns();
            let (mut old, mut new) = (old.clone(), work.clone());
            (columns.of_work(work).is_none()).then_some(())?;
            columns.show(&mut old);
            columns.show(&mut new);
            (old.column != new.column).then_some(())?;
            (&work.title, new.column, Some(work.work.clone()))
        }
        _ => return None,
    };
    let column = match column {
        Column::Idea => "Idea",
        Column::Todo => "Todo",
        Column::InProgress => "WIP",
        Column::Preview => "Preview",
        Column::Done => "Done",
    };
    // `rev` と `at` は保存が上書きする。
    Some(TimelineEntry {
        rev: Rev(0),
        at,
        kind: TimelineKind::ColumnChanged,
        summary: format!("「{title}」が {column} に移った"),
        work,
        session: None,
    })
}

/// Track につないだ Issue のうち、取得した作業にある最初のもの。
fn first_work(state: &StoredState, track: &Track) -> Option<WorkRef> {
    let mut items = track.links.iter().filter_map(|link| link.item.github());
    items.find_map(|item| {
        let same = |w: &&WorkSummary| w.work.issue == item.number() && item_of(w) == *item;
        let mut found = state.works.iter().filter(same);
        let first = found.clone().next();
        let own = found.find(|w| w.work.project == track.project);
        own.or(first).map(|w| w.work.clone())
    })
}

impl Service {
    /// 今の Track の列で、作業を出す列に置き換える。
    pub(crate) fn show_work_column(
        &self,
        held: &mut HeldWorkColumns,
        work: &mut WorkSummary,
    ) -> Result<(), StoreError> {
        if work.column == Column::Done {
            return Ok(());
        }
        let inner = lock(&self.inner);
        // 版は inner を持って進めるので、ここで読む保存と食い違わない。
        let rev = self.rev();
        if held.0.as_ref().is_none_or(|(at, _)| *at != rev) {
            held.0 = Some((rev, WorkColumns::of(&inner.store.state()?.tracks)));
        }
        drop(inner);
        if let Some((_, columns)) = &held.0 {
            columns.show(work);
        }
        Ok(())
    }
}
