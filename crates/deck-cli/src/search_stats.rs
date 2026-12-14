//! 検索の質（`search-stats`、#218）。検索の場所ごとの 0件率・開いた率・開いた順位の中央値と、0件だった語・
//! 開かれなかった語の上位を出す。語は利用者の手元のサービスにだけ残っている。

use deck_api::{
    SearchEvent, SearchLogBatch, SearchQueryCount, SearchStats, SearchSurface, SearchSurfaceStats,
    search_log_paths,
};

use crate::http::{get_json, post_json};
use crate::{CliError, DEFAULT_SERVER, Endpoint, args};

pub const SEARCH_STATS_USAGE: &str =
    "deck-cli search-stats [--surface find|vault|palette|terminal] [--days <日数>] [--server <URL>]
    find は「探す」画面、vault は書類の全文検索、palette はコマンドパレット、terminal は deck-cli search
    （--json を付けない検索だけを記録する）。日数は既定 30、上限 90。";

/// `search-stats` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchStatsCommand {
    pub server: Endpoint,
    pub surface: Option<SearchSurface>,
    pub days: Option<u32>,
}

pub fn parse_search_stats(
    args: &[String],
    server: Option<String>,
) -> Result<SearchStatsCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{SEARCH_STATS_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "search-stats" {
        return Err(usage("知らないコマンド"));
    }
    let (mut server, mut surface, mut days) = (server, None, None);
    let mut bad: Option<String> = None;
    args::split(rest, false, &usage, |name, value| {
        match name {
            "--surface" => match SearchSurface::ALL.into_iter().find(|s| s.key() == value) {
                Some(found) => surface = Some(found),
                None => {
                    bad = Some(format!(
                        "場所は find・vault・palette・terminal のどれか: {value}"
                    ))
                }
            },
            "--days" => match value.parse::<u32>() {
                Ok(n) => days = Some(n),
                Err(_) => bad = Some(format!("日数が数でない: {value}")),
            },
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    Ok(SearchStatsCommand {
        server: Endpoint {
            base_url: server.unwrap_or_else(|| DEFAULT_SERVER.into()),
        },
        surface,
        days,
    })
}

pub fn fetch_search_stats(cmd: &SearchStatsCommand) -> Result<SearchStats, CliError> {
    let mut query = Vec::new();
    if let Some(surface) = cmd.surface {
        query.push(format!("surface={}", surface.key()));
    }
    if let Some(days) = cmd.days {
        query.push(format!("days={days}"));
    }
    let path = match query.is_empty() {
        true => search_log_paths::SEARCH_STATS.to_string(),
        false => format!("{}?{}", search_log_paths::SEARCH_STATS, query.join("&")),
    };
    get_json(&cmd.server, &path)
}

/// ターミナルの横断検索（`deck-cli search`）1回の記録。開く操作はないので、開いた順位は付けない。
pub fn terminal_search_event(words: &[String], hits: usize) -> SearchEvent {
    SearchEvent {
        surface: SearchSurface::Terminal,
        project: None,
        query: words.join(" "),
        hits: u32::try_from(hits).unwrap_or(u32::MAX),
        opened: None,
    }
}

/// 検索1回をサービスに残す（`POST /v2/search-log`、#218）。残せなくても検索の結果は変えないので、
/// 失敗は黙って捨てる（記録の口がない古いサービスにつないだときなど）。
pub fn record_search(server: &Endpoint, event: SearchEvent) {
    let batch = SearchLogBatch {
        events: vec![event],
    };
    let _ = post_json::<serde::de::IgnoredAny>(server, search_log_paths::SEARCH_LOG, &batch);
}

fn rate(rate: Option<u32>) -> String {
    rate.map_or_else(|| "-".into(), |r| format!("{r}%"))
}

fn surface_line(row: &SearchSurfaceStats) -> String {
    format!(
        "{}：検索 {}　0件率 {}（{}）　開いた率 {}（{}）　開いた順位の中央値 {}",
        row.surface.label(),
        row.searches,
        rate(row.zero_hit_rate),
        row.zero_hits,
        rate(row.opened_rate),
        row.opened,
        row.open_rank_median
            .map_or_else(|| "-".into(), |r| format!("{r} 番目"))
    )
}

fn query_lines(title: &str, rows: &[SearchQueryCount]) -> Vec<String> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![title.to_owned()];
    for row in rows {
        lines.push(format!(
            "  {}　{} 回（{}）",
            row.query,
            row.count,
            row.surface.label()
        ));
    }
    lines
}

/// 画面に出す行。
pub fn search_stats_lines(stats: &SearchStats) -> Vec<String> {
    let mut lines = vec![format!("検索の質（{} から {}）", stats.since, stats.until)];
    if stats.surfaces.is_empty() {
        lines.push("この期間の検索の記録はない".into());
    }
    lines.extend(stats.surfaces.iter().map(surface_line));
    lines.extend(query_lines("0件だった語", &stats.zero_hit_queries));
    lines.extend(query_lines("開かれなかった語", &stats.unopened_queries));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::Timestamp;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_the_filters() {
        let cmd = parse_search_stats(
            &args(&["search-stats", "--surface", "vault", "--days", "7"]),
            Some("http://h".into()),
        )
        .unwrap();
        assert_eq!(cmd.surface, Some(SearchSurface::Vault));
        assert_eq!(cmd.days, Some(7));
        assert_eq!(cmd.server.base_url, "http://h");
        for bad in [
            &["search-stats", "--days", "x"][..],
            &["search-stats", "--surface", "web"],
            &["search-stats", "--what", "1"],
        ] {
            assert!(parse_search_stats(&args(bad), None).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_terminal_search_joins_the_words() {
        let event = terminal_search_event(&args(&["lane", "#12"]), 3);
        assert_eq!(event.surface, SearchSurface::Terminal);
        assert_eq!(
            (event.query.as_str(), event.hits, event.opened),
            ("lane #12", 3, None)
        );
    }

    #[test]
    fn prints_rates_and_queries() {
        let at = Timestamp::from_unix_secs(0).unwrap();
        let stats = SearchStats {
            since: at,
            until: at,
            surfaces: vec![SearchSurfaceStats {
                surface: SearchSurface::Find,
                searches: 4,
                zero_hits: 1,
                opened: 2,
                zero_hit_rate: Some(25),
                opened_rate: Some(67),
                open_rank_median: Some(1),
            }],
            zero_hit_queries: vec![SearchQueryCount {
                surface: SearchSurface::Find,
                query: "zzz".into(),
                count: 3,
                last_at: at,
            }],
            unopened_queries: Vec::new(),
        };
        let lines = search_stats_lines(&stats);
        assert_eq!(
            lines[1],
            "探す：検索 4　0件率 25%（1）　開いた率 67%（2）　開いた順位の中央値 1 番目"
        );
        assert_eq!(lines[2..], ["0件だった語", "  zzz　3 回（探す）"]);
        let empty = SearchStats {
            surfaces: Vec::new(),
            zero_hit_queries: Vec::new(),
            ..stats
        };
        assert_eq!(search_stats_lines(&empty)[1], "この期間の検索の記録はない");
    }
}
