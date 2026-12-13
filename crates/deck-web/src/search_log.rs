//! 検索の質の記録（#218）のうち、打ちながら変わる語を1回の検索にまとめるところ（ブラウザなしで試せる）。
//!
//! 画面は語と出た件数が変わるたびに [`SearchTracker::observe`] を呼び、結果を開いたら
//! [`SearchTracker::open`]、画面を離れるときに [`SearchTracker::finish`] を呼ぶ。返ってきた検索
//! （[`SearchEvent`]）を送る。
//!
//! まとめ方（Algolia の数え方に合わせる）：
//! - 打ち足し・打ち消し（新しい語が前の語で始まるか、前の語が新しい語で始まる）は同じ検索。最後の語と件数を残す。
//! - 関係のない語に変えたら、前の検索を「開かずに終えた」として返し、新しい検索を始める。
//! - 語を消して空にしただけでは終えない（打ち直すことが多いので、次の語で決める）。
//! - 開いたら、その検索を「開いた」として返して終える。
//! - 戻ってきたとき（語が残ったまま画面を開き直したとき）は、語を変えるまで数えない（同じ検索を2度数えない）。

use deck_api::{ProjectId, SearchEvent, SearchSurface, normalize_search_query};

/// 1つの画面の、いま続いている検索。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchTracker {
    surface: SearchSurface,
    project: Option<ProjectId>,
    /// 続いている検索の（整えた語、件数）。
    current: Option<(String, u32)>,
    /// 語がこれのあいだは数えない（戻ってきたときの語、または開いたあとの語）。
    resting: Option<String>,
}

fn same_search(a: &str, b: &str) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

impl SearchTracker {
    /// 画面を開いたとき。`initial` は開いた時点で入っている語（戻ってきたとき）。
    pub fn new(surface: SearchSurface, project: Option<ProjectId>, initial: &str) -> Self {
        let initial = normalize_search_query(initial);
        Self {
            surface,
            project,
            current: None,
            resting: (!initial.is_empty()).then_some(initial),
        }
    }

    fn event(&self, query: String, hits: u32, opened: Option<u32>) -> SearchEvent {
        SearchEvent {
            surface: self.surface,
            project: self.project.clone(),
            query,
            hits,
            opened,
        }
    }

    /// 語と出た件数が変わったとき。前の検索が終わったら、それを返す。
    pub fn observe(&mut self, query: &str, hits: u32) -> Option<SearchEvent> {
        let query = normalize_search_query(query);
        if query.is_empty() {
            return None;
        }
        if self.resting.as_deref() == Some(query.as_str()) {
            return None;
        }
        self.resting = None;
        match self.current.take() {
            Some((before, _)) if same_search(&before, &query) => {
                self.current = Some((query, hits));
                None
            }
            before => {
                self.current = Some((query, hits));
                before.map(|(query, hits)| self.event(query, hits, None))
            }
        }
    }

    /// 結果を開いたとき（`rank` は上から 0 始まり）。続いている検索を「開いた」として返す。
    pub fn open(&mut self, rank: usize) -> Option<SearchEvent> {
        let (query, hits) = self.current.take()?;
        let rank = u32::try_from(rank).ok()?.checked_add(1)?;
        self.resting = Some(query.clone());
        Some(self.event(query, hits, Some(rank.min(hits.max(1)))))
    }

    /// 画面を離れるとき。続いている検索を「開かずに終えた」として返す。
    pub fn finish(&mut self) -> Option<SearchEvent> {
        let (query, hits) = self.current.take()?;
        Some(self.event(query, hits, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find() -> SearchTracker {
        SearchTracker::new(SearchSurface::Find, None, "")
    }

    fn pair(event: Option<SearchEvent>) -> Option<(String, u32, Option<u32>)> {
        event.map(|e| (e.query, e.hits, e.opened))
    }

    #[test]
    fn typing_and_backspacing_make_one_search() {
        let mut t = find();
        for (query, hits) in [("d", 9), ("de", 5), ("dec", 0), ("de", 5), ("Deck ", 3)] {
            assert_eq!(t.observe(query, hits), None, "{query}");
        }
        assert_eq!(pair(t.open(1)), Some(("deck".into(), 3, Some(2))));
        assert_eq!(t.finish(), None, "開いたら終わり");
    }

    #[test]
    fn an_unrelated_query_ends_the_search_unopened() {
        let mut t = find();
        t.observe("lane", 0);
        // 空にしただけでは終えない。
        assert_eq!(t.observe("", 0), None);
        assert_eq!(pair(t.observe("merge", 4)), Some(("lane".into(), 0, None)));
        assert_eq!(pair(t.finish()), Some(("merge".into(), 4, None)));
    }

    #[test]
    fn returning_with_the_same_query_is_not_counted_again() {
        let mut t = SearchTracker::new(SearchSurface::Find, None, "deck");
        assert_eq!(t.observe("deck", 3), None);
        assert_eq!(t.finish(), None);
        // 語を変えたら数える。
        t.observe("decks", 1);
        assert_eq!(pair(t.finish()), Some(("decks".into(), 1, None)));
    }

    #[test]
    fn opening_then_seeing_the_same_query_does_not_start_a_new_search() {
        let mut t = SearchTracker::new(SearchSurface::Vault, Some(ProjectId("p".into())), "");
        t.observe("memo", 2);
        let opened = t.open(0).unwrap();
        assert_eq!(opened.project, Some(ProjectId("p".into())));
        assert_eq!(opened.opened, Some(1));
        assert_eq!(t.observe("memo", 2), None);
        assert_eq!(t.finish(), None);
        assert_eq!(t.open(0), None, "続いている検索がなければ何も返さない");
    }
}
