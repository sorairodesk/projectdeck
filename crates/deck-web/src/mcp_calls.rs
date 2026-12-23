//! 「稼働状況」の MCP の呼び出しの履歴（`GET /v2/mcp-calls`、#244）の、問い合わせと行の作り方。
//!
//! 何を残すか（引数の要約、伏せる値）はサービスが決める。ここは、絞り込みを問い合わせ文字列にすること、
//! 読み足したページをつなぐこと、1件を表の1行にすることだけを行う。ブラウザにも通信にも依存しないので、
//! native の試験で確かめる。

use deck_api::{
    McpCall, McpCallId, McpCallPage, McpCallQuery, McpCallServer, ReportRoute, Timestamp,
    percent_encode,
};

use crate::claude_usage::month_day;
use crate::host_load::clock;
use crate::route;

/// 1回に取る件数。
pub const PAGE_SIZE: u32 = 50;

/// 絞り込みの選択肢に並べる入口（この順）。
pub const SERVERS: [McpCallServer; 5] = [
    McpCallServer::Dot,
    McpCallServer::Duet,
    McpCallServer::CloudAgent,
    McpCallServer::CloudTrack,
    McpCallServer::CloudBoard,
];

/// 画面で選ぶ絞り込み。空の文字は「すべて」。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub server: Option<McpCallServer>,
    pub caller: String,
    pub tool: String,
    pub failed_only: bool,
    /// 範囲の外で止めた呼び出しだけ（#244）。
    pub out_of_scope_only: bool,
}

impl Filter {
    /// `before` より古いものを取る問い合わせ。
    pub fn query(&self, before: Option<McpCallId>) -> McpCallQuery {
        let text = |value: &str| (!value.is_empty()).then(|| value.to_string());
        McpCallQuery {
            before,
            limit: Some(PAGE_SIZE),
            server: self.server,
            caller: text(&self.caller),
            tool: text(&self.tool),
            failed: self.failed_only.then_some(true),
            out_of_scope: self.out_of_scope_only.then_some(true),
        }
    }
}

/// `GET /v2/mcp-calls` のパスと問い合わせ文字列。
pub fn api_path(query: &McpCallQuery) -> String {
    let mut parts = Vec::new();
    if let Some(before) = &query.before {
        parts.push(format!("before={}", percent_encode(&before.0)));
    }
    if let Some(limit) = query.limit {
        parts.push(format!("limit={limit}"));
    }
    if let Some(server) = query.server {
        parts.push(format!("server={}", server_key(server)));
    }
    if let Some(caller) = &query.caller {
        parts.push(format!("caller={}", percent_encode(caller)));
    }
    if let Some(tool) = &query.tool {
        parts.push(format!("tool={}", percent_encode(tool)));
    }
    if query.failed == Some(true) {
        parts.push("failed=true".into());
    }
    if query.out_of_scope == Some(true) {
        parts.push("out_of_scope=true".into());
    }
    let path = route::api_path(ReportRoute::ListMcpCalls, &[]);
    if parts.is_empty() {
        path
    } else {
        format!("{path}?{}", parts.join("&"))
    }
}

/// 問い合わせ文字列と選ぶ欄の値に使う、入口の名前（API の値と同じ）。
pub fn server_key(server: McpCallServer) -> &'static str {
    match server {
        McpCallServer::Dot => "dot",
        McpCallServer::Duet => "duet",
        McpCallServer::CloudTrack => "cloud_track",
        McpCallServer::CloudBoard => "cloud_board",
        McpCallServer::CloudAgent => "cloud_agent",
    }
}

/// [`server_key`] の逆。知らない値は「すべて」。
pub fn server_of(key: &str) -> Option<McpCallServer> {
    SERVERS
        .into_iter()
        .find(|server| server_key(*server) == key)
}

/// 入口の見出し。
pub fn server_label(server: McpCallServer) -> &'static str {
    match server {
        McpCallServer::Dot => "統括 bot",
        McpCallServer::Duet => "Duet（サービスの PC）",
        McpCallServer::CloudAgent => "窓口のエージェント",
        McpCallServer::CloudTrack => "クラウドの Track",
        McpCallServer::CloudBoard => "掲示板",
    }
}

/// 読み足したページを、今のページの後ろ（古い方）につなぐ。同じ ID は2回入れない。
pub fn append_older(page: &mut McpCallPage, older: McpCallPage) {
    for call in older.calls {
        if !page.calls.iter().any(|c| c.id == call.id) {
            page.calls.push(call);
        }
    }
    page.has_more = older.has_more;
    page.next_before = older.next_before;
}

/// 表の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRow {
    pub key: String,
    /// 「12/13 9:00:05」。
    pub at: String,
    pub server: &'static str,
    pub caller: Option<String>,
    pub tool: String,
    /// 引数の要約。なければ「—」。
    pub arguments: String,
    pub failed: bool,
    /// 範囲の外なので実行しなかった（#244）。
    pub out_of_scope: bool,
    /// 「成功」か、失敗の文。
    pub outcome: String,
    /// 「1,234 文字」。
    pub size: String,
    /// 「12 ms」「1.2 秒」。
    pub duration: String,
}

pub fn rows(page: &McpCallPage, offset_secs: i64) -> Vec<CallRow> {
    page.calls
        .iter()
        .map(|call| row(call, offset_secs))
        .collect()
}

fn row(call: &McpCall, offset_secs: i64) -> CallRow {
    CallRow {
        key: call.id.0.clone(),
        at: when(call.at, offset_secs),
        server: server_label(call.server),
        caller: call.caller.clone(),
        tool: call.tool.clone(),
        arguments: if call.arguments.is_empty() {
            "—".into()
        } else {
            call.arguments.clone()
        },
        failed: call.failed,
        out_of_scope: call.out_of_scope,
        outcome: if call.failed {
            match &call.error {
                Some(error) if !error.is_empty() => format!("失敗：{error}"),
                _ => "失敗".into(),
            }
        } else {
            "成功".into()
        },
        size: format!("{} 文字", grouped(call.result_chars)),
        duration: duration(call.duration_ms),
    }
}

/// 「12/13 9:00:05」。
pub fn when(at: Timestamp, offset_secs: i64) -> String {
    format!("{} {}", month_day(at, offset_secs), clock(at, offset_secs))
}

/// 1秒より短ければミリ秒、それ以上は秒（小数1桁）。
pub fn duration(ms: u32) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{}.{} 秒", ms / 1000, ms % 1000 / 100)
    }
}

/// 3桁ごとに「,」を入れる。
fn grouped(value: u32) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_rfc3339(text).unwrap()
    }

    fn call(id: &str, failed: bool) -> McpCall {
        McpCall {
            id: McpCallId(id.into()),
            at: at("2026-12-13T00:00:05Z"),
            server: McpCallServer::Dot,
            caller: Some("dot-a".into()),
            tool: "deck_state".into(),
            arguments: String::new(),
            failed,
            error: failed.then(|| "だめ".into()),
            result_chars: 12_345,
            duration_ms: 1_234,
            out_of_scope: false,
        }
    }

    fn page(ids: &[&str], has_more: bool) -> McpCallPage {
        McpCallPage {
            generated_at: at("2026-12-13T00:00:10Z"),
            calls: ids.iter().map(|id| call(id, false)).collect(),
            has_more,
            next_before: has_more.then(|| McpCallId(ids.last().unwrap().to_string())),
            kept_since: None,
            callers: vec![],
            tools: vec![],
        }
    }

    #[test]
    fn the_filter_becomes_a_query_string() {
        assert_eq!(
            api_path(&Filter::default().query(None)),
            "/v2/mcp-calls?limit=50"
        );
        let filter = Filter {
            server: Some(McpCallServer::CloudAgent),
            caller: "muse".into(),
            tool: "send_to_dot".into(),
            failed_only: true,
            out_of_scope_only: true,
        };
        assert_eq!(
            api_path(&filter.query(Some(McpCallId("mc-1-0001".into())))),
            "/v2/mcp-calls?before=mc-1-0001&limit=50&server=cloud_agent&caller=muse&tool=send_to_dot&failed=true&out_of_scope=true"
        );
        let spaced = Filter {
            caller: "a b".into(),
            ..Filter::default()
        };
        assert!(api_path(&spaced.query(None)).contains("caller=a%20b"));
    }

    #[test]
    fn server_keys_round_trip() {
        for server in SERVERS {
            assert_eq!(server_of(server_key(server)), Some(server));
            let text = serde_json::to_string(&server).unwrap();
            assert_eq!(text, format!("\"{}\"", server_key(server)));
        }
        assert_eq!(server_of(""), None);
    }

    #[test]
    fn older_pages_are_appended_once() {
        let mut first = page(&["c3", "c2"], true);
        append_older(&mut first, page(&["c2", "c1"], false));
        let ids: Vec<_> = first.calls.iter().map(|c| c.id.0.as_str()).collect();
        assert_eq!(ids, ["c3", "c2", "c1"]);
        assert!(!first.has_more);
        assert_eq!(first.next_before, None);
    }

    #[test]
    fn a_row_reads_in_local_time_with_the_outcome() {
        let mut page = page(&["c1"], false);
        page.calls.push(call("c0", true));
        let rows = rows(&page, 9 * 3600);
        assert_eq!(rows[0].at, "12/13 9:00:05");
        assert_eq!(rows[0].server, "統括 bot");
        assert_eq!(rows[0].arguments, "—");
        assert_eq!(rows[0].outcome, "成功");
        assert_eq!(rows[0].size, "12,345 文字");
        assert_eq!(rows[0].duration, "1.2 秒");
        assert!(rows[1].failed);
        assert_eq!(rows[1].outcome, "失敗：だめ");
        assert!(!rows[1].out_of_scope);
        page.calls[1].out_of_scope = true;
        assert!(super::rows(&page, 0)[1].out_of_scope);
        assert_eq!(duration(12), "12 ms");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000_000), "1,000,000");
    }
}
