//! 検索の質の画面（#218）。ブラウザなしで試せる部分。
//!
//! サービスの集計（`GET /v2/search-stats`）は「今からさかのぼる日数」しか取れないので、直近 N 日と
//! 直近 2N 日の2回を取り、数（検索・0件・開いた）を引いて「その前の N 日」を出す。数は足し引きできるが、
//! 開いた順位の中央値はできないので、前の期間とは比べない。率はサービスと同じ [`review_rate`] で
//! 丸める（四捨五入の %）。
//!
//! 0件率は下がるほど、開いた率は上がるほど良い。比べる印は、両方の期間に検索が
//! [`MIN_SEARCHES`] 回以上あるときだけ付ける（少ないと1回で大きく動くため）。

use deck_api::{SearchStats, SearchSurface, SearchSurfaceStats, review_rate, search_log_paths};

/// 比べる日数の選択肢。2倍がサービスの残す日数（90 日）に収まるもの。
pub const DAY_CHOICES: [u32; 2] = [7, 30];
/// 開いたときの日数。
pub const DEFAULT_DAYS: u32 = 7;
/// 前の期間と比べる印を付けるのに要る、各期間の検索の数。
pub const MIN_SEARCHES: u32 = 10;
/// 印を付ける差（%の点）。これより小さい動きは「変わらない」とする。
pub const MIN_CHANGE_POINTS: u32 = 5;

/// 集計を取るパス。
pub fn api_path(days: u32) -> String {
    format!("{}?days={days}", search_log_paths::SEARCH_STATS)
}

/// 前の期間と比べた動き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trend {
    Better,
    Worse,
    Same,
    /// 検索が少なくて比べられない。
    Unknown,
}

impl Trend {
    pub const fn text(self) -> &'static str {
        match self {
            Trend::Better => "良くなった",
            Trend::Worse => "悪くなった",
            Trend::Same => "変わらない",
            Trend::Unknown => "",
        }
    }

    pub const fn class(self) -> &'static str {
        match self {
            Trend::Better => "search-trend better",
            Trend::Worse => "search-trend worse",
            Trend::Same | Trend::Unknown => "search-trend",
        }
    }
}

/// 検索・0件・開いたの数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub searches: u32,
    pub zero_hits: u32,
    pub opened: u32,
}

impl Counts {
    fn of(stats: &SearchSurfaceStats) -> Self {
        Counts {
            searches: stats.searches,
            zero_hits: stats.zero_hits,
            opened: stats.opened,
        }
    }

    /// 0件率（%）。
    pub fn zero_hit_rate(self) -> Option<u32> {
        review_rate(self.zero_hits, self.searches)
    }

    /// 開いた率（%、1件以上出た検索のうち）。
    pub fn opened_rate(self) -> Option<u32> {
        review_rate(self.opened, self.searches.saturating_sub(self.zero_hits))
    }
}

/// 場所1つの行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceRow {
    pub surface: SearchSurface,
    pub label: &'static str,
    pub now: Counts,
    pub before: Counts,
    /// 開いた順位の中央値（直近の期間）。
    pub rank_median: Option<u32>,
    pub zero_trend: Trend,
    /// 結果を開けない場所（ターミナル）は `None`。
    pub opened_trend: Option<Trend>,
}

/// 直近 N 日（`recent`）と直近 2N 日（`wider`）の集計から、場所ごとの行を作る。並びは
/// [`SearchSurface::ALL`] の順で、どちらの期間にも検索がない場所は省く。
pub fn rows(recent: &SearchStats, wider: &SearchStats) -> Vec<SurfaceRow> {
    SearchSurface::ALL
        .into_iter()
        .filter_map(|surface| {
            let find = |stats: &SearchStats| {
                stats
                    .surfaces
                    .iter()
                    .find(|s| s.surface == surface)
                    .map(Counts::of)
                    .unwrap_or_default()
            };
            let now = find(recent);
            let all = find(wider);
            // 2回の取得のあいだに増えた分で、前の期間が負にならないようにする。
            let before = Counts {
                searches: all.searches.saturating_sub(now.searches),
                zero_hits: all.zero_hits.saturating_sub(now.zero_hits),
                opened: all.opened.saturating_sub(now.opened),
            };
            if now.searches == 0 && before.searches == 0 {
                return None;
            }
            let comparable = now.searches >= MIN_SEARCHES && before.searches >= MIN_SEARCHES;
            let zero_trend = trend(
                comparable,
                now.zero_hit_rate(),
                before.zero_hit_rate(),
                false,
            );
            let opened_trend = surface
                .opens()
                .then(|| trend(comparable, now.opened_rate(), before.opened_rate(), true));
            let rank_median = recent
                .surfaces
                .iter()
                .find(|s| s.surface == surface)
                .and_then(|s| s.open_rank_median);
            Some(SurfaceRow {
                surface,
                label: surface.label(),
                now,
                before,
                rank_median,
                zero_trend,
                opened_trend,
            })
        })
        .collect()
}

/// 率の動き。`higher_is_better` は開いた率なら `true`。
fn trend(comparable: bool, now: Option<u32>, before: Option<u32>, higher_is_better: bool) -> Trend {
    let (true, Some(now), Some(before)) = (comparable, now, before) else {
        return Trend::Unknown;
    };
    if now.abs_diff(before) < MIN_CHANGE_POINTS {
        return Trend::Same;
    }
    if (now > before) == higher_is_better {
        Trend::Better
    } else {
        Trend::Worse
    }
}

/// 率の表示。数がなければ「—」。
pub fn rate_text(rate: Option<u32>) -> String {
    rate.map_or_else(|| "—".to_owned(), |rate| format!("{rate}%"))
}

/// 画面の一番上の1行。
pub fn summary(rows: &[SurfaceRow], days: u32) -> String {
    let searches: u32 = rows.iter().map(|r| r.now.searches).sum();
    if searches == 0 {
        return format!("直近 {days} 日の検索の記録はありません。");
    }
    let zero: u32 = rows.iter().map(|r| r.now.zero_hits).sum();
    let worse = rows
        .iter()
        .filter(|r| r.zero_trend == Trend::Worse || r.opened_trend == Some(Trend::Worse))
        .count();
    let mut text = format!(
        "直近 {days} 日に {searches} 回探し、{zero} 回は 0 件でした（0件率 {}）。",
        rate_text(review_rate(zero, searches))
    );
    if worse > 0 {
        text.push_str(&format!(
            " その前の {days} 日より悪くなった場所が {worse} つあります。"
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn surface(
        surface: SearchSurface,
        searches: u32,
        zero_hits: u32,
        opened: u32,
    ) -> SearchSurfaceStats {
        SearchSurfaceStats {
            surface,
            searches,
            zero_hits,
            opened,
            zero_hit_rate: review_rate(zero_hits, searches),
            opened_rate: surface
                .opens()
                .then(|| review_rate(opened, searches - zero_hits))
                .flatten(),
            open_rank_median: (opened > 0).then_some(2),
        }
    }

    fn stats(surfaces: Vec<SearchSurfaceStats>) -> SearchStats {
        SearchStats {
            since: at(0),
            until: at(1),
            surfaces,
            zero_hit_queries: Vec::new(),
            unopened_queries: Vec::new(),
        }
    }

    #[test]
    fn the_earlier_period_is_the_wider_one_minus_the_recent_one() {
        // 直近：20 回・0件 2・開いた 12。直近 2 倍：50 回・0件 10・開いた 20。
        let recent = stats(vec![surface(SearchSurface::Find, 20, 2, 12)]);
        let wider = stats(vec![surface(SearchSurface::Find, 50, 10, 20)]);
        let rows = rows(&recent, &wider);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(
            row.before,
            Counts {
                searches: 30,
                zero_hits: 8,
                opened: 8
            }
        );
        // 0件率 10% ← 27%、開いた率 67% ← 36%：どちらも良くなった
        assert_eq!(row.now.zero_hit_rate(), Some(10));
        assert_eq!(row.before.zero_hit_rate(), Some(27));
        assert_eq!(row.now.opened_rate(), Some(67));
        assert_eq!(row.before.opened_rate(), Some(36));
        assert_eq!(row.zero_trend, Trend::Better);
        assert_eq!(row.opened_trend, Some(Trend::Better));
        assert_eq!(row.rank_median, Some(2));
        // サービスと同じ丸めになる
        assert_eq!(row.now.zero_hit_rate(), recent.surfaces[0].zero_hit_rate);
        assert_eq!(row.now.opened_rate(), recent.surfaces[0].opened_rate);
    }

    #[test]
    fn few_searches_and_small_moves_are_not_marked() {
        let recent = stats(vec![surface(SearchSurface::Vault, 5, 5, 0)]);
        let wider = stats(vec![surface(SearchSurface::Vault, 10, 5, 3)]);
        assert_eq!(rows(&recent, &wider)[0].zero_trend, Trend::Unknown);
        let recent = stats(vec![surface(SearchSurface::Vault, 20, 4, 10)]);
        let wider = stats(vec![surface(SearchSurface::Vault, 40, 7, 20)]);
        let row = &rows(&recent, &wider)[0];
        // 20% と 15%：差が 5 点なので印を付ける。開いた率は 63% と 63%
        assert_eq!(row.zero_trend, Trend::Worse);
        assert_eq!(row.opened_trend, Some(Trend::Same));
    }

    #[test]
    fn the_terminal_has_no_opened_trend_and_empty_places_are_left_out() {
        let recent = stats(vec![surface(SearchSurface::Terminal, 12, 1, 0)]);
        let wider = stats(vec![surface(SearchSurface::Terminal, 30, 3, 0)]);
        let rows = rows(&recent, &wider);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].opened_trend, None);
        assert_eq!(rows[0].label, "ターミナルの横断検索");
        assert!(super::rows(&stats(vec![]), &stats(vec![])).is_empty());
    }

    #[test]
    fn summary_counts_the_recent_period() {
        let recent = stats(vec![
            surface(SearchSurface::Find, 20, 2, 12),
            surface(SearchSurface::Palette, 10, 3, 5),
        ]);
        let wider = stats(vec![
            surface(SearchSurface::Find, 40, 4, 24),
            surface(SearchSurface::Palette, 30, 3, 15),
        ]);
        let rows = rows(&recent, &wider);
        assert_eq!(
            summary(&rows, 7),
            "直近 7 日に 30 回探し、5 回は 0 件でした（0件率 17%）。 その前の 7 日より悪くなった場所が 1 つあります。"
        );
        assert_eq!(summary(&[], 30), "直近 30 日の検索の記録はありません。");
        assert_eq!(api_path(7), "/v2/search-stats?days=7");
        assert_eq!(rate_text(None), "—");
    }
}
