//! Issue と PR の全件を、ページごとに読んで覚えておく。件数が増えても、毎回読むのは変わった分だけにする。
//!
//! - **初めて：** 更新の新しい順に、最後のページまで読む。途中で失敗したら、次の回は続きから読む。
//! - **次から：** 新しい順に読み、前に読み終えた所に届いたら止める（ふつうは1ページ）。
//! - **読み直し：** 更新時刻が動かない変化（ラベルの名前の変更など）も入るように、[`REREAD_EVERY`] ごとに
//!   全件を [`REREAD_PAGES`] ページずつ読み直す。
//!
//! 1ページごとに `gh` を1回呼ぶ。`gh` の `--limit` や `--paginate` で一度に読むと、件数が増えたときに全部で
//! 1回の時間切れに当たり、どこまで読んだかも残らない。
//!
//! 読めなかった回は、この回に読んだ件だけを「今の値」とする（[`Listing::current`]）。覚えている古い値で、受け取る側が
//! ほかの道で知った新しい値を戻さないため。

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use deck_api::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::{GraphQl, gh_json};
use crate::{CommandRunner, SourceError};

/// 前に読み終えた所より、この秒数だけ古い分まで読む。GitHub の一覧に、更新が少し遅れて出ることがあるため。
const OVERLAP_SECS: i64 = 600;
const REREAD_EVERY: Duration = Duration::from_secs(3600);
/// 読み直しで1回に読むページ数。1回の取得を長くしないため。
const REREAD_PAGES: usize = 10;
/// 1ページの件数。GitHub が返せる上限。
const PAGE: u32 = 100;
/// 失敗したページを読み直すときの、1ページの件数。応答が大きすぎて失敗するページを通るため。
const SMALL_PAGE: u32 = 20;
/// 全件を読む位置を、1ページも進まずにこの回数の回を失敗したら捨てて、初めから読む（位置が無効になったのかもしれないので）。
const MISSES_BEFORE_RESTART: u32 = 3;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

impl PageInfo {
    /// `after` の次に読む位置。同じ所を指していたら、終わらなくなるので失敗にする。
    pub(crate) fn next(self, after: Option<&str>) -> Result<Option<String>, SourceError> {
        if !self.has_next_page {
            return Ok(None);
        }
        match self.end_cursor {
            Some(next) if Some(next.as_str()) != after => Ok(Some(next)),
            _ => Err(SourceError::Failed(
                "GitHub の一覧の次のページの位置を読めない".into(),
            )),
        }
    }
}

/// GraphQL の一覧を1ページ読む。`args` は問い合わせと変数で、続きの位置は `$endCursor` に渡す。
pub(crate) fn read_page<T: DeserializeOwned>(
    runner: &(impl CommandRunner + ?Sized),
    args: &[&str],
    after: Option<&str>,
) -> Result<T, SourceError> {
    let cursor = after.map(|after| format!("endCursor={after}"));
    let mut all = vec!["api", "graphql"];
    all.extend(args);
    if let Some(cursor) = &cursor {
        all.extend(["-f", cursor]);
    }
    Ok(gh_json::<GraphQl<T>>(runner, &all)?.data)
}

/// 一覧の1件。
pub(super) trait Listed {
    /// GitHub から消える（消す・移す）ことがあるか。PR は消えず、一時でも外すと Issue の PR が替わるので `false`。
    const CAN_VANISH: bool;

    fn number(&self) -> u32;
    fn updated_at(&self) -> &str;
}

/// 読んだ1ページ。
pub(super) struct Page<T> {
    pub items: Vec<T>,
    /// 続きの位置。最後のページなら `None`。
    pub next: Option<String>,
}

/// 続きの位置と件数を受け取り、1ページを読む。
pub(super) trait Read<T>: Fn(Option<&str>, u32) -> Result<Page<T>, SourceError> {}

impl<T, F: Fn(Option<&str>, u32) -> Result<Page<T>, SourceError>> Read<T> for F {}

/// 覚えたページの、いちばん新しい更新、いちばん古い更新（UNIX 秒）と、続きの位置。
struct Kept {
    newest: Option<i64>,
    oldest: Option<i64>,
    next: Option<String>,
}

/// 覚えている一覧。
#[derive(Debug)]
pub(super) struct Listing<T> {
    items: BTreeMap<u32, T>,
    /// ここまでの更新は読み終えた時刻（UNIX 秒）。
    newest: Option<i64>,
    /// 前に読んだあとの変化を、この回に読み終えたか。
    caught_up: bool,
    /// この回に読んだ番号。
    round: HashSet<u32>,
    /// この回は、小さいページで読むか。
    small: bool,
    /// 全件を読み終えたことがあるか。
    complete: bool,
    /// 前に全件を読み終えた時刻。
    read_at: Option<Instant>,
    /// 全件を読んでいる途中なら、次に読む位置。
    resume: Option<String>,
    /// 今の全件の読み取りで見た番号。
    seen: HashSet<u32>,
    /// 全件の読み取りが、1ページも進まずに続けて失敗した回数。
    misses: u32,
}

impl<T> Default for Listing<T> {
    fn default() -> Self {
        Self {
            items: BTreeMap::new(),
            newest: None,
            caught_up: false,
            round: HashSet::new(),
            small: false,
            complete: false,
            read_at: None,
            resume: None,
            seen: HashSet::new(),
            misses: 0,
        }
    }
}

/// 1ページを読む。失敗したら小さいページで1度だけ読み直し、通ったら `small` を立てて、そのあとも小さく読む。
fn read_or_retry<T>(
    read: &impl Read<T>,
    after: Option<&str>,
    small: &mut bool,
) -> Result<Page<T>, SourceError> {
    if *small {
        return read(after, SMALL_PAGE);
    }
    match read(after, PAGE) {
        Err(SourceError::Failed(_)) => {
            let page = read(after, SMALL_PAGE)?;
            *small = true;
            Ok(page)
        }
        page => page,
    }
}

impl<T: Listed> Listing<T> {
    /// 全件を読み終えたことがあるか。`false` の間は、まだ読んでいない件がある。
    pub fn is_complete(&self) -> bool {
        self.complete
    }

    /// 覚えている全部。番号の新しい順。
    pub fn items(&self) -> impl Iterator<Item = &T> {
        self.items.values().rev()
    }

    /// 覚えている値が、今の値といえるもの。変化を読めなかった回は、この回に読んだ件だけ。
    pub fn current(&self) -> impl Iterator<Item = &T> {
        self.items().filter(|item| self.is_current(item.number()))
    }

    pub fn is_current(&self, number: u32) -> bool {
        self.caught_up || self.round.contains(&number)
    }

    /// 前に読んだあとの変化を読む。全件を読み終えていなければ、続きを最後まで読む。失敗しても、
    /// 読めた分は覚えている。
    pub fn catch_up(&mut self, read: &impl Read<T>) -> Result<(), SourceError> {
        self.round.clear();
        self.small = false;
        self.caught_up = false;
        if let Some(newest) = self.newest {
            self.read_changes(read, newest)?;
        }
        self.caught_up = true;
        if self.complete {
            return Ok(());
        }
        self.read_whole(read, usize::MAX)
    }

    /// 時期が来ていれば、全件の読み直しを少し進める。
    pub fn reread(&mut self, read: &impl Read<T>) -> Result<(), SourceError> {
        if self.read_at.is_some_and(|at| at.elapsed() < REREAD_EVERY) {
            return Ok(());
        }
        self.read_whole(read, REREAD_PAGES)
    }

    /// 新しい順に、`newest` の少し前まで読む。
    fn read_changes(&mut self, read: &impl Read<T>, newest: i64) -> Result<(), SourceError> {
        let mut top = newest;
        let mut after = None;
        loop {
            let page = read_or_retry(read, after.as_deref(), &mut self.small)?;
            let kept = self.keep(page)?;
            top = top.max(kept.newest.unwrap_or(top));
            after = kept.next;
            if after.is_none() {
                // 最後のページまで読んだので、全件を読んだのと同じ。
                self.seen.clone_from(&self.round);
                self.finish();
                break;
            }
            if kept.oldest.is_some_and(|at| at < newest - OVERLAP_SECS) {
                break;
            }
        }
        self.newest = Some(top);
        Ok(())
    }

    /// 全件を、途中ならその続きから、`pages` ページまで読む。
    fn read_whole(&mut self, read: &impl Read<T>, pages: usize) -> Result<(), SourceError> {
        if self.resume.is_none() {
            self.seen.clone_from(&self.round);
        }
        for _ in 0..pages {
            let page = read_or_retry(read, self.resume.as_deref(), &mut self.small);
            let kept = match page.and_then(|page| self.keep(page)) {
                Ok(kept) => kept,
                Err(error) => {
                    self.misses += 1;
                    if self.misses == MISSES_BEFORE_RESTART {
                        self.misses = 0;
                        self.resume = None;
                    }
                    return Err(error);
                }
            };
            self.misses = 0;
            // 初めのページのあとに変わった分は、次の回に新しい順の頭から読む。
            self.newest = self.newest.or(kept.newest);
            self.resume = kept.next;
            if self.resume.is_none() {
                self.finish();
                break;
            }
        }
        Ok(())
    }

    /// 全件を読み終えた。
    fn finish(&mut self) {
        self.complete = true;
        self.resume = None;
        self.read_at = Some(Instant::now());
        // 1件もなければ、次は初めの1件から読む。
        self.newest.get_or_insert(0);
        // 1度も出なかった件は、GitHub から消えている。読んでいる間に変わって順番の動いた件も外れるが、次の回に
        // 変化として読む。
        let seen = std::mem::take(&mut self.seen);
        if T::CAN_VANISH {
            self.items.retain(|number, _| seen.contains(number));
        }
    }

    fn keep(&mut self, page: Page<T>) -> Result<Kept, SourceError> {
        let mut times = Vec::with_capacity(page.items.len());
        for item in &page.items {
            let at = Timestamp::parse_rfc3339(item.updated_at()).map_err(|error| {
                SourceError::Failed(format!("#{} の更新時刻を読めない: {error}", item.number()))
            })?;
            times.push(at.unix_secs());
        }
        for item in page.items {
            self.round.insert(item.number());
            self.seen.insert(item.number());
            self.items.insert(item.number(), item);
        }
        Ok(Kept {
            newest: times.iter().copied().max(),
            oldest: times.iter().copied().min(),
            next: page.next,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct Item(u32, String, &'static str);

    impl Listed for Item {
        const CAN_VANISH: bool = true;

        fn number(&self) -> u32 {
            self.0
        }

        fn updated_at(&self) -> &str {
            &self.1
        }
    }

    fn item(number: u32, secs: i64, text: &'static str) -> Item {
        let at = Timestamp::from_unix_secs(1_796_083_200 + secs).unwrap();
        Item(number, at.to_string(), text)
    }

    /// 渡した件を新しい順に2件ずつ返し、読んだ位置を `reads` に足す。
    fn pages<'a>(
        items: &'a [Item],
        reads: &'a RefCell<Vec<Option<String>>>,
    ) -> impl Read<Item> + 'a {
        move |after: Option<&str>, _| {
            reads.borrow_mut().push(after.map(str::to_owned));
            let mut sorted = items.to_vec();
            sorted.sort_by(|a, b| b.1.cmp(&a.1));
            let start = after.map_or(0, |after| after.parse::<usize>().unwrap());
            let end = (start + 2).min(items.len());
            Ok(Page {
                items: sorted[start..end].to_vec(),
                next: (end < items.len()).then(|| end.to_string()),
            })
        }
    }

    fn texts(listing: &Listing<Item>) -> Vec<&'static str> {
        listing.items().map(|item| item.2).collect()
    }

    /// 前に読み終えた所より少し前まで読むので、遅れて一覧に出た更新も入る。
    #[test]
    fn a_change_that_shows_up_late_is_still_read() {
        let reads = RefCell::default();
        let mut listing = Listing::default();
        let mut items: Vec<Item> = (0..8)
            .map(|n| item(n, i64::from(n) * 1000, "old"))
            .collect();
        listing.catch_up(&pages(&items, &reads)).unwrap();
        assert!(listing.is_complete());
        reads.take();
        // 読み終えた 7000 秒より前の時刻の更新。
        items[0] = item(0, 6900, "late");
        listing.catch_up(&pages(&items, &reads)).unwrap();
        assert_eq!(texts(&listing).last(), Some(&"late"));
        // 6400 秒より古い件の入ったページで止まる。
        assert_eq!(reads.take().len(), 2);
    }

    #[test]
    fn the_first_item_of_an_empty_list_is_read() {
        let reads = RefCell::default();
        let mut listing = Listing::default();
        listing.catch_up(&pages(&[], &reads)).unwrap();
        listing
            .catch_up(&pages(&[item(1, 0, "first")], &reads))
            .unwrap();
        assert_eq!(texts(&listing), ["first"]);
    }

    /// 更新時刻の動かない変化は、時期が来たら全件を読み直して入れる。
    #[test]
    fn a_change_without_a_new_time_is_read_by_the_reread() {
        let reads = RefCell::default();
        let mut listing = Listing::default();
        let mut items: Vec<Item> = (0..30)
            .map(|n| item(n, i64::from(n) * 1000, "old"))
            .collect();
        listing.catch_up(&pages(&items, &reads)).unwrap();
        items[0].2 = "new";
        reads.take();
        listing.reread(&pages(&items, &reads)).unwrap();
        assert!(reads.take().is_empty(), "まだ時期ではない");
        // 前に読み終えたのが、ずっと前だったことにする。
        listing.read_at = None;
        listing.reread(&pages(&items, &reads)).unwrap();
        assert_eq!(reads.take().len(), REREAD_PAGES);
        assert_eq!(texts(&listing).last(), Some(&"old"));
        listing.reread(&pages(&items, &reads)).unwrap();
        assert_eq!(reads.take()[0].as_deref(), Some("20"), "続きから読む");
        assert_eq!(texts(&listing).last(), Some(&"new"));
        assert!(listing.read_at.is_some());
    }

    /// 続きの位置が無効になっても、続けて失敗したら初めから読み直す。
    #[test]
    fn a_dead_position_starts_the_reading_over() {
        let reads = RefCell::default();
        let mut listing = Listing::default();
        let items: Vec<Item> = (0..6).map(|n| item(n, i64::from(n) * 1000, "x")).collect();
        let whole = pages(&items, &reads);
        let dead = |after: Option<&str>, first: u32| match after {
            Some(_) => Err(SourceError::Failed("位置がない".into())),
            None => whole(None, first),
        };
        for _ in 0..MISSES_BEFORE_RESTART {
            assert!(listing.catch_up(&dead).is_err());
            assert_eq!((listing.items().count(), listing.is_complete()), (2, false));
        }
        reads.take();
        listing.catch_up(&whole).unwrap();
        assert_eq!((listing.items().count(), listing.is_complete()), (6, true));
        // 新しい順の1ページと、初めからの3ページ。
        assert_eq!(reads.take().len(), 4);
    }

    /// 大きいページがいつも失敗しても、小さいページで通る。
    #[test]
    fn a_page_too_large_to_answer_is_read_in_small_pages() {
        let items: Vec<Item> = (0..6).map(|n| item(n, i64::from(n) * 1000, "x")).collect();
        let reads = RefCell::default();
        let whole = pages(&items, &reads);
        let failed = RefCell::new(0);
        let heavy = |after: Option<&str>, first: u32| match after {
            Some(_) if first > SMALL_PAGE => {
                *failed.borrow_mut() += 1;
                Err(SourceError::Failed("HTTP 502".into()))
            }
            _ => whole(after, first),
        };
        let mut listing = Listing::default();
        listing.catch_up(&heavy).unwrap();
        // 1度失敗したら、その回は小さく読み続ける。
        assert_eq!(failed.take(), 1);
        assert!(listing.is_complete());
        assert_eq!(listing.current().count(), 6);
    }

    /// 毎回どこかで失敗しても、進んでいる限り、読んだ位置を捨てない。
    #[test]
    fn the_reading_ends_even_when_every_round_fails_somewhere() {
        let items: Vec<Item> = (0..20).map(|n| item(n, i64::from(n) * 1000, "x")).collect();
        let reads = RefCell::default();
        let whole = pages(&items, &reads);
        let mut listing = Listing::default();
        let mut rounds = 0;
        while !listing.is_complete() {
            rounds += 1;
            assert!(rounds < 20, "読み終わらない");
            let left = RefCell::new(3);
            let flaky = |after: Option<&str>, first: u32| match left.replace_with(|left| *left - 1)
            {
                1.. => whole(after, first),
                _ => Err(SourceError::Failed("HTTP 502".into())),
            };
            let _ = listing.catch_up(&flaky);
        }
        assert_eq!(listing.items().count(), 20);
    }

    /// 変化を読めなかった回は、覚えている古い値を今の値としない。
    #[test]
    fn only_what_was_read_is_current_when_the_changes_cannot_be_read() {
        let reads = RefCell::default();
        let mut listing = Listing::default();
        let mut items: Vec<Item> = (0..6)
            .map(|n| item(n, i64::from(n) * 1000, "old"))
            .collect();
        listing.catch_up(&pages(&items, &reads)).unwrap();
        assert_eq!(listing.current().count(), 6);
        let down =
            |_: Option<&str>, _: u32| Err::<Page<Item>, _>(SourceError::Failed("HTTP 502".into()));
        assert!(listing.catch_up(&down).is_err());
        assert_eq!((listing.current().count(), listing.items().count()), (0, 6));
        for n in 0..4 {
            items[n as usize] = item(n, 9000 + i64::from(n), "new");
        }
        let whole = pages(&items, &reads);
        let halfway = |after: Option<&str>, first: u32| match after {
            Some(_) => down(None, first),
            None => whole(None, first),
        };
        assert!(listing.catch_up(&halfway).is_err());
        let current: Vec<_> = listing.current().map(|item| (item.0, item.2)).collect();
        assert_eq!(current, [(3, "new"), (2, "new")]);
        listing.catch_up(&whole).unwrap();
        assert_eq!(texts(&listing), ["old", "old", "new", "new", "new", "new"]);
    }

    /// GitHub から消えた件は、全件を読み直したら忘れる。
    #[test]
    fn an_item_that_vanished_is_forgotten_by_the_reread() {
        let reads = RefCell::default();
        let mut listing = Listing::default();
        let mut items: Vec<Item> = (0..8).map(|n| item(n, i64::from(n) * 1000, "x")).collect();
        listing.catch_up(&pages(&items, &reads)).unwrap();
        items.remove(1);
        listing.catch_up(&pages(&items, &reads)).unwrap();
        assert_eq!(listing.items().count(), 8);
        listing.read_at = None;
        listing.reread(&pages(&items, &reads)).unwrap();
        assert!(listing.items().all(|item| item.0 != 1));
        assert_eq!(listing.items().count(), 7);
    }

    #[test]
    fn a_page_that_points_at_itself_is_an_error() {
        let info = |cursor: Option<&str>| PageInfo {
            has_next_page: true,
            end_cursor: cursor.map(str::to_owned),
        };
        assert_eq!(
            info(Some("b")).next(Some("a")).unwrap().as_deref(),
            Some("b")
        );
        assert!(info(Some("a")).next(Some("a")).is_err());
        assert!(info(None).next(None).is_err());
    }
}
