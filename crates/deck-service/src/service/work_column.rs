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

use std::collections::HashMap;

use deck_api::{Column, GitHubItem, Rev, Track, WorkSummary};
use deck_store::StoreError;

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
        let item = GitHubItem::new(work.work.repo.clone(), work.work.issue);
        work.column = self.0.get(&item).copied().unwrap_or(Column::Idea);
    }
}

/// 出来事を続けて送る間に使い回す [`WorkColumns`]。版が進んだときだけ読み直すので、一度にたくさんの
/// 作業が変わっても、保存の全体を読むのは1回で済む。
#[derive(Debug, Default)]
pub(crate) struct HeldWorkColumns(Option<(Rev, WorkColumns)>);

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
