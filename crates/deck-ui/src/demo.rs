//! 架空の見本のデータ（画面案と同じ内容）と、それを返す [`DeckClient`]。
//! `demo` の feature を付けたビルドの `?demo` と、画面のテストだけで使う。

use std::collections::VecDeque;

use deck_api::*;

use crate::{ClientError, ClientRequest, ClientResponse, DeckClient, RequestId, StateFetch};

fn before(now: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(now.unix_secs() - secs).expect("現在より少し前の時刻は範囲内")
}

fn work(project: &str, repo: &str, issue: u32) -> WorkRef {
    WorkRef {
        project: ProjectId(project.into()),
        repo: RepoRef {
            owner: "sample".into(),
            name: repo.into(),
        },
        issue: IssueNumber(issue),
    }
}

/// 閲覧の画面で最初に開く作業。
pub fn reading_work() -> WorkRef {
    work("plant-log", "plant-log", 9)
}

fn pr(number: u32, state: PrState) -> PrRef {
    PrRef {
        number,
        url: format!("https://github.com/sample/plant-log/pull/{number}"),
        state,
        head_sha: Some("3fa9c21d0000000000000000000000000000abcd".into()),
        ci: None,
        ci_note: None,
        origin: None,
    }
}

fn session(id: &str, state: SessionState, now: Timestamp) -> AgentSession {
    AgentSession {
        id: SessionId(id.into()),
        provider: Provider::ClaudeCode,
        role: Some(SessionRole::Work),
        ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
        state,
        observed: Some(SessionObservation {
            at: before(now, 20),
            source: ObservationSource::StreamJson,
        }),
        freshness: Freshness::Fresh,
        host: HostId("deck-server".into()),
        cwd: None,
        name: None,
        model: None,
        effort: None,
        permission_mode: None,
        cli_version: None,
        parent: None,
        usage: None,
        context_tokens: None,
        last_message_preview: None,
        started_at: None,
        restart_handling: None,
        paused_for_update: None,
        paused_hold: None,
    }
}

pub fn snapshot(now: Timestamp) -> StateSnapshot {
    let project = |id: &str, name: &str, priority| ProjectSummary {
        id: ProjectId(id.into()),
        name: name.into(),
        column: Column::InProgress,
        active: true,
        icon_version: None,
        priority: Some(priority),
        tags: vec![],
        kinds: vec![],
        tone: None,
        hue: None,
        repos: vec![],
        updated_at: Some(before(now, 600)),
    };
    let card = |issue, title: &str, column, priority, pr| WorkSummary {
        outside_author: None,
        triage: None,
        work: work("plant-log", "plant-log", issue),
        title: title.into(),
        column,
        priority: Some(priority),
        tags: vec![],
        pr,
        updated_at: Some(before(now, 900)),
    };
    let attention = |id: &str, kind, ask: &str, work, age| AttentionItem {
        id: AttentionId(id.into()),
        kind,
        status: AttentionStatus::Open,
        ask: ask.into(),
        options: vec![],
        multi_select: false,
        recommended: None,
        work: Some(work),
        session: None,
        permission: None,
        answer: None,
        created_at: before(now, age),
        resolved_at: None,
        deadline: None,
        on_timeout: deck_api::TimeoutDefault::Hold,
        premise: None,
        replaces: None,
        resolution: None,
        risk: None,
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: None,
        display: None,
        suggestion: None,
    };
    let mut permission = attention(
        "att-permission",
        AttentionKind::Permission,
        "Bash の実行を許可しますか",
        work("shelf-stock", "shelf-stock", 31),
        120,
    );
    permission.permission = Some(PermissionRequest {
        request_id: "req-1".into(),
        tool_name: "Bash".into(),
        tool_use_id: None,
        block_id: None,
        input_preview: "cargo run --bin migrate -- --dry-run".into(),
        truncation: None,
        blocked_path: None,
        cwd: None,
        approval: None,
    });
    let mut decision = attention(
        "att-decision",
        AttentionKind::Decision,
        "写真の保存先はどちらにしますか。",
        work("plant-log", "plant-log", 14),
        360,
    );
    decision.options = vec![
        "データのフォルダに置く（バックアップが1か所で済みます）".into(),
        "SQLite に埋め込む（移動は楽ですが、DB が大きくなります）".into(),
    ];
    decision.recommended = Some(0);
    let review = attention(
        "att-review",
        AttentionKind::ReviewRequest,
        "PR #22 の画面を確認してください",
        work("bike-care", "bike-care", 6),
        3600,
    );
    StateSnapshot {
        rev: Rev(100),
        generated_at: now,
        projects: vec![
            project("plant-log", "植物観察ログ", Priority::P0),
            project("shelf-stock", "棚の在庫帳", Priority::P1),
            project("bike-care", "自転車の整備記録", Priority::P2),
            ProjectSummary {
                active: false,
                ..project("old-prototype", "古い試作", Priority::P4)
            },
        ],
        works: vec![
            card(21, "地図に観察場所を出す", Column::Idea, Priority::P0, None),
            card(
                11,
                "種の名前を入力補完する",
                Column::Todo,
                Priority::P2,
                None,
            ),
            card(
                12,
                "記録を CSV で書き出す",
                Column::Todo,
                Priority::P2,
                None,
            ),
            card(
                18,
                "起動時の読み込みを速くする",
                Column::Todo,
                Priority::P3,
                None,
            ),
            card(
                14,
                "記録に写真を複数枚付ける",
                Column::InProgress,
                Priority::P1,
                None,
            ),
            card(
                17,
                "撮影日で並べ替える",
                Column::InProgress,
                Priority::P2,
                Some(pr(19, PrState::Draft)),
            ),
            card(
                9,
                "季節ごとの一覧を追加する",
                Column::Preview,
                Priority::P2,
                Some(pr(16, PrState::Open)),
            ),
            card(
                5,
                "観察の記録を保存する",
                Column::Done,
                Priority::P1,
                Some(pr(7, PrState::Merged)),
            ),
        ],
        sessions: vec![
            session("s14", SessionState::WaitingInput, now),
            session("s17", SessionState::Working, now),
            session("s9", SessionState::Idle, now),
        ],
        bindings: [("s14", 14), ("s17", 17), ("s9", 9)]
            .map(|(id, issue)| WorkBinding {
                target: BindingTarget::Work(work("plant-log", "plant-log", issue)),
                session: SessionId(id.into()),
            })
            .into(),
        attention: vec![permission, decision, review],
        agent_settings: Vec::new(),
        tracks: Vec::new(),
        dot_approvals: Vec::new(),
        idea_issue_settings: Vec::new(),
        merge_queue: Vec::new(),
        pr_reviews: Vec::new(),
        sources: vec![SourceStatus {
            held_writes: None,
            source: SourceKind::GitHub,
            state: FetchState::Ok,
            last_success_at: Some(before(now, 60)),
            message: None,
        }],
        said: vec![],
        steps: vec![],
        limit_waits: vec![],
        idle_projects: vec![],
        codex: None,
    }
}

pub fn work_detail(summary: WorkSummary, now: Timestamp) -> WorkDetail {
    let file = |path: &str, additions, deletions, patch: &str| PrFile {
        path: path.into(),
        additions,
        deletions,
        patch: Some(patch.into()),
        truncation: None,
    };
    WorkDetail {
        pr: summary.pr.clone().map(|pr| PrDetail {
            pr,
            title: "季節の絞り込みを追加".into(),
            body_markdown: "一覧の上に季節の切り替えを置いた。境目の月は設定ファイルで変更できる。".into(),
            files: vec![
                file(
                    "src/ui/season.rs",
                    86,
                    0,
                    "@@ -0,0 +1,6 @@\n+pub enum Season {\n+    Spring,\n+    Summer,\n+    Autumn,\n+    Winter,\n+}",
                ),
                file(
                    "src/ui/list.rs",
                    31,
                    17,
                    "@@ -12,3 +12,3 @@\n fn list() {\n-    show_all();\n+    show(season);\n }",
                ),
                file("src/config.rs", 11, 0, "@@ -1 +1,2 @@\n+season_start = 3"),
            ],
        }),
        summary,
        body_markdown: "## 目的\n\n去年の同じ季節に何を見たかを、すぐに振り返れるようにする。\n\n## 受入条件\n\n- 春・夏・秋・冬で記録を絞り込める\n- 季節の境目は設定で変えられる\n- 記録がない季節は、その旨を表示する".into(),
        fetched_at: before(now, 60),
    }
}

/// 見本のデータを返し、回答は受け付けたことにする。
pub struct DemoClient {
    now: fn() -> Timestamp,
    state: StateSnapshot,
    next: u32,
    ready: VecDeque<(RequestId, Result<ClientResponse, ClientError>)>,
}

impl DemoClient {
    pub fn new(now: fn() -> Timestamp) -> Self {
        Self {
            now,
            state: snapshot(now()),
            next: 0,
            ready: VecDeque::new(),
        }
    }

    fn not_found() -> ClientError {
        ClientError::Api(ApiError {
            hint: None,
            kind: ApiErrorKind::NotFound,
            message: "見本にありません".into(),
            approval_kind: None,
        })
    }
}

impl DeckClient for DemoClient {
    fn send(&mut self, request: ClientRequest) -> RequestId {
        self.next += 1;
        let id = RequestId(self.next);
        let now = (self.now)();
        let result = match request {
            ClientRequest::GetState { if_none_match } => {
                self.state.generated_at = now;
                Some(Ok(ClientResponse::State(
                    if if_none_match == Some(self.state.rev) {
                        StateFetch::NotModified
                    } else {
                        StateFetch::Changed(Box::new(self.state.clone()))
                    },
                )))
            }
            ClientRequest::GetWorkDetail { work } => Some(
                self.state
                    .works
                    .iter()
                    .find(|w| w.work == work)
                    .map(|summary| {
                        ClientResponse::WorkDetail(Box::new(work_detail(summary.clone(), now)))
                    })
                    .ok_or_else(Self::not_found),
            ),
            ClientRequest::AnswerAttention { id, request } => {
                Some(match self.state.attention.iter().position(|a| a.id == id) {
                    Some(index) => {
                        let mut item = self.state.attention.remove(index);
                        self.state.rev = Rev(self.state.rev.0 + 1);
                        item.status = AttentionStatus::Answered;
                        item.answer = Some(request.answer);
                        item.resolved_at = Some(now);
                        Ok(ClientResponse::AttentionAnswered(Box::new(item)))
                    }
                    None => Err(Self::not_found()),
                })
            }
            // 見本は変化しないので、出来事は送らない。
            // 見本の企画はアイコンを持たない。
            ClientRequest::GetProjectIcon { .. } => Some(Err(Self::not_found())),
            ClientRequest::RefreshSources => Some(
                self.state
                    .sources
                    .first()
                    .cloned()
                    .map(|status| ClientResponse::SourcesRefreshed(Box::new(status)))
                    .ok_or_else(Self::not_found),
            ),
            ClientRequest::Subscribe { .. } => None,
        };
        if let Some(result) = result {
            self.ready.push_back((id, result));
        }
        id
    }

    fn poll(&mut self) -> Option<(RequestId, Result<ClientResponse, ClientError>)> {
        self.ready.pop_front()
    }
}
