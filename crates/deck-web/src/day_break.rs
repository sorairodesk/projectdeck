//! 会話の日付の区切り。並んだ発言の間で日付が変わる位置に、区切りの見出しを入れる。
//!
//! 日付は端末の時間帯で決める。どの日付になるかは呼ぶ側が関数で渡す（ブラウザでは
//! `js_sys::Date`、試験では決まった時差）ので、ここはブラウザなしで試験できる。
//! 区切りは表示だけのもので、発言の並びや中身は変えない。

/// 端末の時間帯での暦の日付。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalDate {
    pub year: i32,
    /// 1〜12。
    pub month: u32,
    /// 1〜31。
    pub day: u32,
    /// 曜日。0 が日曜（`Date.prototype.getDay` と同じ）。
    pub weekday: u32,
}

/// 区切りを入れた並びの1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dated<T, K> {
    /// 日付の区切り。直後の項目からこの日付になる。
    Day(K),
    Item(T),
}

/// 区切りを入れた並びの、`For` で使う鍵。
///
/// 区切りは直後の項目の鍵を添えて見分ける。日付が前後に並んでも鍵が重ならず、
/// 前の発言を読み込んで区切りの位置が動いても、発言の行は作り直さない。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DatedKey<R, K> {
    Day(K, R),
    Item(R),
}

/// 日付が変わる位置に区切りを入れる。最初の項目の前にも区切りを置く。
///
/// `date_of` が `None` を返す項目（時刻のないもの）は区切りを生まず、日付の比べ先も変えない。
/// 次に時刻のある項目が来たら、その前の時刻のある項目と比べる。
pub fn with_day_breaks<T, K: PartialEq + Clone>(
    items: impl IntoIterator<Item = T>,
    date_of: impl Fn(&T) -> Option<K>,
) -> Vec<Dated<T, K>> {
    let mut out = Vec::new();
    let mut current: Option<K> = None;
    for item in items {
        if let Some(date) = date_of(&item)
            && current.as_ref() != Some(&date)
        {
            out.push(Dated::Day(date.clone()));
            current = Some(date);
        }
        out.push(Dated::Item(item));
    }
    out
}

/// 区切りを入れた並びに、`For` で使う鍵を付ける。区切りの鍵には直後の項目の鍵を使う。
pub fn keyed<T, K: Clone, R: Clone>(
    entries: Vec<Dated<T, K>>,
    key_of: impl Fn(&T) -> R,
) -> Vec<(DatedKey<R, K>, Dated<T, K>)> {
    // 後ろから見て、直後の項目の鍵を持っておく。
    let mut next: Option<R> = None;
    let mut out: Vec<_> = entries
        .into_iter()
        .rev()
        .filter_map(|entry| {
            let key = match &entry {
                Dated::Item(item) => {
                    let key = key_of(item);
                    next = Some(key.clone());
                    DatedKey::Item(key)
                }
                // 区切りは必ず項目の前に入れるので、直後の項目がある。
                Dated::Day(date) => DatedKey::Day(date.clone(), next.clone()?),
            };
            Some((key, entry))
        })
        .collect();
    out.reverse();
    out
}

/// 区切りの見出し。`12月11日（金）` の形で、今年でなければ年を付ける。
pub fn day_label(date: LocalDate, this_year: i32) -> String {
    const WEEKDAYS: [&str; 7] = ["日", "月", "火", "水", "木", "金", "土"];
    let weekday = WEEKDAYS[(date.weekday % 7) as usize];
    let day = format!("{}月{}日（{weekday}）", date.month, date.day);
    if date.year == this_year {
        day
    } else {
        format!("{}年{day}", date.year)
    }
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;

    /// 日本の時間帯（UTC+9）での日の通し番号。試験のための日付の関数。
    fn jst_day(at: &Timestamp) -> Option<i64> {
        Some((at.unix_secs() + 9 * 3600).div_euclid(86_400))
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    /// 2026-12-10T14:00:00Z（日本では 12/10 23:00）。
    const LATE: i64 = 1_796_911_200;

    fn days<T, K>(entries: &[Dated<T, K>]) -> Vec<bool> {
        entries.iter().map(|e| matches!(e, Dated::Day(_))).collect()
    }

    #[test]
    fn puts_a_break_before_the_first_item() {
        let entries = with_day_breaks(vec![at(LATE)], jst_day);
        assert_eq!(days(&entries), [true, false]);
    }

    #[test]
    fn no_break_within_the_same_day() {
        let entries = with_day_breaks(vec![at(LATE), at(LATE + 60), at(LATE + 3000)], jst_day);
        assert_eq!(days(&entries), [true, false, false, false]);
    }

    #[test]
    fn breaks_where_the_local_date_changes() {
        // UTC では同じ 12/10 でも、日本では 23:00 と翌 0:30 で日付が変わる。
        let entries = with_day_breaks(vec![at(LATE), at(LATE + 5400)], jst_day);
        assert_eq!(days(&entries), [true, false, true, false]);
        let Dated::Day(first) = entries[0] else {
            panic!("先頭は区切り");
        };
        let Dated::Day(second) = entries[2] else {
            panic!("3つ目は区切り");
        };
        assert_eq!(second, first + 1);
    }

    #[test]
    fn items_without_time_neither_break_nor_reset() {
        let items = vec![Some(at(LATE)), None, Some(at(LATE + 60)), None];
        let entries = with_day_breaks(items, |x| x.as_ref().and_then(jst_day));
        assert_eq!(days(&entries), [true, false, false, false, false]);

        // 時刻のない項目が先頭なら、区切りは最初の時刻のある項目の前に入る。
        let items = vec![None, Some(at(LATE)), None, Some(at(LATE + 5400))];
        let entries = with_day_breaks(items, |x| x.as_ref().and_then(jst_day));
        assert_eq!(days(&entries), [false, true, false, false, true, false]);
    }

    #[test]
    fn empty_gives_nothing() {
        let entries = with_day_breaks(Vec::<Timestamp>::new(), jst_day);
        assert!(entries.is_empty());
    }

    #[test]
    fn break_key_carries_the_next_item_key() {
        let items = vec![(1, at(LATE)), (2, at(LATE + 5400)), (3, at(LATE + 5460))];
        let entries = with_day_breaks(items, |(_, t)| jst_day(t));
        let keys: Vec<_> = keyed(entries, |(seq, _)| *seq)
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        let day = jst_day(&at(LATE)).unwrap();
        assert_eq!(
            keys,
            [
                DatedKey::Day(day, 1),
                DatedKey::Item(1),
                DatedKey::Day(day + 1, 2),
                DatedKey::Item(2),
                DatedKey::Item(3),
            ]
        );
    }

    #[test]
    fn break_keys_stay_unique_when_dates_go_back() {
        // 並びは seq の順なので、日付が前に戻ることがある（12/10 → 12/11 → 12/10）。
        let items = vec![(1, at(LATE)), (2, at(LATE + 5400)), (3, at(LATE))];
        let entries = with_day_breaks(items, |(_, t)| jst_day(t));
        let keys: Vec<_> = keyed(entries, |(seq, _)| *seq)
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        let unique: std::collections::HashSet<_> = keys.iter().collect();
        assert_eq!(unique.len(), keys.len());
        assert_eq!(
            keys.iter()
                .filter(|k| matches!(k, DatedKey::Day(..)))
                .count(),
            3
        );
    }

    #[test]
    fn prepending_older_items_keeps_the_keys_of_the_rows_already_shown() {
        let key_list = |items: Vec<(i32, Timestamp)>| -> Vec<DatedKey<i32, i64>> {
            keyed(with_day_breaks(items, |(_, t)| jst_day(t)), |(seq, _)| *seq)
                .into_iter()
                .map(|(key, _)| key)
                .collect()
        };
        let shown = vec![(2, at(LATE + 60)), (3, at(LATE + 5400))];
        let before = key_list(shown.clone());
        let mut with_older = vec![(1, at(LATE))];
        with_older.extend(shown);
        let after = key_list(with_older);
        // 先頭の区切りだけが新しい発言の前へ移り、ほかの鍵はそのまま残る。
        assert_eq!(&before[1..], &after[2..]);
        assert_eq!(after[0], DatedKey::Day(jst_day(&at(LATE)).unwrap(), 1));
    }

    #[test]
    fn label_omits_the_year_only_for_this_year() {
        let date = LocalDate {
            year: 2026,
            month: 12,
            day: 11,
            weekday: 5,
        };
        assert_eq!(day_label(date, 2026), "12月11日（金）");
        assert_eq!(day_label(date, 2027), "2026年12月11日（金）");
        let sunday = LocalDate {
            year: 2027,
            month: 1,
            day: 3,
            weekday: 0,
        };
        assert_eq!(day_label(sunday, 2026), "2027年1月3日（日）");
    }
}
