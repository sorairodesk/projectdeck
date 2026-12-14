//! 検索の質の記録（#218 の最初の段、[`deck_api::search_log_paths`]）。
//!
//! 画面が送った検索1回（[`deck_api::SearchEvent`]）を、受け取った時刻を付けて
//! `<data_dir>/search-log.jsonl` に1件1行で足し、メモリにも [`SEARCH_LOG_KEEP_DAYS`] 日分を持つ。
//! 集計（[`deck_api::SearchStats`]）は呼ばれたときにメモリの分から数える。
//!
//! 探した語は利用者の手元のファイルにだけ残す（外には出さない）。起動のときにファイルを読み、
//! [`SEARCH_LOG_KEEP_DAYS`] 日より古い行は読み捨てる。ファイルが [`MAX_BYTES`] を超えたら、古い日を
//! 捨ててメモリの分で書き直す（一時のファイルに書いてから名前を替える）。読めない行は飛ばす
//! （行の形を変えても古い版が止まらないように）。

use std::collections::{HashMap, VecDeque};
use std::io::Write as _;
use std::path::PathBuf;

use deck_api::{
    ApiError, SEARCH_LOG_BATCH_MAX, SEARCH_LOG_KEEP_DAYS, SEARCH_STATS_DAYS, SEARCH_STATS_TOP,
    SearchEvent, SearchLogBatch, SearchQueryCount, SearchStats, SearchStatsQuery, SearchSurface,
    SearchSurfaceStats, Timestamp, normalize_search_query, review_rate,
};
use serde::{Deserialize, Serialize};

use super::{Service, internal, invalid, lock};

/// 記録のファイル（`<data_dir>` の下）。
pub(crate) const SEARCH_LOG_FILE: &str = "search-log.jsonl";

/// メモリに持つ件数の上限。超えたら古い方から捨てる。
const MAX_EVENTS: usize = 100_000;
/// ファイルの大きさの上限（バイト）。超えたら書き直す。
const MAX_BYTES: u64 = 8 << 20;

const DAY_SECS: i64 = 24 * 60 * 60;

/// ファイルの1行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Line {
    /// 受け取った時刻（UNIX 時刻の秒）。
    at: i64,
    surface: SearchSurface,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    query: String,
    hits: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened: Option<u32>,
}

/// 記録。サービスに1つ。
#[derive(Debug, Default)]
pub(crate) struct SearchLog {
    /// `None` はファイルに書かない（試験）。
    file: Option<PathBuf>,
    lines: VecDeque<Line>,
}

fn oldest(now: Timestamp) -> i64 {
    now.unix_secs() - i64::from(SEARCH_LOG_KEEP_DAYS) * DAY_SECS
}

impl SearchLog {
    /// ファイルを読んで開く。ファイルがなければ空で始める。
    pub(crate) fn open(file: PathBuf, now: Timestamp) -> Self {
        let oldest = oldest(now);
        let mut lines: VecDeque<Line> = std::fs::read_to_string(&file)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Line>(line).ok())
            .filter(|line| line.at >= oldest)
            .collect();
        while lines.len() > MAX_EVENTS {
            lines.pop_front();
        }
        Self {
            file: Some(file),
            lines,
        }
    }

    /// 足す。語が空のもの、順位が件数を超えるものは捨てる。足した数を返す。
    fn record(&mut self, events: &[SearchEvent], now: Timestamp) -> std::io::Result<usize> {
        let added: Vec<Line> = events
            .iter()
            .filter_map(|event| {
                let query = normalize_search_query(&event.query);
                let opened = event.opened.filter(|&rank| rank >= 1);
                if query.is_empty() || opened.is_some_and(|rank| rank > event.hits) {
                    return None;
                }
                Some(Line {
                    at: now.unix_secs(),
                    surface: event.surface,
                    project: event.project.as_ref().map(|p| p.0.clone()),
                    query,
                    hits: event.hits,
                    opened,
                })
            })
            .collect();
        if added.is_empty() {
            return Ok(0);
        }
        self.lines.extend(added.iter().cloned());
        while self.lines.len() > MAX_EVENTS {
            self.lines.pop_front();
        }
        let Some(file) = &self.file else {
            return Ok(added.len());
        };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut text = String::new();
        for line in &added {
            text.push_str(&serde_json::to_string(line).map_err(std::io::Error::other)?);
            text.push('\n');
        }
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)?;
        out.write_all(text.as_bytes())?;
        drop(out);
        if std::fs::metadata(file)?.len() > MAX_BYTES {
            self.rewrite(now)?;
        }
        Ok(added.len())
    }

    /// 古い日を捨て、メモリにある分でファイルを書き直す。それでも大きいときは新しい方の半分を残す。
    fn rewrite(&mut self, now: Timestamp) -> std::io::Result<()> {
        let oldest = oldest(now);
        self.lines.retain(|line| line.at >= oldest);
        let mut kept: Vec<String> = Vec::new();
        let mut size = 0u64;
        for line in self.lines.iter().rev() {
            let text = serde_json::to_string(line).map_err(std::io::Error::other)?;
            size += text.len() as u64 + 1;
            if size > MAX_BYTES / 2 {
                break;
            }
            kept.push(text);
        }
        let drop_count = self.lines.len() - kept.len();
        self.lines.drain(..drop_count);
        let Some(file) = &self.file else {
            return Ok(());
        };
        kept.reverse();
        let mut body = kept.join("\n");
        if !body.is_empty() {
            body.push('\n');
        }
        let tmp = file.with_extension("jsonl.tmp");
        std::fs::write(&tmp, &body)?;
        std::fs::rename(&tmp, file)
    }

    /// `since` からの集計。`surface` があればその場所だけ。
    fn stats(
        &self,
        since: Timestamp,
        until: Timestamp,
        surface: Option<SearchSurface>,
    ) -> SearchStats {
        let lines: Vec<&Line> = self
            .lines
            .iter()
            .filter(|line| line.at >= since.unix_secs())
            .filter(|line| surface.is_none_or(|s| s == line.surface))
            .collect();
        let mut surfaces = Vec::new();
        for surface in SearchSurface::ALL {
            let mine: Vec<&&Line> = lines.iter().filter(|l| l.surface == surface).collect();
            if mine.is_empty() {
                continue;
            }
            let searches = count(mine.len());
            let zero_hits = count(mine.iter().filter(|l| l.hits == 0).count());
            let mut ranks: Vec<u32> = mine.iter().filter_map(|l| l.opened).collect();
            ranks.sort_unstable();
            let opened = count(ranks.len());
            surfaces.push(SearchSurfaceStats {
                surface,
                searches,
                zero_hits,
                opened,
                zero_hit_rate: review_rate(zero_hits, searches),
                opened_rate: surface
                    .opens()
                    .then(|| review_rate(opened, searches - zero_hits))
                    .flatten(),
                // 偶数個なら下の方（順位は整数で出す）。
                open_rank_median: ranks.get(ranks.len().saturating_sub(1) / 2).copied(),
            });
        }
        SearchStats {
            since,
            until,
            surfaces,
            zero_hit_queries: top(lines.iter().filter(|l| l.hits == 0)),
            unopened_queries: top(lines
                .iter()
                .filter(|l| l.surface.opens() && l.hits > 0 && l.opened.is_none())),
        }
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// 語ごとの回数を、多い順（同じなら新しい順、語の順、場所の順）に [`SEARCH_STATS_TOP`] まで。
fn top<'a>(lines: impl Iterator<Item = &'a &'a Line>) -> Vec<SearchQueryCount> {
    let mut by_query: HashMap<(SearchSurface, &str), (u32, i64)> = HashMap::new();
    for line in lines {
        let entry = by_query
            .entry((line.surface, line.query.as_str()))
            .or_insert((0, line.at));
        entry.0 += 1;
        entry.1 = entry.1.max(line.at);
    }
    let mut rows: Vec<SearchQueryCount> = by_query
        .into_iter()
        .filter_map(|((surface, query), (count, at))| {
            Some(SearchQueryCount {
                surface,
                query: query.to_owned(),
                count,
                last_at: Timestamp::from_unix_secs(at)?,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then(b.last_at.cmp(&a.last_at))
            .then(a.query.cmp(&b.query))
            .then(a.surface.cmp(&b.surface))
    });
    rows.truncate(SEARCH_STATS_TOP);
    rows
}

impl Service {
    /// 画面が送った検索を残す（`POST /v2/search-log`）。
    pub(crate) fn record_searches(&self, batch: &SearchLogBatch) -> Result<(), ApiError> {
        if batch.events.len() > SEARCH_LOG_BATCH_MAX {
            return Err(invalid(format!(
                "1回に送れる検索は {SEARCH_LOG_BATCH_MAX} 件まで"
            )));
        }
        let now = self.clock.now();
        lock(&self.search_log)
            .record(&batch.events, now)
            .map_err(|error| internal(format!("検索の記録を書けなかった: {error}")))?;
        Ok(())
    }

    /// 検索の質の集計（`GET /v2/search-stats`）。
    pub(crate) fn search_stats(&self, query: &SearchStatsQuery) -> Result<SearchStats, ApiError> {
        let days = query.days.unwrap_or(SEARCH_STATS_DAYS);
        if !(1..=SEARCH_LOG_KEEP_DAYS).contains(&days) {
            return Err(invalid(format!(
                "days は 1 から {SEARCH_LOG_KEEP_DAYS} までにしてください"
            )));
        }
        let until = self.clock.now();
        let since = Timestamp::from_unix_secs(until.unix_secs() - i64::from(days) * DAY_SECS)
            .ok_or_else(|| invalid("期間の始まりを計算できません"))?;
        Ok(lock(&self.search_log).stats(since, until, query.surface))
    }
}

#[cfg(test)]
mod tests {
    use deck_api::ProjectId;

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn event(surface: SearchSurface, query: &str, hits: u32, opened: Option<u32>) -> SearchEvent {
        SearchEvent {
            surface,
            project: None,
            query: query.to_owned(),
            hits,
            opened,
        }
    }

    #[test]
    fn counts_zero_hits_opens_and_the_median_rank() {
        let mut log = SearchLog::default();
        let now = at(100 * DAY_SECS);
        log.record(
            &[
                event(SearchSurface::Find, "deck", 5, Some(1)),
                event(SearchSurface::Find, "Deck ", 5, Some(3)),
                event(SearchSurface::Find, "lane", 2, None),
                event(SearchSurface::Find, "zzz", 0, None),
                event(SearchSurface::Vault, "ZZZ", 0, None),
            ],
            now,
        )
        .unwrap();
        let stats = log.stats(at(0), now, None);
        assert_eq!(stats.surfaces.len(), 2);
        let find = &stats.surfaces[0];
        assert_eq!(
            (find.searches, find.zero_hits, find.opened),
            (4, 1, 2),
            "語の前後の空白と大文字は同じ語に数える"
        );
        assert_eq!(find.zero_hit_rate, Some(25));
        // 0件の検索は開けないので、開いた率の分母に入れない（2 ÷ 3）。
        assert_eq!(find.opened_rate, Some(67));
        assert_eq!(find.open_rank_median, Some(1));
        let vault = &stats.surfaces[1];
        assert_eq!((vault.zero_hit_rate, vault.opened_rate), (Some(100), None));
        assert_eq!(
            stats
                .zero_hit_queries
                .iter()
                .map(|q| (q.surface, q.query.as_str(), q.count))
                .collect::<Vec<_>>(),
            [
                (SearchSurface::Find, "zzz", 1),
                (SearchSurface::Vault, "zzz", 1)
            ]
        );
        assert_eq!(stats.unopened_queries[0].query, "lane");
        // 場所で絞る。
        let only_vault = log.stats(at(0), now, Some(SearchSurface::Vault));
        assert_eq!(only_vault.surfaces.len(), 1);
        assert!(only_vault.unopened_queries.is_empty());
    }

    #[test]
    fn the_terminal_has_no_opened_rate_and_no_unopened_queries() {
        let mut log = SearchLog::default();
        let now = at(0);
        log.record(
            &[
                event(SearchSurface::Terminal, "lane", 3, None),
                event(SearchSurface::Terminal, "zzz", 0, None),
                event(SearchSurface::Palette, "deck", 2, Some(1)),
            ],
            now,
        )
        .unwrap();
        let stats = log.stats(at(0), now, None);
        let surfaces: Vec<SearchSurface> = stats.surfaces.iter().map(|s| s.surface).collect();
        assert_eq!(surfaces, [SearchSurface::Palette, SearchSurface::Terminal]);
        assert_eq!(stats.surfaces[0].opened_rate, Some(100));
        let terminal = &stats.surfaces[1];
        assert_eq!(
            (terminal.zero_hit_rate, terminal.opened_rate),
            (Some(50), None)
        );
        assert!(stats.unopened_queries.is_empty());
        assert_eq!(stats.zero_hit_queries[0].surface, SearchSurface::Terminal);
    }

    #[test]
    fn drops_empty_queries_and_ranks_past_the_hits() {
        let mut log = SearchLog::default();
        let now = at(0);
        let added = log
            .record(
                &[
                    event(SearchSurface::Find, "  ", 3, None),
                    event(SearchSurface::Find, "a", 2, Some(3)),
                    event(SearchSurface::Find, "b", 2, Some(0)),
                ],
                now,
            )
            .unwrap();
        // 空の語と、件数を超える順位は捨てる。順位 0 は「開いていない」として残す。
        assert_eq!(added, 1);
        assert_eq!(
            (log.lines[0].query.as_str(), log.lines[0].opened),
            ("b", None)
        );
    }

    #[test]
    fn counts_only_the_period_and_sorts_queries_by_count() {
        let mut log = SearchLog::default();
        log.record(&[event(SearchSurface::Find, "old", 0, None)], at(0))
            .unwrap();
        let now = at(40 * DAY_SECS);
        for _ in 0..2 {
            log.record(&[event(SearchSurface::Find, "twice", 0, None)], now)
                .unwrap();
        }
        log.record(&[event(SearchSurface::Find, "once", 0, None)], now)
            .unwrap();
        let stats = log.stats(at(10 * DAY_SECS), now, None);
        assert_eq!(stats.surfaces[0].searches, 3);
        let queries: Vec<(&str, u32)> = stats
            .zero_hit_queries
            .iter()
            .map(|q| (q.query.as_str(), q.count))
            .collect();
        assert_eq!(queries, [("twice", 2), ("once", 1)]);
    }

    #[test]
    fn keeps_searches_across_a_restart_and_forgets_old_days() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(SEARCH_LOG_FILE);
        let now = at(200 * DAY_SECS);
        let mut log = SearchLog::open(file.clone(), now);
        let mut vault = event(SearchSurface::Vault, "メモ", 4, Some(2));
        vault.project = Some(ProjectId("p".into()));
        log.record(&[vault], now).unwrap();
        // 残す日数より古い行と、読めない行を足しておく。
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("{\"at\":0,\"surface\":\"find\",\"query\":\"old\",\"hits\":0}\nnot json\n");
        std::fs::write(&file, text).unwrap();
        let reopened = SearchLog::open(file, now);
        assert_eq!(reopened.lines.len(), 1);
        assert_eq!(reopened.lines[0].project.as_deref(), Some("p"));
        assert_eq!(reopened.lines[0].opened, Some(2));
    }

    #[test]
    fn rewriting_drops_old_days() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(SEARCH_LOG_FILE);
        let mut log = SearchLog::open(file.clone(), at(0));
        log.record(&[event(SearchSurface::Find, "old", 1, None)], at(0))
            .unwrap();
        let now = at(100 * DAY_SECS);
        log.record(&[event(SearchSurface::Find, "new", 1, None)], now)
            .unwrap();
        log.rewrite(now).unwrap();
        let reopened = SearchLog::open(file, now);
        assert_eq!(reopened.lines.len(), 1);
        assert_eq!(reopened.lines[0].query, "new");
    }
}
