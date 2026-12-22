//! 「稼働状況」の「MCP の道具の範囲」（`GET`/`PUT /v2/mcp-scopes`、#244）の、画面の値の作り方と直し方。
//!
//! どの道具が読む・書く・外へ送るかはサービスが道具の注記から決めて一覧で返す。ここは、窓口ごとに
//! 許す種類と企画、道具ごとの上書きを、設定の値（[`McpScopes`]）として直すことだけを行う。ブラウザにも
//! 通信にも依存しないので、native の試験で確かめる。

use deck_api::{
    McpCallServer, McpScopes, McpScopesView, McpServerScope, McpToolKind, McpToolScope, ProjectId,
};

use crate::mcp_calls::{SERVERS, server_key, server_label};
use crate::sort::SmallSort;

/// 道具ごとの上書き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Override {
    /// 窓口の決まりに従う（上書きなし）。
    Inherit,
    /// 種類にかかわらず通す。
    Allow,
    /// 種類にかかわらず止める。
    Block,
}

impl Override {
    pub const ALL: [Override; 3] = [Override::Inherit, Override::Allow, Override::Block];

    /// 選ぶ欄の値。
    pub fn key(self) -> &'static str {
        match self {
            Override::Inherit => "inherit",
            Override::Allow => "allow",
            Override::Block => "block",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Override::Inherit => "窓口に従う",
            Override::Allow => "通す",
            Override::Block => "止める",
        }
    }

    /// [`Override::key`] の逆。知らない値は上書きなし。
    pub fn of_key(key: &str) -> Override {
        Override::ALL
            .into_iter()
            .find(|o| o.key() == key)
            .unwrap_or(Override::Inherit)
    }
}

/// 画面の上に出す1文。設定ファイルが読めないときは、全部通していることと理由。
pub fn status_line(view: &McpScopesView) -> String {
    match (&view.error, view.exists) {
        (Some(error), _) => {
            format!("設定ファイルを読めないので、今は全部の道具を通しています（{error}）。")
        }
        (None, false) => {
            "設定ファイルがないので、全部の道具を通しています。ここで絞って保存すると作ります。"
                .into()
        }
        (None, true) => {
            "保存した範囲で確かめています。範囲の外の呼び出しは実行せず、判断待ちに回します。"
                .into()
        }
    }
}

/// 窓口の今の決まり。設定になければ全部通す決まり。
pub fn server_scope(scopes: &McpScopes, server: McpCallServer) -> McpServerScope {
    scopes
        .server(server)
        .cloned()
        .unwrap_or_else(|| McpServerScope::open(server))
}

fn server_mut(scopes: &mut McpScopes, server: McpCallServer) -> &mut McpServerScope {
    if let Some(at) = scopes.servers.iter().position(|s| s.server == server) {
        return &mut scopes.servers[at];
    }
    scopes.servers.push(McpServerScope::open(server));
    scopes.servers.last_mut().unwrap()
}

/// 窓口で許す種類を1つ切り替える。並びは読む・書く・外へ送るの順にそろえる。
pub fn set_kind(scopes: &mut McpScopes, server: McpCallServer, kind: McpToolKind, on: bool) {
    let scope = server_mut(scopes, server);
    scope.allow.retain(|k| *k != kind);
    if on {
        scope.allow.push(kind);
    }
    scope.allow.small_sort();
}

/// 窓口の企画を「,」か空白で区切った文から決める。空ならどの企画でも。
pub fn set_projects(scopes: &mut McpScopes, server: McpCallServer, text: &str) {
    server_mut(scopes, server).projects = parse_projects(text);
}

/// 「a, b」を企画の並びにする。空なら `None`（どの企画でも）。
pub fn parse_projects(text: &str) -> Option<Vec<ProjectId>> {
    let mut projects: Vec<ProjectId> = Vec::new();
    for part in text.split(|c: char| c == ',' || c == '、' || c.is_whitespace()) {
        let part = part.trim();
        if !part.is_empty() && !projects.iter().any(|p| p.0 == part) {
            projects.push(ProjectId(part.into()));
        }
    }
    (!projects.is_empty()).then_some(projects)
}

/// 企画の並びを入力欄の文にする。
pub fn projects_text(projects: Option<&[ProjectId]>) -> String {
    projects
        .map(|ps| {
            ps.iter()
                .map(|p| p.0.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

/// 道具の今の上書き。
pub fn override_of(scopes: &McpScopes, server: McpCallServer, tool: &str) -> Override {
    match scopes
        .server(server)
        .and_then(|s| s.tools.iter().find(|t| t.tool == tool))
    {
        None => Override::Inherit,
        Some(t) if t.allow => Override::Allow,
        Some(_) => Override::Block,
    }
}

/// 道具の上書きを決める。企画の決まり（判断待ちから足したものを含む）は残す。
pub fn set_override(scopes: &mut McpScopes, server: McpCallServer, tool: &str, choice: Override) {
    let scope = server_mut(scopes, server);
    let at = scope.tools.iter().position(|t| t.tool == tool);
    match (choice, at) {
        (Override::Inherit, Some(at)) => {
            scope.tools.remove(at);
        }
        (Override::Inherit, None) => {}
        (_, Some(at)) => scope.tools[at].allow = choice == Override::Allow,
        (_, None) => scope.tools.push(McpToolScope {
            tool: tool.into(),
            allow: choice == Override::Allow,
            projects: None,
            any_project: false,
        }),
    }
}

/// 道具の表の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRow {
    pub tool: String,
    pub kind: &'static str,
    pub choice: Override,
    /// 上書きに企画の決まりがあれば「企画 a, b だけ」「どの企画でも」。
    pub projects: Option<String>,
    /// 今の決まりで通るか（企画の決まりは見ない）。
    pub passes: bool,
}

/// 1つの窓口の道具を、一覧の順に行にする。
pub fn tool_rows(view: &McpScopesView, scopes: &McpScopes, server: McpCallServer) -> Vec<ToolRow> {
    let scope = server_scope(scopes, server);
    view.tools
        .iter()
        .filter(|entry| entry.server == server)
        .map(|entry| {
            let over = scope.tools.iter().find(|t| t.tool == entry.tool);
            let choice = override_of(scopes, server, &entry.tool);
            let projects = over.and_then(|t| {
                if t.any_project {
                    Some("どの企画でも".to_string())
                } else {
                    t.projects
                        .as_deref()
                        .map(|ps| format!("企画 {} だけ", projects_text(Some(ps))))
                }
            });
            let passes = match choice {
                Override::Inherit => scope.allow.contains(&entry.kind),
                Override::Allow => true,
                Override::Block => false,
            };
            ToolRow {
                tool: entry.tool.clone(),
                kind: entry.kind.label(),
                choice,
                projects,
                passes,
            }
        })
        .collect()
}

/// 画面に並べる窓口（道具のあるものだけ、履歴と同じ順）。
pub fn servers(view: &McpScopesView) -> Vec<(McpCallServer, &'static str, &'static str)> {
    SERVERS
        .into_iter()
        .filter(|server| view.tools.iter().any(|t| t.server == *server))
        .map(|server| (server, server_key(server), server_label(server)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::McpToolEntry;

    fn view() -> McpScopesView {
        let entry = |server, tool: &str, kind| McpToolEntry {
            server,
            tool: tool.into(),
            kind,
        };
        McpScopesView {
            exists: false,
            error: None,
            scopes: McpScopes::default(),
            tools: vec![
                entry(McpCallServer::Dot, "deck_state", McpToolKind::Read),
                entry(McpCallServer::Dot, "create_track", McpToolKind::Write),
                entry(McpCallServer::Dot, "enqueue_pr", McpToolKind::Send),
                entry(
                    McpCallServer::CloudBoard,
                    "board_list_issues",
                    McpToolKind::Read,
                ),
            ],
        }
    }

    #[test]
    fn the_status_says_whether_everything_passes() {
        let mut v = view();
        assert!(status_line(&v).contains("ファイルがない"));
        v.exists = true;
        assert!(status_line(&v).contains("判断待ち"));
        v.error = Some("形が違う".into());
        assert!(status_line(&v).contains("全部の道具を通しています（形が違う）"));
    }

    #[test]
    fn kinds_and_projects_are_set_per_server() {
        let v = view();
        let mut scopes = McpScopes::default();
        let rows = tool_rows(&v, &scopes, McpCallServer::Dot);
        assert!(
            rows.iter()
                .all(|r| r.passes && r.choice == Override::Inherit)
        );
        assert_eq!(rows[1].kind, "書く");

        set_kind(&mut scopes, McpCallServer::Dot, McpToolKind::Send, false);
        set_kind(&mut scopes, McpCallServer::Dot, McpToolKind::Write, false);
        set_kind(&mut scopes, McpCallServer::Dot, McpToolKind::Write, true);
        let dot = server_scope(&scopes, McpCallServer::Dot);
        assert_eq!(dot.allow, [McpToolKind::Read, McpToolKind::Write]);
        let passes: Vec<_> = tool_rows(&v, &scopes, McpCallServer::Dot)
            .iter()
            .map(|r| r.passes)
            .collect();
        assert_eq!(passes, [true, true, false]);

        set_projects(&mut scopes, McpCallServer::Dot, "a, b、a  c");
        assert_eq!(
            projects_text(
                server_scope(&scopes, McpCallServer::Dot)
                    .projects
                    .as_deref()
            ),
            "a, b, c"
        );
        set_projects(&mut scopes, McpCallServer::Dot, " ");
        assert_eq!(server_scope(&scopes, McpCallServer::Dot).projects, None);
        // ほかの窓口は設定にないまま。
        assert!(scopes.server(McpCallServer::CloudBoard).is_none());
        assert_eq!(scopes.servers.len(), 1);
    }

    #[test]
    fn overrides_keep_projects_added_from_an_answer() {
        let v = view();
        let mut scopes = McpScopes::default();
        set_kind(&mut scopes, McpCallServer::Dot, McpToolKind::Send, false);
        set_override(
            &mut scopes,
            McpCallServer::Dot,
            "enqueue_pr",
            Override::Allow,
        );
        assert_eq!(
            override_of(&scopes, McpCallServer::Dot, "enqueue_pr"),
            Override::Allow
        );
        // 窓口を企画 q に絞り、判断待ちから企画 p で足したのと同じ形にする。
        set_projects(&mut scopes, McpCallServer::Dot, "q");
        scopes.widen(
            McpCallServer::Dot,
            "create_track",
            Some(&ProjectId("p".into())),
        );
        set_override(
            &mut scopes,
            McpCallServer::Dot,
            "create_track",
            Override::Block,
        );
        set_override(
            &mut scopes,
            McpCallServer::Dot,
            "create_track",
            Override::Allow,
        );
        let rows = tool_rows(&v, &scopes, McpCallServer::Dot);
        assert_eq!(rows[1].projects.as_deref(), Some("企画 q, p だけ"));
        assert!(rows[2].passes);
        set_override(
            &mut scopes,
            McpCallServer::Dot,
            "enqueue_pr",
            Override::Inherit,
        );
        assert!(!tool_rows(&v, &scopes, McpCallServer::Dot)[2].passes);
        assert_eq!(Override::of_key("block"), Override::Block);
        assert_eq!(Override::of_key("?"), Override::Inherit);
    }

    #[test]
    fn only_servers_with_tools_are_listed() {
        let names: Vec<_> = servers(&view()).iter().map(|s| s.1).collect();
        assert_eq!(names, ["dot", "cloud_board"]);
    }
}
