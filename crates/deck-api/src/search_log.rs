//! 検索の質の記録（#218 の最初の段）。
//!
//! Web の画面が、検索1回ごとに「探した語・出た件数・開いた結果の順位」を送り、サービスは手元のファイルに
//! 残す（外には出さない）。読み出しは、検索の場所ごとの 0件率・開いた率・開いた順位の中央値と、
//! 0件だった語・開かれなかった語の上位。変える前と後を、同じ数え方で比べられるようにする。
//!
//! 打ちながら変わる語は1回の検索にまとめる（Algolia の数え方と同じ。打ち足し・打ち消しは同じ検索、
//! 関係のない語に変えたら新しい検索）。まとめるのは画面の側（`deck-web` の `search_log`）。
//!
//! 今は Web 版と CLI だけが使うので、型は Swift に書き出さず（typeshare なし）、ルートも
//! [`crate::Route`] に入れない。パスは [`search_log_paths`] に置く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ProjectId, Timestamp};

/// パス。
pub mod search_log_paths {
    /// 記録を送る（`POST`、本文は [`super::SearchLogBatch`]、応答の本文はない）。
    pub const SEARCH_LOG: &str = "/v2/search-log";
    /// 集計を読む（`GET`、問い合わせは [`super::SearchStatsQuery`]、応答は [`super::SearchStats`]）。
    pub const SEARCH_STATS: &str = "/v2/search-stats";
}

/// 1回に送れる検索の数の上限。
pub const SEARCH_LOG_BATCH_MAX: usize = 50;
/// 残す語の長さの上限（文字）。超えた分は切る。
pub const SEARCH_QUERY_MAX_CHARS: usize = 200;
/// 残す日数。集計の日数の上限も同じ。
pub const SEARCH_LOG_KEEP_DAYS: u32 = 90;
/// 集計の日数の既定。
pub const SEARCH_STATS_DAYS: u32 = 30;
/// 0件だった語・開かれなかった語を、それぞれいくつまで並べるか。
pub const SEARCH_STATS_TOP: usize = 20;

/// 検索の場所。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SearchSurface {
    /// 「探す」画面（端末に読み込み済みの Track・Issue・書類の題と番号）。
    Find,
    /// 書類（Vault）の全文検索。
    Vault,
    /// コマンドパレット（Cmd+K / Ctrl+K）。行き先・企画・判断待ちと「探す」の結果をまとめて探す。
    Palette,
    /// ターミナルの横断検索（`deck-cli search`）。結果を出すだけで開かないので、開いた率は数えない。
    Terminal,
}

impl SearchSurface {
    /// すべての場所（読み出しの並びの順）。
    pub const ALL: [SearchSurface; 4] = [
        SearchSurface::Find,
        SearchSurface::Vault,
        SearchSurface::Palette,
        SearchSurface::Terminal,
    ];

    /// 画面・CLI に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            SearchSurface::Find => "探す",
            SearchSurface::Vault => "書類の全文検索",
            SearchSurface::Palette => "コマンドパレット",
            SearchSurface::Terminal => "ターミナルの横断検索",
        }
    }

    /// 問い合わせ・CLI での名前（`find`・`vault`・`palette`・`terminal`）。
    pub fn key(self) -> &'static str {
        match self {
            SearchSurface::Find => "find",
            SearchSurface::Vault => "vault",
            SearchSurface::Palette => "palette",
            SearchSurface::Terminal => "terminal",
        }
    }

    /// 結果を開ける場所か。開けない場所（ターミナル）は、開いた率と「開かれなかった語」に入れない。
    pub fn opens(self) -> bool {
        !matches!(self, SearchSurface::Terminal)
    }
}

/// 検索1回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchEvent {
    pub surface: SearchSurface,
    /// 書類の全文検索なら、その企画。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 最後に打っていた語。サービスが [`normalize_search_query`] で整えて残す。
    pub query: String,
    /// 出た件数（画面に出したもの）。
    pub hits: u32,
    /// 開いた結果の順位（上から 1 始まり）。開かずに終えたら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened: Option<u32>,
}

/// `POST` [`search_log_paths::SEARCH_LOG`] の本文。時刻はサービスが受け取った時刻にする。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchLogBatch {
    /// [`SEARCH_LOG_BATCH_MAX`] 件まで。語が空のものは捨てる。
    pub events: Vec<SearchEvent>,
}

/// `GET` [`search_log_paths::SEARCH_STATS`] の問い合わせ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchStatsQuery {
    /// この場所だけ。ないときは全部の場所。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<SearchSurface>,
    /// 今からさかのぼる日数（既定 [`SEARCH_STATS_DAYS`]、上限 [`SEARCH_LOG_KEEP_DAYS`]）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
}

/// 場所1つの数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchSurfaceStats {
    pub surface: SearchSurface,
    /// 検索の数。
    pub searches: u32,
    /// 0件だった数。
    pub zero_hits: u32,
    /// 結果を開いた数。
    pub opened: u32,
    /// 0件率（%、0件 ÷ 検索）。検索がなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zero_hit_rate: Option<u32>,
    /// 開いた率（%、開いた ÷ 1件以上出た検索）。0件の検索は開けないので分母に入れない。分母が 0 のときと、
    /// 結果を開けない場所（[`SearchSurface::opens`]）では省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_rate: Option<u32>,
    /// 開いた結果の順位の中央値（1 始まり）。開いたものがなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_rank_median: Option<u32>,
}

/// 語1つの回数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchQueryCount {
    pub surface: SearchSurface,
    pub query: String,
    /// 回数。
    pub count: u32,
    /// 最後に探した時刻。
    pub last_at: Timestamp,
}

/// `GET` [`search_log_paths::SEARCH_STATS`] の応答。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchStats {
    /// 数えた期間の始まり。
    pub since: Timestamp,
    /// 数えた期間の終わり（集めた時刻）。
    pub until: Timestamp,
    /// 場所ごとの数（[`SearchSurface::ALL`] の順。検索のない場所は省く）。
    pub surfaces: Vec<SearchSurfaceStats>,
    /// 0件だった語。多い順に [`SEARCH_STATS_TOP`] まで。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zero_hit_queries: Vec<SearchQueryCount>,
    /// 1件以上出たのに開かれなかった語（結果を開ける場所だけ）。多い順に [`SEARCH_STATS_TOP`] まで。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unopened_queries: Vec<SearchQueryCount>,
}

/// 残す語に整える：前後の空白を除き、続く空白を1つにし、英字を小文字にし、
/// [`SEARCH_QUERY_MAX_CHARS`] 文字で切る。同じ語を同じ1つに数えるため。
pub fn normalize_search_query(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .chars()
        .take(SEARCH_QUERY_MAX_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_are_normalized() {
        assert_eq!(normalize_search_query("  Deck   MCP\t"), "deck mcp");
        assert_eq!(normalize_search_query("   "), "");
        let long = "あ".repeat(SEARCH_QUERY_MAX_CHARS + 5);
        assert_eq!(
            normalize_search_query(&long).chars().count(),
            SEARCH_QUERY_MAX_CHARS
        );
    }

    #[test]
    fn events_read_without_project_or_opened() {
        let event: SearchEvent =
            serde_json::from_str(r#"{"surface":"find","query":"x","hits":0}"#).unwrap();
        assert_eq!(event.surface, SearchSurface::Find);
        assert_eq!((event.project, event.opened), (None, None));
    }

    #[test]
    fn all_surfaces_are_listed_once() {
        let keys: Vec<&str> = SearchSurface::ALL.iter().map(|s| s.key()).collect();
        assert_eq!(keys, ["find", "vault", "palette", "terminal"]);
        assert!(SearchSurface::Palette.opens());
        assert!(!SearchSurface::Terminal.opens());
    }
}
