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
//! GitHub から消えた（移した）Issue は、ここでは消さない。受け取る側も、一覧に出なくなった作業を残す。

use std::collections::BTreeMap;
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
    fn number(&self) -> u32;
    fn updated_at(&self) -> &str;
}

/// 読んだ1ページ。
pub(super) struct Page<T> {
    pub items: Vec<T>,
    /// 続きの位置。最後のページなら `None`。
    pub next: Option<String>,
}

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
    /// 全件を読み終えたことがあるか。
    complete: bool,
    /// 全件を読んでいる途中なら、次に読む位置。
    resume: Option<String>,
    /// 前に全件を読み終えた時刻。
    read_at: Option<Instant>,
}

impl<T> Default for Listing<T> {
    fn default() -> Self {
        Self {
            items: BTreeMap::new(),
            newest: None,
            complete: false,
            resume: None,
            read_at: None,
        }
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

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 前に読んだあとの変化を読む。全件を読み終えていなければ、続きを最後まで読む。失敗しても、
    /// 読めた分は覚えている。
    pub fn catch_up(
        &mut self,
        read: &impl Fn(Option<&str>) -> Result<Page<T>, SourceError>,
    ) -> Result<(), SourceError> {
        if let Some(newest) = self.newest {
            let mut top = newest;
            let mut after = None;
            loop {
                let kept = self.keep(read(after.as_deref())?)?;
                top = top.max(kept.newest.unwrap_or(top));
                after = kept.next;
                if after.is_none() {
                    // 最後のページまで読んだので、全件を読んだのと同じ。
                    self.finish();
                    break;
                }
                if kept.oldest.is_some_and(|at| at < newest - OVERLAP_SECS) {
                    break;
                }
            }
            self.newest = Some(top);
        }
        if self.complete {
            return Ok(());
        }
        self.read_all(read, usize::MAX)
    }

    /// 時期が来ていれば、全件の読み直しを少し進める。
    pub fn reread(
        &mut self,
        read: &impl Fn(Option<&str>) -> Result<Page<T>, SourceError>,
    ) -> Result<(), SourceError> {
        let due = self.read_at.is_none_or(|at| at.elapsed() >= REREAD_EVERY);
        if !due {
            return Ok(());
        }
        self.read_all(read, REREAD_PAGES)
    }

    /// 全件を、途中ならその続きから、`pages` ページまで読む。
    fn read_all(
        &mut self,
        read: &impl Fn(Option<&str>) -> Result<Page<T>, SourceError>,
        pages: usize,
    ) -> Result<(), SourceError> {
        // 続きの1枚目から読めなければ、位置が無効になったのかもしれないので、次の回は初めから読む。
        let mut after = self.resume.take();
        for _ in 0..pages {
            let kept = self.keep(read(after.as_deref())?)?;
            // 初めのページのあとに変わった分は、次の回に新しい順の頭から読む。
            self.newest = self.newest.or(kept.newest);
            after = kept.next;
            if after.is_none() {
                self.finish();
                return Ok(());
            }
            self.resume.clone_from(&after);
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
    ) -> impl Fn(Option<&str>) -> Result<Page<Item>, SourceError> + 'a {
        move |after| {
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

    /// 続きの位置が無効になっても、次の回に初めから読み直す。
    #[test]
    fn a_dead_position_starts_the_reading_over() {
        let reads = RefCell::default();
        let mut listing = Listing::default();
        let items: Vec<Item> = (0..6).map(|n| item(n, i64::from(n) * 1000, "x")).collect();
        let whole = pages(&items, &reads);
        let dead = |after: Option<&str>| match after {
            Some(_) => Err(SourceError::Failed("位置がない".into())),
            None => whole(None),
        };
        assert!(listing.catch_up(&dead).is_err());
        assert!(listing.catch_up(&dead).is_err());
        assert_eq!((listing.items().count(), listing.is_complete()), (2, false));
        reads.take();
        listing.catch_up(&whole).unwrap();
        assert_eq!((listing.items().count(), listing.is_complete()), (6, true));
        // 新しい順の1ページと、初めからの3ページ。
        assert_eq!(reads.take().len(), 4);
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
