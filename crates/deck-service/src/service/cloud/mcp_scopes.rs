//! MCP の窓口の範囲の外の呼び出しを判断待ちにする、答えを設定に書き足す、画面の読み書き（#244）。
//!
//! 判定そのものは `crate::mcp::scopes`。ここは Service の中身（出来事の記録、Track の企画）を使う所だけ。
//!
//! 判断待ちの ID は `mcp-scope:<窓口>:<道具>:<企画（分からなければ ->）>:<開いた時刻>`。同じ窓口・道具・
//! 企画で開いているものがあれば失効させて出し直す（`replaces` でつなぐ）。選択肢は「今回は断る」（推す）
//! と「この道具をこの範囲に足す」。24時間で答えがなければ断るとして閉じる（呼び出しはもう断っているので、
//! 範囲はそのまま）。

use deck_api::*;
use deck_store::StoreError;
use serde_json::Value;

use super::super::attention_timeout::{ASK_DEADLINE_SECS, after, superseded};
use super::super::{Service, lock};
use crate::mcp::scopes::{self, ScopeCheck};

/// 推す選択肢：今回の呼び出しは断ったまま。
const DECLINE_OPTION: &str = "今回は断る";
/// もう1つの選択肢：この道具を範囲に足す。
const WIDEN_OPTION: &str = "この道具をこの範囲に足す";
/// 企画が分からないときに ID に入れる印。
const NO_PROJECT: &str = "-";

/// 範囲の外の呼び出しの判断待ちか。
pub(crate) fn is_mcp_scope_ask(id: &AttentionId) -> bool {
    id.0.starts_with(MCP_SCOPE_ASK_PREFIX)
}

/// 窓口・道具・企画で決まる ID の頭（開いた時刻の前まで、`:` で終わる）。
fn ask_head(server: McpCallServer, tool: &str, project: Option<&ProjectId>) -> String {
    format!(
        "{MCP_SCOPE_ASK_PREFIX}{}:{tool}:{}:",
        scopes::server_key(server),
        project.map_or(NO_PROJECT, |p| p.0.as_str())
    )
}

/// ID から窓口・道具・企画を読む。
fn parse_ask(id: &AttentionId) -> Option<(McpCallServer, String, Option<ProjectId>)> {
    let rest = id.0.strip_prefix(MCP_SCOPE_ASK_PREFIX)?;
    let (rest, _opened) = rest.rsplit_once(':')?;
    let (server, rest) = rest.split_once(':')?;
    let (tool, project) = rest.split_once(':')?;
    let project = (project != NO_PROJECT).then(|| ProjectId(project.to_string()));
    Some((scopes::server_of_key(server)?, tool.to_string(), project))
}

impl Service {
    /// 呼び出しの企画：引数の `project`、引数の `track` の企画、呼び手の企画の順に探す。
    pub(crate) fn mcp_call_project(
        &self,
        arguments: &Value,
        caller_project: &dyn Fn() -> Option<ProjectId>,
    ) -> Option<ProjectId> {
        let named = |key: &str| arguments[key].as_str().filter(|text| !text.is_empty());
        if let Some(project) = named("project") {
            return Some(ProjectId(project.to_string()));
        }
        if let Some(track) = named("track") {
            let found = lock(&self.inner).store.state().ok().and_then(|state| {
                state
                    .tracks
                    .into_iter()
                    .find(|t| t.id.0 == track)
                    .map(|t| t.project)
            });
            if found.is_some() {
                return found;
            }
        }
        caller_project()
    }

    /// 範囲の外の呼び出しの判断待ちを出す（同じ窓口・道具・企画で開いているものは失効させて出し直す）。
    /// 統括 bot の呼び出しは、bot の停止中（#773）は出さずに `None` を返す。
    pub(crate) fn ask_mcp_scope(
        &self,
        check: &ScopeCheck<'_>,
        kind: McpToolKind,
        project: Option<&ProjectId>,
        reason: &str,
    ) -> Result<Option<AttentionId>, StoreError> {
        let head = ask_head(check.server, check.tool, project);
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        if check.server == McpCallServer::Dot && !self.bot_running() {
            return Ok(None);
        }
        let open: Vec<AttentionId> = inner
            .store
            .state()?
            .open_attention
            .into_iter()
            .filter(|item| item.id.0.starts_with(&head))
            .map(|item| item.id)
            .collect();
        let item = scope_item(check, kind, project, reason, now, open.last().cloned());
        let id = item.id.clone();
        if open.contains(&id) {
            // 同じ秒に同じ呼び出しが重なった。開いている判断待ちがそのまま答えになる。
            return Ok(Some(id));
        }
        let mut events: Vec<DeckEvent> = open.iter().map(|id| superseded(id, now)).collect();
        events.push(DeckEvent::AttentionOpened(item));
        self.record_all(&mut inner, now, events)?;
        eprintln!(
            "deck-service: MCP の範囲の外の呼び出しを実行せず聞いた（{} の {:?}、{}）",
            scopes::server_label(check.server),
            check.tool,
            id.0
        );
        Ok(Some(id))
    }

    /// 範囲の外の判断待ちの答え。「足す」なら `mcp-scopes.json` に書き足す（断るなら何もしない）。
    pub(crate) fn deliver_mcp_scope_answer(&self, item: &AttentionItem) {
        let widen = matches!(
            &item.answer,
            Some(AttentionAnswer::Choice(choice)) if choice.indexes == [1]
        );
        if !widen {
            return;
        }
        let (Some((server, tool, project)), Some(data_dir)) =
            (parse_ask(&item.id), self.mcp_calls.data_dir())
        else {
            return;
        };
        let loaded = scopes::load(data_dir);
        let Some(mut current) = loaded.scopes else {
            // ファイルがない・読めないなら全部通しているので、足すものはない。
            return;
        };
        current.widen(server, &tool, project.as_ref());
        match scopes::save(data_dir, &current) {
            Ok(()) => eprintln!(
                "deck-service: MCP の範囲に {} の {tool:?} を足した（{}）",
                scopes::server_label(server),
                item.id.0
            ),
            Err(error) => eprintln!("deck-service: MCP の範囲の設定を書けない: {error}"),
        }
    }

    /// `GET /v2/mcp-scopes`。
    pub fn mcp_scopes(&self) -> McpScopesView {
        let loaded = self
            .mcp_calls
            .data_dir()
            .map(scopes::load)
            .unwrap_or_default();
        McpScopesView {
            exists: loaded.exists,
            error: loaded.error,
            scopes: loaded.scopes.unwrap_or_default(),
            tools: scopes::all_entries(self),
        }
    }

    /// `PUT /v2/mcp-scopes`。窓口が重なっていたら断る。
    pub fn save_mcp_scopes(&self, request: &McpScopes) -> Result<McpScopesView, ApiError> {
        let invalid = |message: String| ApiError {
            hint: None,
            kind: ApiErrorKind::Invalid,
            message,
            approval_kind: None,
        };
        for (at, scope) in request.servers.iter().enumerate() {
            if request.servers[..at]
                .iter()
                .any(|s| s.server == scope.server)
            {
                return Err(invalid(format!(
                    "{} が2回ある",
                    scopes::server_label(scope.server)
                )));
            }
        }
        let data_dir = self
            .mcp_calls
            .data_dir()
            .ok_or_else(|| invalid("設定を置く場所がない".into()))?;
        scopes::save(data_dir, request).map_err(|error| ApiError {
            hint: None,
            kind: ApiErrorKind::Internal,
            message: format!("MCP の範囲の設定を書けない: {error}"),
            approval_kind: None,
        })?;
        Ok(self.mcp_scopes())
    }
}

/// 範囲の外の判断待ち。
fn scope_item(
    check: &ScopeCheck<'_>,
    kind: McpToolKind,
    project: Option<&ProjectId>,
    reason: &str,
    now: Timestamp,
    replaces: Option<AttentionId>,
) -> AttentionItem {
    let who = check
        .caller
        .map(|caller| format!("（{caller}）"))
        .unwrap_or_default();
    let target = project.map_or_else(
        || "企画の分からない呼び出し".to_string(),
        |p| format!("企画 {} について", p.0),
    );
    let widen_note = if project.is_some() {
        "足すと、この道具はこの企画で通るようになります"
    } else {
        "企画の分からない呼び出しなので、足すとこの道具は企画で絞らずに通るようになります"
    };
    AttentionItem {
        id: AttentionId(format!(
            "{}{:x}",
            ask_head(check.server, check.tool, project),
            now.unix_secs()
        )),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: format!(
            "{}{who}が道具 {}（{}）を{target}呼びましたが、MCP の範囲の外なので実行しませんでした（{reason}）。\
             今回は断るか、この道具を範囲に足すかを選んでください。{widen_note}（mcp-scopes.json に書き足します。\
             今回の呼び出しはやり直しません）。",
            scopes::server_label(check.server),
            check.tool,
            kind.label(),
        ),
        options: vec![DECLINE_OPTION.into(), WIDEN_OPTION.into()],
        multi_select: false,
        recommended: Some(0),
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        deadline: after(now, ASK_DEADLINE_SECS),
        on_timeout: TimeoutDefault::Cancel,
        premise: Some(format!(
            "引数: {}",
            crate::mcp_calls::summarize_arguments(check.arguments)
        )),
        replaces,
        resolution: None,
        risk: Some(RiskTier::ReversibleWrite),
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: Some(ReversalPlan {
            reversibility: Reversibility::Instant,
            how: Some("稼働状況の「MCP の道具の範囲」で、足した道具を「窓口に従う」に戻す".into()),
            until: None,
        }),
        display: None,
        suggestion: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_id_carries_the_server_tool_and_project() {
        let project = ProjectId("deck".into());
        let id = AttentionId(format!(
            "{}1f",
            ask_head(McpCallServer::CloudTrack, "report_progress", Some(&project))
        ));
        assert!(is_mcp_scope_ask(&id));
        assert_eq!(
            parse_ask(&id),
            Some((
                McpCallServer::CloudTrack,
                "report_progress".into(),
                Some(project)
            ))
        );
        let id = AttentionId(format!(
            "{}1f",
            ask_head(McpCallServer::Duet, "send_to_dot", None)
        ));
        assert_eq!(
            parse_ask(&id),
            Some((McpCallServer::Duet, "send_to_dot".into(), None))
        );
    }
}
