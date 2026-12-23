//! MCP の呼び出しの履歴（`mcp-calls`、#244 の①の記録をターミナルから見る）。`GET /v2/mcp-calls` を
//! 読み、道具・入口・呼んだもの・失敗をサービスで絞り、期間と企画は手元で絞る（API の問い合わせに
//! 期間と企画はない）。
//!
//! - 期間：`--days`（既定 1、上限 30）より新しいものだけ。新しい順に読み、期間より古いものに着いたら
//!   読むのをやめる。
//! - 企画：呼んだものがその企画の Track か、その企画を受け持つ統括 bot のもの、または引数の要約に
//!   `"project":"<企画>"` があるもの。Track は全体の状態（`GET /v2/state`）、統括 bot は
//!   `GET /v2/coordinators` から読む（`--project` のときだけ）。
//! - 件数：合うものを `--limit`（既定 50、上限 500）件まで出す。

use std::collections::HashSet;

use deck_api::{
    CoordinatorList, DotRoute, MCP_CALL_MAX_LIMIT, McpCall, McpCallId, McpCallPage, McpCallQuery,
    McpCallServer, ReportRoute, StateSnapshot, Timestamp, percent_encode,
};

use crate::board::endpoint;
use crate::http::get_json;
use crate::weekly::short;
use crate::{CliError, Endpoint, args};

pub const MCP_CALLS_USAGE: &str =
    "deck-cli mcp-calls [--days <日数>] [--tool <道具>] [--project <企画>]
        [--via dot|duet|cloud_track|cloud_board|cloud_agent] [--caller <呼んだもの>] [--failed]
        [--limit <件数>] [--json] [--server <URL>]
    Deck の MCP の窓口で呼ばれた道具の記録を、新しい順に出す。日数は既定 1、上限 30。件数は既定 50、
    上限 500。--failed は失敗だけ。--project はその企画の Track・統括 bot の呼び出しと、引数に
    その企画を書いた呼び出し。";

/// 既定の日数。
pub const MCP_CALLS_DEFAULT_DAYS: u32 = 1;
/// 日数の上限。
pub const MCP_CALLS_MAX_DAYS: u32 = 30;
/// 既定の件数。
pub const MCP_CALLS_DEFAULT_LIMIT: u32 = 50;
/// 読むページの上限（1ページ 500 件）。記録は大きさの上限で古い方から消えるので、ふつうは届かない。
const MAX_PAGES: usize = 40;

/// `mcp-calls` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpCallsCommand {
    pub server: Endpoint,
    pub days: u32,
    pub limit: u32,
    pub via: Option<McpCallServer>,
    pub caller: Option<String>,
    pub tool: Option<String>,
    pub project: Option<String>,
    pub failed: bool,
    pub json: bool,
}

fn parse_via(value: &str) -> Option<McpCallServer> {
    serde_json::from_value(serde_json::Value::String(value.into())).ok()
}

fn via_key(server: McpCallServer) -> String {
    serde_json::to_value(server)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

pub fn parse_mcp_calls(
    args: &[String],
    server: Option<String>,
) -> Result<McpCallsCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{MCP_CALLS_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "mcp-calls" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, [json, failed]) = args::take_flags(rest, ["--json", "--failed"]);
    let mut server = server;
    let mut command = McpCallsCommand {
        server: endpoint(None),
        days: MCP_CALLS_DEFAULT_DAYS,
        limit: MCP_CALLS_DEFAULT_LIMIT,
        via: None,
        caller: None,
        tool: None,
        project: None,
        failed,
        json,
    };
    let mut bad = None;
    args::split(&rest, false, &usage, |name, value| {
        match name {
            "--server" => server = Some(value),
            "--days" => match value.parse::<u32>() {
                Ok(days) if (1..=MCP_CALLS_MAX_DAYS).contains(&days) => command.days = days,
                _ => bad = Some(format!("--days は 1 から {MCP_CALLS_MAX_DAYS}: {value}")),
            },
            "--limit" => match value.parse::<u32>() {
                Ok(limit) if (1..=MCP_CALL_MAX_LIMIT).contains(&limit) => command.limit = limit,
                _ => bad = Some(format!("--limit は 1 から {MCP_CALL_MAX_LIMIT}: {value}")),
            },
            "--via" => match parse_via(&value) {
                Some(via) => command.via = Some(via),
                None => {
                    bad = Some(format!(
                        "--via は dot・duet・cloud_track・cloud_board・cloud_agent のどれか: {value}"
                    ))
                }
            },
            "--caller" => command.caller = Some(value),
            "--tool" => command.tool = Some(value),
            "--project" => command.project = Some(value),
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    command.server = endpoint(server);
    Ok(command)
}

/// サービスで絞る問い合わせ。期間と企画は手元で絞るので入れない。
pub fn mcp_calls_query(command: &McpCallsCommand, before: Option<McpCallId>) -> McpCallQuery {
    McpCallQuery {
        before,
        limit: Some(MCP_CALL_MAX_LIMIT),
        server: command.via,
        caller: command.caller.clone(),
        tool: command.tool.clone(),
        failed: command.failed.then_some(true),
        out_of_scope: None,
    }
}

/// `GET /v2/mcp-calls` のパスと問い合わせ文字列。
pub fn mcp_calls_path(query: &McpCallQuery) -> String {
    let mut parts = Vec::new();
    if let Some(before) = &query.before {
        parts.push(format!("before={}", percent_encode(&before.0)));
    }
    if let Some(limit) = query.limit {
        parts.push(format!("limit={limit}"));
    }
    if let Some(server) = query.server {
        parts.push(format!("server={}", via_key(server)));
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
    let path = ReportRoute::ListMcpCalls.path();
    if parts.is_empty() {
        path.into()
    } else {
        format!("{path}?{}", parts.join("&"))
    }
}

/// 企画で絞るときの、その企画の Track と統括 bot。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectCallers {
    pub project: String,
    pub callers: HashSet<String>,
}

impl ProjectCallers {
    pub fn new(project: &str, state: &StateSnapshot, coordinators: &CoordinatorList) -> Self {
        let tracks = state
            .tracks
            .iter()
            .filter(|c| c.track.project.0 == project)
            .map(|c| c.track.id.0.clone());
        let dots = coordinators
            .coordinators
            .iter()
            .filter(|c| c.scope.iter().any(|p| p.0 == project))
            .map(|c| c.id.0.clone());
        Self {
            project: project.into(),
            callers: tracks.chain(dots).collect(),
        }
    }

    pub fn matches(&self, call: &McpCall) -> bool {
        call.caller
            .as_ref()
            .is_some_and(|c| self.callers.contains(c))
            || call.arguments.contains(&format!(
                "\"project\":{}",
                serde_json::Value::from(self.project.as_str())
            ))
    }
}

/// 期間と企画で絞った結果。`--json` ではこれを `McpCallPage` の形で出す。
pub fn collect_mcp_calls(
    command: &McpCallsCommand,
    since: Timestamp,
    project: Option<&ProjectCallers>,
    mut fetch: impl FnMut(&McpCallQuery) -> Result<McpCallPage, CliError>,
) -> Result<McpCallPage, CliError> {
    let mut before = None;
    let mut first: Option<McpCallPage> = None;
    let mut calls = Vec::new();
    let mut has_more = false;
    for _ in 0..MAX_PAGES {
        let page = fetch(&mcp_calls_query(command, before.take()))?;
        let mut reached_since = false;
        for call in &page.calls {
            if call.at < since {
                reached_since = true;
                break;
            }
            if project.is_none_or(|p| p.matches(call)) {
                if calls.len() == command.limit as usize {
                    has_more = true;
                    break;
                }
                calls.push(call.clone());
            }
        }
        let next = page.next_before.clone();
        let more = page.has_more;
        if first.is_none() {
            first = Some(page);
        }
        if has_more || reached_since || !more {
            break;
        }
        before = next;
    }
    let mut page = first.ok_or_else(|| CliError::Unreachable("記録を読めなかった".into()))?;
    page.next_before = None;
    page.has_more = has_more;
    page.calls = calls;
    Ok(page)
}

pub fn fetch_mcp_call_page(
    server: &Endpoint,
    query: &McpCallQuery,
) -> Result<McpCallPage, CliError> {
    get_json(server, &mcp_calls_path(query))
}

pub fn fetch_coordinators(server: &Endpoint) -> Result<CoordinatorList, CliError> {
    get_json(server, DotRoute::ListCoordinators.path())
}

fn duration(ms: u32) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", f64::from(ms) / 1000.0)
    }
}

/// 1件の行（見出しと、引数・失敗の文の字下げの行）。
pub fn mcp_call_lines(call: &McpCall, offset_secs: i32) -> Vec<String> {
    let caller = call
        .caller
        .as_deref()
        .map(|c| format!(" {c}"))
        .unwrap_or_default();
    let result = if call.failed {
        "失敗".to_string()
    } else {
        format!("{} 文字", call.result_chars)
    };
    let mut lines = vec![format!(
        "{}  {}{caller}  {}  {result}  {}",
        short(call.at, offset_secs),
        via_key(call.server),
        call.tool,
        duration(call.duration_ms)
    )];
    if !call.arguments.is_empty() {
        lines.push(format!("  {}", call.arguments));
    }
    if let Some(error) = &call.error {
        lines.push(format!("  失敗：{error}"));
    }
    lines
}

/// 一覧の行。最後に件数と、残っている記録の古さを書く。
pub fn mcp_calls_lines(page: &McpCallPage, days: u32, offset_secs: i32) -> Vec<String> {
    let mut lines: Vec<String> = page
        .calls
        .iter()
        .flat_map(|call| mcp_call_lines(call, offset_secs))
        .collect();
    let failed = page.calls.iter().filter(|c| c.failed).count();
    let more = if page.has_more {
        "（もっとある。--limit で増やす）"
    } else {
        ""
    };
    lines.push(if page.calls.is_empty() {
        format!("直近 {days} 日に合う呼び出しはない")
    } else {
        format!(
            "直近 {days} 日：{} 件（失敗 {failed}）{more}",
            page.calls.len()
        )
    });
    if let Some(kept) = page.kept_since {
        lines.push(format!(
            "記録は {} から残っている",
            short(kept, offset_secs)
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(String::from).collect()
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_797_087_600 + secs).unwrap()
    }

    fn call(id: u32, secs: i64, caller: Option<&str>, arguments: &str) -> McpCall {
        McpCall {
            id: McpCallId(format!("{id:04}")),
            at: at(secs),
            server: McpCallServer::Dot,
            caller: caller.map(String::from),
            tool: "move_track".into(),
            arguments: arguments.into(),
            failed: false,
            error: None,
            result_chars: 12,
            duration_ms: 1500,
            out_of_scope: false,
        }
    }

    fn page(calls: Vec<McpCall>, has_more: bool) -> McpCallPage {
        let next_before = has_more.then(|| calls.last().unwrap().id.clone());
        McpCallPage {
            generated_at: at(100),
            calls,
            has_more,
            next_before,
            kept_since: Some(at(-1000)),
            callers: Vec::new(),
            tools: Vec::new(),
        }
    }

    #[test]
    fn parse_reads_filters_and_refuses_bad_values() {
        let command = parse_mcp_calls(
            &words(
                "mcp-calls --days 7 --tool move_track --via cloud_track --failed --limit 10 --json",
            ),
            None,
        )
        .unwrap();
        assert_eq!(command.days, 7);
        assert_eq!(command.via, Some(McpCallServer::CloudTrack));
        assert!(command.failed && command.json);
        let query = mcp_calls_query(&command, Some(McpCallId("0009".into())));
        assert_eq!(
            mcp_calls_path(&query),
            "/v2/mcp-calls?before=0009&limit=500&server=cloud_track&tool=move_track&failed=true"
        );
        let defaults = parse_mcp_calls(&words("mcp-calls"), None).unwrap();
        assert_eq!((defaults.days, defaults.limit), (1, 50));
        let err = |line: &str| match parse_mcp_calls(&words(line), None) {
            Err(CliError::Usage(message)) => message,
            other => panic!("{other:?}"),
        };
        assert!(err("mcp-calls --days 31").contains("--days は 1 から 30"));
        assert!(err("mcp-calls --via phone").contains("--via は"));
        assert!(err("mcp-calls --limit 0").contains("--limit は 1 から 500"));
    }

    #[test]
    fn reading_stops_at_the_period_and_filters_by_project() {
        let command = parse_mcp_calls(&words("mcp-calls --limit 3"), None).unwrap();
        let pages = [
            page(
                vec![
                    call(5, 50, Some("t-1"), ""),
                    call(4, 40, Some("t-other"), ""),
                    call(3, 30, None, r#"{"project":"p","track":"x"}"#),
                ],
                true,
            ),
            page(
                vec![
                    call(2, 20, Some("dot-p"), ""),
                    call(1, -500, Some("t-1"), ""),
                ],
                true,
            ),
        ];
        let mut asked = Vec::new();
        let mut fetch = |query: &McpCallQuery| {
            asked.push(query.before.clone());
            Ok(pages[asked.len() - 1].clone())
        };
        let project = ProjectCallers {
            project: "p".into(),
            callers: ["t-1", "dot-p"].map(String::from).into_iter().collect(),
        };
        let got = collect_mcp_calls(&command, at(0), Some(&project), &mut fetch).unwrap();
        let ids: Vec<&str> = got.calls.iter().map(|c| c.id.0.as_str()).collect();
        assert_eq!(ids, ["0005", "0003", "0002"]);
        assert!(!got.has_more, "期間より古いものに着いた");
        assert_eq!(asked, [None, Some(McpCallId("0003".into()))]);
        // 件数で切ったら、もっとあると書く。
        let command = parse_mcp_calls(&words("mcp-calls --limit 1"), None).unwrap();
        let mut fetch = |_: &McpCallQuery| Ok(pages[0].clone());
        let got = collect_mcp_calls(&command, at(0), None, &mut fetch).unwrap();
        assert_eq!(got.calls.len(), 1);
        assert!(got.has_more);
        let lines = mcp_calls_lines(&got, 1, 0);
        assert!(
            lines[0].ends_with("dot t-1  move_track  12 文字  1.5s"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].starts_with("直近 1 日：1 件（失敗 0）（もっとある"),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn a_failed_call_shows_its_error_and_arguments() {
        let mut failed = call(1, 0, None, r#"{"id":"a"}"#);
        failed.failed = true;
        failed.error = Some("見つからない".into());
        failed.duration_ms = 20;
        let lines = mcp_call_lines(&failed, 0);
        assert!(
            lines[0].ends_with("dot  move_track  失敗  20ms"),
            "{}",
            lines[0]
        );
        assert_eq!(lines[1], r#"  {"id":"a"}"#);
        assert_eq!(lines[2], "  失敗：見つからない");
    }
}
