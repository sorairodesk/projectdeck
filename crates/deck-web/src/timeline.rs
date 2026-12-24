//! 全体の流れ（企画をまたぐ出来事の時系列）の行の持ち方。取った分と、ストリームで届いた分を
//! 版の降順の1つの並びにする。行の文と、どの作業の出来事かはサービスの値をそのまま使う。
//!
//! ブラウザにも通信にも依存しないので、native の試験で確かめる。

use crate::sort::SmallSort;
use deck_api::{Rev, StateRoute, TimelineEntry, TimelinePage};

/// 1回に取る件数。
pub const PAGE_SIZE: u32 = 50;

/// `GET /v2/timeline` のパス。`before` があれば、その版より前を取る。
pub fn api_path(before: Option<Rev>) -> String {
    let path = StateRoute::ListTimeline.path();
    match before {
        Some(before) => format!("{path}?before={}&limit={PAGE_SIZE}", before.0),
        None => format!("{path}?limit={PAGE_SIZE}"),
    }
}

/// ストリームで届いた行。全体を取り直すと途中が抜けるので、世代を進めて空にする。
#[derive(Debug, Clone, Default)]
pub struct Live {
    /// 全体を取るたびに増える。0 はまだ一度も取れていない。
    pub generation: u32,
    pub entries: Vec<TimelineEntry>,
}

impl Live {
    pub fn restart(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entries.clear();
    }
}

/// 画面に並べる行。
#[derive(Debug, Clone)]
pub struct Timeline {
    /// 版の降順（新しいものが先頭）。同じ版は1件だけ。
    entries: Vec<TimelineEntry>,
    has_more: bool,
}

impl Timeline {
    /// 最初のページ。
    pub fn new(page: TimelinePage) -> Self {
        let mut timeline = Self {
            entries: Vec::new(),
            has_more: page.has_more,
        };
        timeline.merge(&page.entries);
        timeline
    }

    pub fn entries(&self) -> &[TimelineEntry] {
        &self.entries
    }

    /// 画面に並べる順。出す時刻の新しい順にし、同じ時刻は版の新しい順にする。版の順のままだと、
    /// 出来事の時刻と記録した順がずれたとき（取り込んだ出来事など）、時刻が上下して見える（#339）。
    pub fn by_time(&self) -> Vec<TimelineEntry> {
        let mut entries = self.entries.clone();
        entries.small_sort_by(|a, b| b.at.cmp(&a.at).then(b.rev.cmp(&a.rev)));
        entries
    }

    /// 新しいものから `count` 件。チャットの右の欄に並べる分。
    pub fn latest(&self, count: usize) -> &[TimelineEntry] {
        &self.entries[..count.min(self.entries.len())]
    }

    /// さらに前の行があるか。
    pub fn has_more(&self) -> bool {
        self.has_more
    }

    /// いちばん古い行の版。前のページは、これより前を取る。
    pub fn oldest(&self) -> Option<Rev> {
        self.entries.last().map(|entry| entry.rev)
    }

    /// まだない行を、版の順の位置に入れる。
    pub fn merge(&mut self, entries: &[TimelineEntry]) {
        for entry in entries {
            if let Err(at) = self
                .entries
                .binary_search_by(|have| entry.rev.cmp(&have.rev))
            {
                self.entries.insert(at, entry.clone());
            }
        }
    }

    /// 前のページを足す。
    pub fn append_older(&mut self, page: TimelinePage) {
        self.has_more = page.has_more;
        self.merge(&page.entries);
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{TimelineKind, Timestamp};

    use super::*;

    fn entry(rev: i64) -> TimelineEntry {
        TimelineEntry {
            rev: Rev(rev),
            at: Timestamp::from_unix_secs(rev).unwrap(),
            kind: TimelineKind::ColumnChanged,
            summary: format!("行 {rev}"),
            work: None,
            session: None,
        }
    }

    fn page(revs: &[i64], has_more: bool) -> TimelinePage {
        TimelinePage {
            entries: revs.iter().copied().map(entry).collect(),
            has_more,
        }
    }

    fn revs(timeline: &Timeline) -> Vec<i64> {
        timeline.entries().iter().map(|e| e.rev.0).collect()
    }

    #[test]
    fn live_entries_go_to_the_top_and_are_not_doubled() {
        let mut timeline = Timeline::new(page(&[9, 7], true));
        timeline.merge(&[entry(9), entry(11), entry(12)]);
        assert_eq!(revs(&timeline), [12, 11, 9, 7]);
        // 届いた行は、前のページの起点と続きの有無を変えない。
        assert_eq!(timeline.oldest(), Some(Rev(7)));
        assert!(timeline.has_more());
    }

    #[test]
    fn by_time_orders_by_the_shown_time_then_by_rev() {
        // 版 5 の行は、版 6・7 より前の時刻（取り込んだ出来事など）。
        let mut early = entry(5);
        early.at = Timestamp::from_unix_secs(1).unwrap();
        let mut same = entry(8);
        same.at = Timestamp::from_unix_secs(7).unwrap();
        let mut timeline = Timeline::new(page(&[7, 6], false));
        timeline.merge(&[early, same]);
        let order: Vec<_> = timeline.by_time().iter().map(|e| e.rev.0).collect();
        assert_eq!(order, [8, 7, 6, 5]);
        // 読み足しの起点は版のまま。
        assert_eq!(timeline.oldest(), Some(Rev(5)));
    }

    #[test]
    fn latest_takes_the_newest_rows_only() {
        let timeline = Timeline::new(page(&[3, 9, 7], false));
        let latest: Vec<i64> = timeline.latest(2).iter().map(|e| e.rev.0).collect();
        assert_eq!(latest, [9, 7]);
        assert_eq!(timeline.latest(10).len(), 3);
    }

    #[test]
    fn older_pages_go_to_the_bottom_and_decide_whether_more_exist() {
        let mut timeline = Timeline::new(page(&[9, 7], true));
        timeline.append_older(page(&[5, 3], false));
        assert_eq!(revs(&timeline), [9, 7, 5, 3]);
        assert_eq!(timeline.oldest(), Some(Rev(3)));
        assert!(!timeline.has_more());
    }

    #[test]
    fn an_empty_first_page_still_takes_live_entries() {
        let mut timeline = Timeline::new(page(&[], false));
        assert_eq!(timeline.oldest(), None);
        timeline.merge(&[entry(2)]);
        assert_eq!(revs(&timeline), [2]);
    }

    #[test]
    fn restarting_drops_the_live_entries_and_advances_the_generation() {
        let mut live = Live::default();
        live.restart();
        live.entries.push(entry(1));
        live.restart();
        assert_eq!(live.generation, 2);
        assert!(live.entries.is_empty());
    }

    #[test]
    fn the_path_carries_the_cursor() {
        assert_eq!(api_path(None), "/v2/timeline?limit=50");
        assert_eq!(api_path(Some(Rev(7))), "/v2/timeline?before=7&limit=50");
    }
}
