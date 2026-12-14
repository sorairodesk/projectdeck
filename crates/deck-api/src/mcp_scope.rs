//! Deck の MCP の窓口で、道具ごとに呼んでよい範囲（#244 の次の段）。
//!
//! 道具は MCP の仕様の注記（`ToolAnnotations`）から3つの種類に分ける（[`McpToolKind`]）。窓口
//! （[`McpCallServer`]）ごとに、許す種類・対象の企画・道具ごとの上書きを `<data_dir>/mcp-scopes.json`
//! （[`McpScopes`]）に書く。ファイルがなければ、今までどおり全部通す。範囲の外の呼び出しは実行せず、
//! 判断待ちに回す。
//!
//! 読むのは `GET /v2/mcp-scopes`（[`McpScopesView`]）、書くのは `PUT /v2/mcp-scopes`（本文は
//! [`McpScopes`]）。道のりは [`mcp_scope_paths`]。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{McpCallServer, ProjectId};

/// 道具の種類。MCP の仕様の注記から決める：`readOnlyHint` が真なら読む、そうでなく
/// `openWorldHint` が真なら外へ送る、残りは書く。注記がなければ仕様の既定（`readOnlyHint` は偽、
/// `openWorldHint` は真）どおり外へ送る（安全な側）。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum McpToolKind {
    /// 読むだけ。
    Read,
    /// Deck の中を書き換える。
    Write,
    /// Deck の外（GitHub・Slack・作業セッションなど）へ送る。
    Send,
}

impl McpToolKind {
    pub const ALL: [McpToolKind; 3] = [McpToolKind::Read, McpToolKind::Write, McpToolKind::Send];

    /// 画面と判断待ちに出す名前。
    pub fn label(self) -> &'static str {
        match self {
            McpToolKind::Read => "読む",
            McpToolKind::Write => "書く",
            McpToolKind::Send => "外へ送る",
        }
    }
}

fn all_kinds() -> Vec<McpToolKind> {
    McpToolKind::ALL.to_vec()
}

/// 道具1つの上書き。窓口の許す種類と企画より先に見る。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpToolScope {
    /// 道具の名前。
    pub tool: String,
    /// 真なら種類にかかわらず許す、偽なら断る。
    pub allow: bool,
    /// 許す企画。省くと窓口の企画の一覧に従う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects: Option<Vec<ProjectId>>,
    /// 真なら、窓口が企画で絞っていても、この道具は企画で絞らない（`projects` より先に見る）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub any_project: bool,
}

impl McpToolScope {
    /// この道具の対象の企画。`None` なら企画で絞らない。
    fn projects<'a>(&'a self, inherited: Option<&'a Vec<ProjectId>>) -> Option<&'a Vec<ProjectId>> {
        if self.any_project {
            None
        } else {
            self.projects.as_ref().or(inherited)
        }
    }
}

/// 窓口1つの範囲。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpServerScope {
    pub server: McpCallServer,
    /// 許す種類。省くと全部。
    #[serde(default = "all_kinds")]
    pub allow: Vec<McpToolKind>,
    /// 対象の企画。省くと企画で絞らない。書くと、企画の分からない呼び出しは範囲の外になる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects: Option<Vec<ProjectId>>,
    /// 道具ごとの上書き。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<McpToolScope>,
}

impl McpServerScope {
    /// 何も絞らない窓口の範囲。
    pub fn open(server: McpCallServer) -> Self {
        Self {
            server,
            allow: all_kinds(),
            projects: None,
            tools: Vec::new(),
        }
    }
}

/// `<data_dir>/mcp-scopes.json` の中身。書いていない窓口は全部通す。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpScopes {
    #[serde(default)]
    pub servers: Vec<McpServerScope>,
}

/// 範囲の判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpScopeDecision {
    /// 範囲の中。
    Allowed,
    /// 範囲の外。理由は判断待ちと返事に書く文。
    Outside(String),
}

impl McpScopes {
    /// 窓口の範囲。書いていなければ `None`（全部通す）。
    pub fn server(&self, server: McpCallServer) -> Option<&McpServerScope> {
        self.servers.iter().find(|scope| scope.server == server)
    }

    /// この呼び出しの判定に企画が要るか（企画で絞っているか）。企画を探す手間を省くために使う。
    pub fn needs_project(&self, server: McpCallServer, tool: &str) -> bool {
        self.server(server)
            .is_some_and(|scope| match scope.tools.iter().find(|t| t.tool == tool) {
                Some(rule) => rule.projects(scope.projects.as_ref()).is_some(),
                None => scope.projects.is_some(),
            })
    }

    /// 呼び出し1回を判定する。`project` は引数や呼び手から分かった企画。
    pub fn decide(
        &self,
        server: McpCallServer,
        tool: &str,
        kind: McpToolKind,
        project: Option<&ProjectId>,
    ) -> McpScopeDecision {
        let Some(scope) = self.server(server) else {
            return McpScopeDecision::Allowed;
        };
        let rule = scope.tools.iter().find(|t| t.tool == tool);
        let (allowed, projects) = match rule {
            Some(rule) => (rule.allow, rule.projects(scope.projects.as_ref())),
            None => (scope.allow.contains(&kind), scope.projects.as_ref()),
        };
        if !allowed {
            return McpScopeDecision::Outside(if rule.is_some() {
                "この窓口ではこの道具を止めている".into()
            } else {
                format!("この窓口では「{}」の道具を許していない", kind.label())
            });
        }
        match (projects, project) {
            (None, _) => McpScopeDecision::Allowed,
            (Some(_), None) => McpScopeDecision::Outside(
                "この窓口は企画を絞っていて、この呼び出しの企画が分からない".into(),
            ),
            (Some(list), Some(project)) if list.contains(project) => McpScopeDecision::Allowed,
            (Some(_), Some(project)) => McpScopeDecision::Outside(format!(
                "この窓口は企画 {} を対象にしていない",
                project.0
            )),
        }
    }

    /// 道具をこの範囲に足す（判断待ちの「足す」）。道具の上書きを許すにし、企画で絞っているときは
    /// その企画を足す。企画が分からない呼び出しなら、この道具だけ企画で絞らない。
    pub fn widen(&mut self, server: McpCallServer, tool: &str, project: Option<&ProjectId>) {
        let index = match self.servers.iter().position(|s| s.server == server) {
            Some(index) => index,
            None => {
                // 書いていない窓口は全部通すので、足すことはない。
                return;
            }
        };
        let scope = &mut self.servers[index];
        let inherited = scope.projects.clone();
        let rule = match scope.tools.iter().position(|t| t.tool == tool) {
            Some(at) => &mut scope.tools[at],
            None => {
                scope.tools.push(McpToolScope {
                    tool: tool.to_string(),
                    allow: true,
                    projects: None,
                    any_project: false,
                });
                scope.tools.last_mut().expect("今足した")
            }
        };
        rule.allow = true;
        let Some(mut list) = rule.projects(inherited.as_ref()).cloned() else {
            return;
        };
        match project {
            None => {
                rule.any_project = true;
                rule.projects = None;
            }
            Some(project) => {
                if !list.contains(project) {
                    list.push(project.clone());
                }
                rule.projects = Some(list);
            }
        }
    }
}

/// 道具1つの種類（画面の一覧に使う）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpToolEntry {
    pub server: McpCallServer,
    pub tool: String,
    pub kind: McpToolKind,
}

/// `GET /v2/mcp-scopes` の応答。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpScopesView {
    /// 設定のファイルがあるか。なければ全部通す。
    pub exists: bool,
    /// 読めない・形が違うときの理由。そのときも全部通す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 今の設定（ファイルがない・読めないときは空）。
    pub scopes: McpScopes,
    /// 窓口ごとの道具と種類。
    pub tools: Vec<McpToolEntry>,
}

/// 範囲の外の呼び出しで Deck が出す判断待ちの ID の頭。ID は
/// `mcp-scope:<窓口>:<道具>:<企画（分からなければ ->）>:<開いた時刻>`。
pub const MCP_SCOPE_ASK_PREFIX: &str = "mcp-scope:";

/// サービスの router に書くひな形。
pub mod mcp_scope_paths {
    /// 読む（GET、[`super::McpScopesView`]）と書く（PUT、本文は [`super::McpScopes`]）。
    pub const MCP_SCOPES: &str = "/v2/mcp-scopes";
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: &str) -> ProjectId {
        ProjectId(id.into())
    }

    #[test]
    fn a_missing_server_passes_and_kinds_and_projects_narrow_the_rest() {
        let mut scopes = McpScopes::default();
        let read = McpToolKind::Read;
        assert_eq!(
            scopes.decide(McpCallServer::Dot, "deck_state", read, None),
            McpScopeDecision::Allowed
        );
        scopes.servers.push(McpServerScope {
            server: McpCallServer::Dot,
            allow: vec![McpToolKind::Read],
            projects: Some(vec![project("deck")]),
            tools: Vec::new(),
        });
        assert!(scopes.needs_project(McpCallServer::Dot, "deck_state"));
        assert!(!scopes.needs_project(McpCallServer::Duet, "list_dots"));
        let deck = project("deck");
        assert_eq!(
            scopes.decide(McpCallServer::Dot, "deck_state", read, Some(&deck)),
            McpScopeDecision::Allowed
        );
        assert!(matches!(
            scopes.decide(
                McpCallServer::Dot,
                "deck_state",
                read,
                Some(&project("other"))
            ),
            McpScopeDecision::Outside(_)
        ));
        assert!(matches!(
            scopes.decide(McpCallServer::Dot, "deck_state", read, None),
            McpScopeDecision::Outside(_)
        ));
        assert!(matches!(
            scopes.decide(
                McpCallServer::Dot,
                "create_track",
                McpToolKind::Write,
                Some(&deck)
            ),
            McpScopeDecision::Outside(_)
        ));
        assert_eq!(
            scopes.decide(McpCallServer::Duet, "send_to_dot", McpToolKind::Send, None),
            McpScopeDecision::Allowed
        );
    }

    #[test]
    fn widening_allows_the_tool_for_that_project_only() {
        let mut scopes = McpScopes {
            servers: vec![McpServerScope {
                server: McpCallServer::Dot,
                allow: vec![McpToolKind::Read],
                projects: Some(vec![project("deck")]),
                tools: Vec::new(),
            }],
        };
        let other = project("other");
        let write = McpToolKind::Write;
        scopes.widen(McpCallServer::Dot, "create_track", Some(&other));
        assert_eq!(
            scopes.decide(McpCallServer::Dot, "create_track", write, Some(&other)),
            McpScopeDecision::Allowed
        );
        assert_eq!(
            scopes.decide(
                McpCallServer::Dot,
                "create_track",
                write,
                Some(&project("deck"))
            ),
            McpScopeDecision::Allowed
        );
        assert!(matches!(
            scopes.decide(McpCallServer::Dot, "move_track", write, Some(&other)),
            McpScopeDecision::Outside(_)
        ));
        // 企画の分からない呼び出しを足すと、その道具だけ企画で絞らない。
        scopes.widen(McpCallServer::Dot, "send_to_session", None);
        assert_eq!(
            scopes.decide(
                McpCallServer::Dot,
                "send_to_session",
                McpToolKind::Send,
                None
            ),
            McpScopeDecision::Allowed
        );
    }

    #[test]
    fn a_short_file_reads_with_defaults() {
        let scopes: McpScopes =
            serde_json::from_str(r#"{"servers":[{"server":"cloud_track"}]}"#).unwrap();
        assert_eq!(
            scopes.servers[0],
            McpServerScope::open(McpCallServer::CloudTrack)
        );
    }
}
