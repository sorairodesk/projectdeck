//! 試験の共通部品。サービスを立てる harness と、区画をまたいで使う補助。

pub use axum::Router;
pub use axum::body::Body;
pub use axum::http::{Request, StatusCode, header};
pub use axum::response::Response;
pub use deck_agent::DotPolicy;
pub use deck_agent::fake::{FakeAgentRuntime, FakeIdeaDrafter, RuntimeCall};
pub use deck_agent::{
    AgentError, AgentRuntime, ImageInput, LaunchSpec, PauseStop, PauseView, PermissionDecision,
    PoolLimits, ProcessPool, RemoteHost, SshKeys, StartFrom, StartedSession, WaitingMessages,
};
pub use deck_api::*;
pub use deck_service::{
    CLOUD_MCP_PATH, Clock, CloudAccess, DUET_MCP_PATH, DefaultModels, Deps, DeviceSettings,
    Devices, DotSettings, GLOBAL_COORDINATOR, HostMonitor, HostProbe, HostSample, MCP_USAGE_PATH,
    ProcRow, RemoteDevice, Service, WorkdirError, WorkdirFailure, cloud_router, mcp_router, router,
    router_with_web,
};
pub use deck_sources::fake::{FakeAgentSource, FakeWorkSource};
pub use deck_sources::{
    AgentSource, CommandOutput, CommandRunner, Exclusions, Fetched, GhAccounts, GitHubBoard,
    GitHubIssueWriter, ProjectConfig, SourceError, TranscriptReader, WorkSource,
};
pub use deck_store::fake::MemoryStore;
pub use deck_store::{
    BoardRef, BoardSyncStore, DeckStore, IconStore, IdeaStore, SqliteStore, StoreLocation,
};
pub use http_body_util::BodyExt;
pub use serde::Serialize;
pub use serde::de::DeserializeOwned;
pub use std::collections::{HashMap, HashSet, VecDeque};
pub use std::io::Read;
pub use std::path::PathBuf;
pub use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
pub use std::sync::{Arc, Mutex};
pub use std::time::Duration;
pub use tower::ServiceExt;

pub const T0: i64 = 1_796_117_400;

pub fn at(unix_secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(unix_secs).unwrap()
}

pub struct TestClock(pub AtomicI64);

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        at(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Default)]
pub struct RuntimeState {
    /// 起動しても出来事を出さない（保存に失敗してセッションが残らない場合の代わり）。
    pub silent_start: bool,
    pub fake: FakeAgentRuntime,
    pub pending: VecDeque<DeckEvent>,
    pub seq: u32,
    /// 別の端末で起動したセッションの端末。終えたときの出来事にも付ける。
    pub hosts: HashMap<SessionId, HostId>,
    /// 起動したセッションの役割。終えたときの出来事にも付ける。
    pub roles: HashMap<SessionId, SessionRole>,
    /// 発言を渡したときに続けて出す出来事（本物はターンの途中になる）。
    pub on_send: HashMap<SessionId, Vec<DeckEvent>>,
    /// 送った発言を、本物のプールの順番待ちに入ったときと同じ返事（ターンの ID がまだない）にする。
    pub queued_sends: bool,
    /// 送った発言を、本物と同じく利用者の側の発言として出す（ふだんは返事の役で出す）。
    pub sends_as_user: bool,
    /// 閉じたときに出す出来事（本物の CLI が閉じるときに権限の確認を取り下げるのを真似る）。
    pub on_close: HashMap<SessionId, Vec<DeckEvent>>,
    /// 権限の確認を保留にしてよいことにする（本物は `work-autonomy` の会話だけ、#841）。閉じる出来事に、本物と
    /// 同じく答えを付ける。
    pub holdable: bool,
    /// 次の権限の確認への答えを、この失敗にする（CLI に何も渡していない）。
    pub fail_permission: Option<AgentError>,
    /// 権限の確認に答えたときに、続けて出す出来事（答えの途中でほかの状態が変わる場合の代わり）。
    pub on_permission: Vec<DeckEvent>,
    /// 次の取り出しで渡す実行の記録（#160）。
    pub spans: Vec<TraceSpan>,
    /// 裏の作業が動いているセッション（#807）。
    pub background: Vec<SessionId>,
    /// bot の仕事を受けたと記録された実行（#773）。
    pub bot_work: Vec<SessionId>,
    /// 今すぐ動かせないことにする実行（枠が空いていない、#773）。
    pub no_room: bool,
    /// 次の送信を、この失敗にする（渡していない）。
    pub fail_send: Option<AgentError>,
    /// 届いたか分からない失敗のあと、本物と同じくその実行に印を残す（[`AgentRuntime::write_unknown`]）。
    pub keep_unknown: bool,
    pub write_unknown: HashSet<SessionId>,
    /// 作業中に割り込めないセッション（[`AgentRuntime::can_send_now`]）。
    pub no_interrupt: HashSet<SessionId>,
    /// 閉じても消えないプロセス。
    pub stuck: Vec<SessionId>,
    /// 閉じている間に、一時停止で止まったと知らせるもの。
    pub stops_on_close: Vec<PauseStop>,
    /// 置き忘れの裏の作業を止めるよう頼まれた回数。
    pub leftover_asks: usize,
}

/// [`FakeAgentRuntime`] に、本物の deck-agent が出す出来事を足した差し替え。
#[derive(Clone, Default)]
pub struct TestRuntime(pub Arc<Mutex<RuntimeState>>);

impl TestRuntime {
    pub fn push(&self, event: DeckEvent) {
        self.0.lock().unwrap().pending.push_back(event);
    }

    pub fn calls(&self) -> Vec<RuntimeCall> {
        self.0.lock().unwrap().fake.calls.clone()
    }
}

impl AgentRuntime for TestRuntime {
    fn executor_name(&self) -> &'static str {
        deck_agent::ClaudeCodeExecutor::NAME
    }

    fn live_sessions(&self) -> Vec<SessionId> {
        self.0.lock().unwrap().fake.live_sessions()
    }

    fn parked_sessions(&self) -> Vec<SessionId> {
        self.0.lock().unwrap().fake.parked_sessions()
    }

    fn set_pausing(&mut self, id: &SessionId, pausing: bool) -> Result<(), AgentError> {
        self.0.lock().unwrap().fake.set_pausing(id, pausing)
    }

    fn pause_view(&self, id: &SessionId) -> Option<PauseView> {
        self.0.lock().unwrap().fake.pause_view(id)
    }

    fn take_stops(&mut self) -> Vec<PauseStop> {
        self.0.lock().unwrap().fake.take_stops()
    }

    fn unstarted_sessions(&self) -> Vec<SessionId> {
        self.0.lock().unwrap().fake.unstarted_sessions()
    }

    fn take_waiting(&mut self) -> Vec<WaitingMessages> {
        self.0.lock().unwrap().fake.take_waiting()
    }

    fn unreaped(&self) -> Vec<SessionId> {
        self.0.lock().unwrap().stuck.clone()
    }

    fn left_nothing(&self, id: &SessionId) -> bool {
        self.0.lock().unwrap().fake.left_nothing(id)
    }

    fn stop_leftover(&mut self) -> bool {
        self.0.lock().unwrap().leftover_asks += 1;
        false
    }

    fn background_sessions(&self) -> Vec<SessionId> {
        self.0.lock().unwrap().background.clone()
    }

    fn write_unknown(&self, id: &SessionId) -> bool {
        self.0.lock().unwrap().write_unknown.contains(id)
    }

    fn start(&mut self, spec: LaunchSpec) -> Result<StartedSession, AgentError> {
        let mut state = self.0.lock().unwrap();
        let role = spec.role;
        let cwd = spec.cwd.display().to_string();
        let effort = spec.effort;
        let remote = spec.remote.as_ref().map(|remote| remote.host.clone());
        let started = state.fake.start(spec)?;
        if state.silent_start {
            return Ok(started);
        }
        let mut session = session(&started.id.0, SessionState::Idle);
        session.ownership = Ownership::Owned(OwnedProcess { pid: started.pid });
        session.role = Some(role);
        state.roles.insert(started.id.clone(), role);
        session.cwd = Some(cwd);
        session.effort = effort;
        if let Some(host) = remote {
            state.hosts.insert(started.id.clone(), host.clone());
            session.host = host;
        }
        state.pending.push_back(DeckEvent::SessionUpdated(session));
        Ok(started)
    }

    fn send(&mut self, id: &SessionId, text: &str) -> Result<SendOutcome, AgentError> {
        self.send_with_images(id, text, &[])
    }

    fn send_with_images(
        &mut self,
        id: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        let mut state = self.0.lock().unwrap();
        if let Some(error) = state.fail_send.take() {
            if state.keep_unknown && error == AgentError::DeliveryUnknown {
                state.write_unknown.insert(id.clone());
            }
            return Err(error);
        }
        let mut outcome = state.fake.send_with_images(id, text, images)?;
        if state.queued_sends {
            outcome.turn_id = None;
            outcome.queued = true;
        }
        state.seq += 1;
        let mut message = message(&id.0, state.seq, vec![text_block(text)]);
        if state.sends_as_user {
            message.role = MessageRole::User;
        }
        state.pending.push_back(DeckEvent::MessageAppended(message));
        let after = state.on_send.remove(id).unwrap_or_default();
        state.pending.extend(after);
        Ok(outcome)
    }

    fn can_send_now(&self, id: &SessionId) -> bool {
        !self.0.lock().unwrap().no_interrupt.contains(id)
    }

    fn send_now(
        &mut self,
        id: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        let mut state = self.0.lock().unwrap();
        if let Some(error) = state.fail_send.take() {
            return Err(error);
        }
        state.fake.send_now(id, text, images)
    }

    fn mark_bot_work(&mut self, id: &SessionId) -> Result<(), AgentError> {
        self.0.lock().unwrap().bot_work.push(id.clone());
        Ok(())
    }

    fn can_run_now(&self, _: &SessionId) -> bool {
        !self.0.lock().unwrap().no_room
    }

    fn answer_permission(
        &mut self,
        id: &SessionId,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), AgentError> {
        let mut state = self.0.lock().unwrap();
        // deck-agent と同じく、期限で断ったものは期限切れとして閉じる。
        let resolution = matches!(decision, PermissionDecision::Expire { .. })
            .then_some(AttentionResolution::Expired);
        if let Some(error) = state.fail_permission.take() {
            return Err(error);
        }
        let answer = state.holdable.then(|| match &decision {
            PermissionDecision::Allow { .. } => allow(),
            PermissionDecision::Deny { message } | PermissionDecision::Expire { message } => {
                AttentionAnswer::Deny(DenyAnswer {
                    message: message.clone(),
                })
            }
        });
        state.fake.answer_permission(id, request_id, decision)?;
        state
            .pending
            .push_back(DeckEvent::AttentionResolved(AttentionResolved {
                id: AttentionId(format!("a-{request_id}")),
                status: AttentionStatus::Answered,
                answer,
                resolved_at: at(T0),
                resolution,
            }));
        let changes = std::mem::take(&mut state.on_permission);
        state.pending.extend(changes);
        Ok(())
    }

    fn may_hold(&self, _: &SessionId, _: &str) -> bool {
        self.0.lock().unwrap().holdable
    }

    fn interrupt(&mut self, id: &SessionId) -> Result<(), AgentError> {
        self.0.lock().unwrap().fake.interrupt(id)
    }

    fn close(&mut self, id: &SessionId) -> Result<(), AgentError> {
        let mut state = self.0.lock().unwrap();
        let stops = std::mem::take(&mut state.stops_on_close);
        state.fake.pending_stops.extend(stops);
        if state.stuck.contains(id) {
            return Err(AgentError::NotReaped);
        }
        state.fake.close(id)?;
        let closing = state.on_close.remove(id).unwrap_or_default();
        state.pending.extend(closing);
        if state.silent_start {
            return Ok(());
        }
        let mut session = session(&id.0, SessionState::Done);
        session.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        session.role = state.roles.get(id).copied();
        if let Some(host) = state.hosts.get(id) {
            session.host = host.clone();
        }
        state.pending.push_back(DeckEvent::SessionUpdated(session));
        Ok(())
    }

    fn drain_limits(&mut self) -> Vec<deck_agent::LimitSeen> {
        self.0.lock().unwrap().fake.drain_limits()
    }

    fn drain_events(&mut self) -> Vec<DeckEvent> {
        self.0.lock().unwrap().pending.drain(..).collect()
    }

    fn drain_spans(&mut self) -> Vec<TraceSpan> {
        std::mem::take(&mut self.0.lock().unwrap().spans)
    }
}

#[derive(Clone, Default)]
pub struct SharedAgents(pub Arc<Mutex<FakeAgentSource>>);

impl AgentSource for SharedAgents {
    fn fetch_sessions(&self, now: Timestamp) -> Result<Fetched<AgentSession>, SourceError> {
        self.0.lock().unwrap().fetch_sessions(now)
    }
}

pub fn detail() -> WorkDetail {
    WorkDetail {
        summary: work_summary(1, Column::Todo),
        body_markdown: "本文".into(),
        pr: Some(PrDetail {
            pr: pr(PrState::Open),
            title: "t".into(),
            body_markdown: String::new(),
            files: vec![PrFile {
                path: "a.rs".into(),
                additions: 1,
                deletions: 0,
                patch: Some("+x".into()),
                truncation: None,
            }],
        }),
        fetched_at: at(T0),
    }
}

pub fn session(id: &str, state: SessionState) -> AgentSession {
    // 再開の確認で作業フォルダの実在を見るので、実在する場所を指す。
    let _ = std::fs::create_dir_all("/tmp/deck-test-x");
    AgentSession {
        id: SessionId(id.into()),
        provider: Provider::ClaudeCode,
        role: None,
        ownership: Ownership::External(ExternalSession {
            source: ExternalSource::AgentsCli,
        }),
        state,
        observed: Some(SessionObservation {
            at: at(T0),
            source: ObservationSource::AgentsCli,
        }),
        freshness: Freshness::Fresh,
        host: HostId("h".into()),
        cwd: Some("/tmp/deck-test-x".into()),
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

pub fn text_block(text: &str) -> ContentBlock {
    ContentBlock::Text(TextBlock { text: text.into() })
}

pub fn message(session: &str, seq: u32, blocks: Vec<ContentBlock>) -> ConversationMessage {
    ConversationMessage {
        attachments: Vec::new(),
        session: SessionId(session.into()),
        seq,
        role: MessageRole::Assistant,
        blocks,
        at: at(T0),
        turn_id: None,
        uuid: None,
        parent_uuid: None,
        parent_tool_use_id: None,
    }
}

pub fn project() -> ProjectSummary {
    ProjectSummary {
        id: ProjectId("p".into()),
        name: "P".into(),
        column: Column::Todo,
        active: true,
        icon_version: None,
        priority: None,
        tags: vec![],
        kinds: vec![],
        tone: None,
        hue: None,
        repos: vec![],
        updated_at: None,
    }
}

pub fn work_ref(issue: u32) -> WorkRef {
    WorkRef {
        project: ProjectId("p".into()),
        repo: RepoRef {
            owner: "o".into(),
            name: "r".into(),
        },
        issue: IssueNumber(issue),
    }
}

/// 作業の要約。GitHub の「採用」ラベルを付けておく（ラベルを外す試験は自分で外す）。bot が承認なしに
/// 始める条件はラベルではなく Track の列なので、始める試験は [`adopt`] で Track を Todo に上げる。
pub fn work_summary(issue: u32, column: Column) -> WorkSummary {
    WorkSummary {
        outside_author: None,
        triage: None,
        work: work_ref(issue),
        title: "W".into(),
        column,
        priority: None,
        tags: vec![Tag("採用".into())],
        pr: None,
        updated_at: None,
    }
}

pub fn pr(state: PrState) -> PrRef {
    PrRef {
        number: 7,
        url: "https://example.invalid/7".into(),
        state,
        head_sha: None,
        ci: None,
        ci_note: None,
        origin: None,
    }
}

pub fn permission(id: &str, session: &str) -> AttentionItem {
    let mut item = attention(&format!("a-{id}"), AttentionKind::Permission);
    item.session = Some(SessionId(session.into()));
    item.permission = Some(PermissionRequest {
        request_id: id.into(),
        tool_name: "Bash".into(),
        tool_use_id: None,
        block_id: None,
        input_preview: "{}".into(),
        truncation: None,
        blocked_path: None,
        cwd: None,
        approval: None,
    });
    item
}

pub fn attention(id: &str, kind: AttentionKind) -> AttentionItem {
    AttentionItem {
        id: AttentionId(id.into()),
        kind,
        status: AttentionStatus::Open,
        ask: "どうする".into(),
        options: vec![],
        multi_select: false,
        recommended: None,
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: at(T0),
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
    }
}

/// 作業の一覧を取得した回数を数える。取得元はテストの途中で変えられるように共有する。
pub struct CountedWorks(
    pub Arc<Mutex<FakeWorkSource>>,
    pub Arc<AtomicUsize>,
    pub Arc<AtomicUsize>,
    pub PrReadHook,
);

/// 次の [`WorkSource::fetch_pr`] が読む前に1回だけ呼ぶ（読んでいる間に起きることを試すため）。
pub type PrReadHook = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

impl WorkSource for CountedWorks {
    fn fetch_projects(&self) -> Result<Fetched<ProjectSummary>, SourceError> {
        self.0.lock().unwrap().fetch_projects()
    }

    fn fetch_works(&self) -> Result<Fetched<WorkSummary>, SourceError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.lock().unwrap().fetch_works()
    }

    fn fetch_work_detail(&self, work: &WorkRef) -> Result<WorkDetail, SourceError> {
        self.2.fetch_add(1, Ordering::SeqCst);
        self.0.lock().unwrap().fetch_work_detail(work)
    }

    fn fetch_pr(&self, repo: &RepoRef, number: u32) -> Result<PrRef, SourceError> {
        let hook = self.3.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
        self.0.lock().unwrap().fetch_pr(repo, number)
    }
}

pub struct Harness {
    pub github: TestGitHub,
    /// 企画と作業の取得元。失敗させるテストが書き換える。
    pub works: Arc<Mutex<FakeWorkSource>>,
    pub work_fetches: Arc<AtomicUsize>,
    pub detail_fetches: Arc<AtomicUsize>,
    /// 次に作業の PR を1つ読む前に1回だけ呼ぶ。
    pub before_pr_read: PrReadHook,
    pub service: Arc<Service>,
    pub app: Router,
    pub runtime: TestRuntime,
    pub agents: SharedAgents,
    pub clock: Arc<TestClock>,
    pub home: tempfile::TempDir,
    pub media: FakeMedia,
    pub drafter: FakeIdeaDrafter,
    pub picker: deck_agent::FakeWeeklyPicker,
    /// 入れると、作業の作業フォルダはこのわけで用意できない。
    pub folder_fails: Arc<Mutex<Option<WorkdirError>>>,
}

/// Idea の書き込み先の偽の GitHub。作った Issue を覚える。
#[derive(Clone, Default)]
pub struct TestGitHub(pub Arc<Mutex<GitHubState>>);

#[derive(Default)]
pub struct GitHubState {
    /// 実行した `gh` の引数。
    pub calls: Vec<Vec<String>>,
    /// 作った Issue の本文。番号は [`FIRST_NUMBER`] から。
    pub issues: Vec<String>,
    /// 作成の応答を失敗にする。`created_anyway` なら Issue はできている（応答だけが失われた）。
    pub fail_create: bool,
    pub created_anyway: bool,
    /// 看板の列の書き込みを失敗にする。
    pub fail_column: bool,
    /// 看板の列を書く前の読み取りを失敗にする。
    pub unreadable_board: bool,
    /// 書いたコメント（Issue の API のパスと本文）と、足したラベル（パスとラベル）（#163）。
    pub comments: Vec<(String, String)>,
    pub labels: Vec<(String, String)>,
    /// コメントの書き込みを失敗にする。
    pub fail_comment: bool,
    /// コメントの失敗を返しても、GitHub の側では書けている（応答だけが失われた）。
    pub commented_anyway: bool,
    /// 失敗を、GitHub が断ったことにする（結果が分からないのではなく、反映されない）。
    pub refused: bool,
    /// ラベルを足すのを失敗にする。
    pub fail_label: bool,
    /// 次の書き込みを `gh` が送っている間に、1回だけ呼ぶ。
    pub during_write: Option<Box<dyn FnOnce() + Send>>,
    /// この番号の Issue へのコメントだけを失敗にする。
    pub fail_comment_on: Option<u32>,
    /// `Some` なら、このリポジトリ（`o/r` など）の一覧にだけ Issue が出る。
    pub issues_in: Option<String>,
}

impl TestGitHub {
    pub fn state(&self) -> std::sync::MutexGuard<'_, GitHubState> {
        self.0.lock().unwrap()
    }

    pub fn writer(&self, repos: Vec<RepoRef>) -> GitHubIssueWriter {
        let config = ProjectConfig {
            id: ProjectId("p".into()),
            name: "P".into(),
            column: Column::Todo,
            priority: None,
            tags: vec![],
            repos,
            board: Some(GitHubBoard {
                owner: "o".into(),
                number: 3,
            }),
        };
        GitHubIssueWriter::with_runner(vec![config], Box::new(self.clone()))
    }
}

/// 偽の GitHub が最初に付ける Issue の番号。ハーネスが最初から持つカードと重ならない値。
pub const FIRST_NUMBER: usize = 101;

pub fn issue_json(number: usize, body: &str) -> serde_json::Value {
    serde_json::json!({
        "number": number,
        "html_url": format!("https://github.com/o/r/issues/{number}"),
        "body": body,
    })
}

impl CommandRunner for TestGitHub {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        assert_eq!(program, "gh");
        if !args.contains(&"--paginate") {
            let hook = self.state().during_write.take();
            if let Some(hook) = hook {
                hook();
            }
        }
        let mut state = self.state();
        let refused = state.refused;
        state
            .calls
            .push(args.iter().map(|a| a.to_string()).collect());
        let failed = || {
            Ok(CommandOutput {
                code: Some(1),
                stdout: String::new(),
                stderr: if refused { "gh: no (HTTP 422)" } else { "boom" }.into(),
            })
        };
        let ok = |value: serde_json::Value| {
            Ok(CommandOutput {
                code: Some(0),
                stdout: value.to_string(),
                stderr: String::new(),
            })
        };
        if args[..2] == ["api", "graphql"] {
            // ボードの列：ID を引く読み取り、項目を足す変更、欄を書く変更。
            let sends = |what: &str| args.iter().any(|arg| arg.contains(what));
            if sends("query=query") {
                return match state.unreadable_board {
                    true => failed(),
                    false => ok(serde_json::json!({ "data": {
                        "repositoryOwner": { "projectV2": { "id": "P", "field": {
                            "id": "F", "options": [{ "id": "idea-option", "name": "Idea" }],
                        } } },
                        "repository": { "issueOrPullRequest": { "id": "I" } },
                    } })),
                };
            }
            if state.fail_column {
                return failed();
            }
            let item = serde_json::json!({ "id": "T", "updatedAt": "2026-12-13T05:00:00Z" });
            return ok(match sends("addProjectV2ItemById") {
                true => serde_json::json!({ "data": { "addProjectV2ItemById": { "item": item } } }),
                false => serde_json::json!({ "data": {
                    "updateProjectV2ItemFieldValue": { "projectV2Item": item },
                } }),
            });
        }
        if args[0] == "api" && args[1].ends_with("/comments") {
            let issue = format!("/issues/{}/", state.fail_comment_on.unwrap_or(0));
            let fail = state.fail_comment || args[1].contains(&issue);
            if fail && !state.commented_anyway {
                return failed();
            }
            let body = args
                .iter()
                .find_map(|arg| arg.strip_prefix("body="))
                .expect("コメントには本文がある");
            state.comments.push((args[1].to_string(), body.to_string()));
            if fail {
                return failed();
            }
            let id = state.comments.len();
            let issue = args[1].trim_end_matches("/comments").replace("repos/", "");
            return ok(serde_json::json!({
                "html_url": format!("https://github.com/{issue}#issuecomment-{id}"),
                "created_at": "2026-12-13T05:00:00Z",
            }));
        }
        if args[0] == "api" && args[1].contains("/comments?") {
            let path = args[1].split('?').next().unwrap();
            let comments: Vec<_> = state
                .comments
                .iter()
                .enumerate()
                .filter(|(_, (at, _))| at == path)
                .map(|(id, (_, body))| {
                    serde_json::json!({
                        "html_url": format!("https://github.com/#issuecomment-{}", id + 1),
                        "created_at": "2026-12-13T05:00:00Z",
                        "body": body,
                    })
                })
                .collect();
            return ok(serde_json::json!([comments]));
        }
        if args[0] == "api" && args[1].ends_with("/labels") {
            if state.fail_label {
                return failed();
            }
            let label = args
                .iter()
                .find_map(|arg| arg.strip_prefix("labels[]="))
                .expect("ラベルの名前がある");
            state.labels.push((args[1].to_string(), label.to_string()));
            return ok(serde_json::json!([]));
        }
        if args[0] == "api" && args[1].contains("/labels?") {
            let path = args[1].split('?').next().unwrap();
            let names = state.labels.iter().filter(|(at, _)| at == path);
            let names: Vec<_> = names
                .map(|(_, name)| serde_json::json!({ "name": name }))
                .collect();
            return ok(serde_json::json!(names));
        }
        let elsewhere = |repo: &String| !args[1].contains(&format!("repos/{repo}/issues?"));
        if args.contains(&"--paginate") && state.issues_in.as_ref().is_some_and(elsewhere) {
            return ok(serde_json::json!([[]]));
        }
        if args.contains(&"--paginate") {
            let issues: Vec<_> = (FIRST_NUMBER..)
                .zip(&state.issues)
                .map(|(number, body)| issue_json(number, body))
                .collect();
            return ok(serde_json::json!([issues]));
        }
        let body = args
            .iter()
            .find_map(|arg| arg.strip_prefix("body="))
            .expect("作成の要求には本文がある");
        if !state.fail_create || state.created_anyway {
            state.issues.push(body.to_string());
        }
        if state.fail_create {
            return failed();
        }
        ok(issue_json(FIRST_NUMBER + state.issues.len() - 1, body))
    }
}

pub fn harness_with(store: impl DeckStore + 'static) -> Harness {
    harness_in(store, None)
}

/// `dots_dir` は統括 dot の記憶の置き場所。省くとテストごとの一時フォルダ。
pub fn harness_in(store: impl DeckStore + 'static, dots_dir: Option<PathBuf>) -> Harness {
    harness_built(store, dots_dir, false, None)
}

pub fn harness_built(
    store: impl DeckStore + 'static,
    dots_dir: Option<PathBuf>,
    work_folders: bool,
    idle_stop_secs: Option<u32>,
) -> Harness {
    harness_full(
        store,
        dots_dir,
        work_folders,
        idle_stop_secs,
        Devices::none(),
    )
}

pub fn harness_full(
    store: impl DeckStore + 'static,
    dots_dir: Option<PathBuf>,
    work_folders: bool,
    idle_stop_secs: Option<u32>,
    devices: Devices,
) -> Harness {
    harness_with_accounts(
        store,
        dots_dir,
        work_folders,
        idle_stop_secs,
        devices,
        GhAccounts::default(),
    )
}

/// `gh_accounts`（設定の `github_accounts`）を決めた Harness。
pub fn harness_with_accounts(
    store: impl DeckStore + 'static,
    dots_dir: Option<PathBuf>,
    work_folders: bool,
    idle_stop_secs: Option<u32>,
    devices: Devices,
    gh_accounts: GhAccounts,
) -> Harness {
    // 作業用のセッションは権限の確認を省く設定にして、会話用には効かないことも確かめる。
    let models = DefaultModels {
        work_permission_mode: Some("bypassPermissions".into()),
        ..DefaultModels::default()
    };
    harness_with_models(
        store,
        dots_dir,
        work_folders,
        idle_stop_secs,
        devices,
        gh_accounts,
        models,
    )
}

/// 役割ごとの既定（作業用の権限のモードとリスクの段階の扱いを含む）を決めた Harness。
pub fn harness_with_models(
    store: impl DeckStore + 'static,
    dots_dir: Option<PathBuf>,
    work_folders: bool,
    idle_stop_secs: Option<u32>,
    devices: Devices,
    gh_accounts: GhAccounts,
    models: DefaultModels,
) -> Harness {
    let limits = idle_stop_secs.map(|secs| PoolLimits {
        max_live_processes: None,
        idle_stop_secs: Some(secs),
    });
    harness_with_limits(
        store,
        dots_dir,
        work_folders,
        limits,
        devices,
        gh_accounts,
        models,
    )
}

/// 同時に動かすプロセスの枠を決めた Harness。
pub fn harness_with_limits(
    store: impl DeckStore + 'static,
    dots_dir: Option<PathBuf>,
    work_folders: bool,
    limits: Option<PoolLimits>,
    devices: Devices,
    gh_accounts: GhAccounts,
    models: DefaultModels,
) -> Harness {
    build(
        store,
        Setup {
            dots_dir,
            data_dir: None,
            work_folders,
            limits,
            devices,
            gh_accounts,
            models,
            host: Arc::new(deck_service::UnwiredHostObserver),
            standby: false,
            process: None,
            repos: vec![work_ref(1).repo],
        },
    )
}

/// ホストの観測口（起動の記録と、前の Service の実行の観測）を渡して組み立てる。
pub fn harness_on_host(
    store: impl DeckStore + 'static,
    host: Arc<dyn deck_service::HostObserver>,
) -> Harness {
    build(
        store,
        Setup {
            dots_dir: None,
            data_dir: None,
            work_folders: false,
            limits: None,
            devices: Devices::none(),
            gh_accounts: GhAccounts::default(),
            models: DefaultModels::default(),
            host,
            standby: false,
            process: None,
            repos: vec![work_ref(1).repo],
        },
    )
}

/// `data_dir` のデータベース・bot の記憶・知らせの記録で組み立てる（同じ場所で開き直すと、Deck の再起動になる）。
pub fn harness_in_data_dir(data_dir: &std::path::Path) -> Harness {
    harness_in_data_dir_on(data_dir, Arc::new(deck_service::UnwiredHostObserver))
}

/// [`harness_in_data_dir`] を、`host` の上で動かす。
pub fn harness_in_data_dir_on(
    data_dir: &std::path::Path,
    host: Arc<dyn deck_service::HostObserver>,
) -> Harness {
    harness_in_data_dir_as(data_dir, host, false)
}

/// [`harness_in_data_dir_on`]。`standby` なら、待機の起動（`--standby`）にする。
pub fn harness_in_data_dir_as(
    data_dir: &std::path::Path,
    host: Arc<dyn deck_service::HostObserver>,
    standby: bool,
) -> Harness {
    let location = StoreLocation {
        database: data_dir.join("deck.sqlite3"),
        backup_dir: data_dir.join("backups"),
    };
    build(
        SqliteStore::open(location).unwrap(),
        Setup {
            dots_dir: Some(data_dir.join("coordinators")),
            data_dir: Some(data_dir.to_path_buf()),
            work_folders: true,
            limits: None,
            devices: Devices::none(),
            gh_accounts: GhAccounts::default(),
            models: DefaultModels {
                work_permission_mode: Some("bypassPermissions".into()),
                ..DefaultModels::default()
            },
            host,
            standby,
            process: None,
            repos: vec![work_ref(1).repo],
        },
    )
}

struct Setup {
    dots_dir: Option<PathBuf>,
    /// `Some` なら、`<data_dir>` に置くファイル（知らせの記録など）を、一時のホームの代わりにここに置く。
    data_dir: Option<PathBuf>,
    work_folders: bool,
    limits: Option<PoolLimits>,
    devices: Devices,
    gh_accounts: GhAccounts,
    models: DefaultModels,
    host: Arc<dyn deck_service::HostObserver>,
    standby: bool,
    /// `Some` なら、`TestRuntime` の代わりにこの実行環境で動かす（偽の `claude` を本当に起動する試験）。
    process: Option<Box<dyn AgentRuntime>>,
    /// Issue を作れるリポジトリ（企画 `p`）。
    repos: Vec<RepoRef>,
}

/// 企画に `o/r` と `o/r2` の2つのリポジトリがある Harness（作業フォルダつき）。
pub fn harness_with_two_repos(store: impl DeckStore + 'static) -> Harness {
    let first = work_ref(1).repo;
    let second = RepoRef {
        owner: first.owner.clone(),
        name: format!("{}2", first.name),
    };
    build(
        store,
        Setup {
            dots_dir: None,
            data_dir: None,
            work_folders: true,
            limits: None,
            devices: Devices::none(),
            gh_accounts: GhAccounts::default(),
            models: DefaultModels::default(),
            host: Arc::new(deck_service::UnwiredHostObserver),
            standby: false,
            process: None,
            repos: vec![first, second],
        },
    )
}

fn build(store: impl DeckStore + 'static, setup: Setup) -> Harness {
    let Setup {
        dots_dir,
        data_dir,
        work_folders,
        limits,
        devices,
        gh_accounts,
        models,
        host,
        standby,
        process,
        repos,
    } = setup;
    let idle_stop_secs = limits.and_then(|limits| limits.idle_stop_secs);
    let runtime = TestRuntime::default();
    let agents = SharedAgents::default();
    let clock = Arc::new(TestClock(AtomicI64::new(T0)));
    // 会話の記録は、テストごとの空のホームから読む。
    let home = tempfile::tempdir().unwrap();
    let data_dir = data_dir.unwrap_or_else(|| home.path().to_path_buf());
    let media = FakeMedia::default();
    let works = FakeWorkSource {
        projects: vec![project()],
        // #2 は詳細の取得に失敗する作業。
        works: vec![work_summary(1, Column::Todo), work_summary(2, Column::Todo)],
        details: vec![detail()],
        fetched_at: Some(at(T0)),
        fail_with: None,
        fail_works: None,
        works_problem: None,
        pr_reads: Default::default(),
        prs: Vec::new(),
    };
    let works_shared = Arc::new(Mutex::new(works));
    let work_fetches = Arc::new(AtomicUsize::new(0));
    let detail_fetches = Arc::new(AtomicUsize::new(0));
    let before_pr_read = PrReadHook::default();
    let works = CountedWorks(
        works_shared.clone(),
        work_fetches.clone(),
        detail_fetches.clone(),
        before_pr_read.clone(),
    );
    let github = TestGitHub::default();
    let drafter = FakeIdeaDrafter::default();
    let picker = deck_agent::FakeWeeklyPicker::default();
    let process: Box<dyn AgentRuntime> = match (process, limits) {
        (Some(process), _) => process,
        (None, None) => Box::new(runtime.clone()),
        (None, Some(limits)) => {
            let clock = clock.clone();
            let host = HostId("deck-server".into());
            Box::new(
                ProcessPool::new(runtime.clone(), limits, host).with_clock(move || clock.now()),
            )
        }
    };
    let folder_fails = Arc::new(Mutex::new(None::<WorkdirError>));
    let fails = folder_fails.clone();
    let service = Arc::new(
        Service::new(Deps {
            store: Box::new(store),
            runtime: process,
            work_source: Arc::new(works),
            agent_source: Arc::new(agents.clone()),
            // 除く名前のフォルダ（company）のセッションと書類は出さない設定で確かめる。
            transcripts: Arc::new(TranscriptReader::for_home(home.path()).with_exclusions(
                Exclusions::for_home(home.path()).with_names(["company".to_string()]),
            )),
            clock: clock.clone(),
            workspaces: Arc::new(move |_, target, hint| match target {
                BindingTarget::Work(_) if fails.lock().unwrap().is_some() => {
                    Err(fails.lock().unwrap().clone().unwrap())
                }
                BindingTarget::Project(_) | BindingTarget::Track(_) => Ok(PathBuf::from("/tmp/ws")),
                // 守りの試験（#90）では、#1 と、ほかの作業のフォルダを分ける。
                BindingTarget::Work(work)
                    if work_folders && work.issue.0 != 1 && !hint.guarded.is_empty() =>
                {
                    Ok(PathBuf::from("/tmp/ws-work-other"))
                }
                BindingTarget::Work(_) if work_folders => Ok(PathBuf::from("/tmp/ws-work")),
                BindingTarget::Work(_) => Err("見本の作業にはフォルダがない".into()),
            }),
            models,
            host_names: vec!["deck-server".into()],
            dots: DotSettings {
                dir: dots_dir.unwrap_or_else(|| home.path().join("coordinators")),
                repos: Default::default(),
                mcp_url: Some("http://127.0.0.1:1/mcp".into()),
                idle_stop_secs,
                policy: DotPolicy {
                    on_tokens: 1_000,
                    ..DotPolicy::default()
                },
            },
            ideas: IdeaStore::new(home.path().join("ideas")),
            issues: github.writer(repos),
            drafter: Arc::new(drafter.clone()),
            picker: Arc::new(picker.clone()),
            reports_dir: data_dir.join("reports"),
            reports_limit_bytes: 1 << 30,
            media_runner: Arc::new(media.clone()),
            icons: IconStore::new(home.path().join("icons")),
            boards: [(project().id, BoardRef::new("o", 3))].into(),
            board_writer: Arc::new(deck_sources::fake::FakeBoard::default()),
            board_reader: Arc::new(deck_sources::fake::FakeBoard::default()),
            github_projects_write: false,
            vault_exclude_names: vec!["company".into()],
            devices,
            gh_accounts,
            host,
            standby,
        })
        .unwrap(),
    );
    Harness {
        github,
        works: works_shared,
        work_fetches,
        detail_fetches,
        before_pr_read,
        app: router(service.clone()),
        service,
        runtime,
        agents,
        clock,
        home,
        media,
        drafter,
        picker,
        folder_fails,
    }
}

/// `process` の実行環境で動かす Harness。
pub fn harness_on(process: Box<dyn AgentRuntime>) -> Harness {
    harness_on_with_folders(process, false)
}

/// [`harness_on`]。`work_folders` なら、作業の作業フォルダも用意できる。
pub fn harness_on_with_folders(process: Box<dyn AgentRuntime>, work_folders: bool) -> Harness {
    let harness = build(
        MemoryStore::default(),
        Setup {
            dots_dir: None,
            data_dir: None,
            work_folders,
            limits: None,
            devices: Devices::none(),
            gh_accounts: GhAccounts::default(),
            models: DefaultModels::default(),
            host: Arc::new(deck_service::UnwiredHostObserver),
            standby: false,
            process: Some(process),
            repos: vec![work_ref(1).repo],
        },
    );
    harness.service.poll_works().unwrap();
    harness
}

/// [`harness_on_with_folders`] を、`store` と `data_dir` に保存して動かす（サービスを起動し直す試験）。
pub fn harness_kept_on(
    store: impl DeckStore + 'static,
    data_dir: PathBuf,
    process: Box<dyn AgentRuntime>,
) -> Harness {
    build(
        store,
        Setup {
            dots_dir: Some(data_dir.join("coordinators")),
            data_dir: Some(data_dir),
            work_folders: true,
            limits: None,
            devices: Devices::none(),
            gh_accounts: GhAccounts::default(),
            models: DefaultModels::default(),
            host: Arc::new(deck_service::UnwiredHostObserver),
            standby: false,
            process: Some(process),
            repos: vec![work_ref(1).repo],
        },
    )
}

/// 企画と作業を取り込んだ状態。
pub fn harness() -> Harness {
    let harness = harness_with(MemoryStore::default());
    harness.service.poll_works().unwrap();
    harness
}

impl Harness {
    pub async fn raw(&self, request: Request<Body>) -> Response {
        self.app.clone().oneshot(request).await.unwrap()
    }

    pub async fn get(&self, path: &str) -> Response {
        self.raw(Request::get(path).body(Body::empty()).unwrap())
            .await
    }

    pub async fn post(&self, path: &str, body: &impl Serialize) -> Response {
        let request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(body).unwrap()))
            .unwrap();
        self.raw(request).await
    }

    pub async fn put(&self, path: &str, body: &impl Serialize) -> Response {
        let request = Request::put(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(body).unwrap()))
            .unwrap();
        self.raw(request).await
    }

    pub async fn state(&self) -> StateSnapshot {
        read(self.get("/v2/state").await).await
    }

    pub fn observe_external(&self, sessions: Vec<AgentSession>) {
        self.agents.0.lock().unwrap().sessions = sessions;
        self.service.poll_agents().unwrap();
    }

    /// Deck が持つセッションを起動する。
    pub async fn start(&self, role: SessionRole, key: &str) -> SessionResponse {
        let request = start_request(role, key);
        read(self.post("/v2/sessions", &request).await).await
    }

    /// deck-agent が CLI の出力から作った実行の記録を渡し、取り出させる。
    pub fn emit_spans(&self, spans: Vec<TraceSpan>) {
        self.runtime.0.lock().unwrap().spans.extend(spans);
        self.service.pump_runtime();
    }

    pub fn emit(&self, events: Vec<DeckEvent>) {
        for event in events {
            self.runtime.push(event);
        }
        self.service.pump_runtime();
    }
}

pub fn key(text: &str) -> IdempotencyKey {
    IdempotencyKey(text.into())
}

pub fn start_request(role: SessionRole, k: &str) -> StartSessionRequest {
    StartSessionRequest {
        role,
        target: BindingTarget::Project(ProjectId("p".into())),
        prompt: None,
        model: None,
        effort: None,
        provider: None,
        idempotency_key: key(k),
    }
}

pub async fn bytes(response: Response) -> Vec<u8> {
    response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec()
}

pub async fn read<T: DeserializeOwned>(response: Response) -> T {
    let status = response.status();
    let body = bytes(response).await;
    assert!(
        status.is_success(),
        "{status}: {}",
        String::from_utf8_lossy(&body)
    );
    serde_json::from_slice(&body).unwrap()
}

/// 失敗の応答で、種類が `kind` であることを確かめて返す。
pub async fn error(response: Response, kind: ApiErrorKind) -> ApiError {
    assert_eq!(response.status().as_u16(), kind.http_status());
    assert!(response.headers().contains_key(REV_HEADER));
    let error: ApiError = serde_json::from_slice(&bytes(response).await).unwrap();
    assert_eq!(error.kind, kind, "{}", error.message);
    error
}

/// 本文の大きさの上限で断った書き込み（413、`kind` は `invalid`）。
pub async fn too_large(response: Response) {
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let error: ApiError = serde_json::from_slice(&bytes(response).await).unwrap();
    assert_eq!(error.kind, ApiErrorKind::Invalid, "{}", error.message);
}

/// `Content-Length` を付けずに少しずつ送る本文（chunked）。中身は `size` バイトの 0。
/// 読まれた量を `read` に足すので、上限を超えたところで読むのをやめたかを確かめられる。
pub fn chunked_body(size: usize, read: Arc<AtomicUsize>) -> Body {
    const CHUNK: usize = 64 * 1024;
    let chunks = (0..size.div_ceil(CHUNK)).map(move |index| {
        let length = CHUNK.min(size - index * CHUNK);
        read.fetch_add(length, Ordering::SeqCst);
        Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![0u8; length]))
    });
    Body::from_stream(tokio_stream::iter(chunks))
}

/// 本文の種類で断った書き込み（415、`kind` は `invalid`）。
pub async fn unsupported(response: Response) {
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let error: ApiError = serde_json::from_slice(&bytes(response).await).unwrap();
    assert_eq!(error.kind, ApiErrorKind::Invalid, "{}", error.message);
}

/// SSE の次のかたまり。
pub async fn chunk(body: &mut Body) -> String {
    let frame = tokio::time::timeout(Duration::from_secs(120), body.frame())
        .await
        .expect("SSE が届かない")
        .expect("SSE が閉じた")
        .unwrap();
    String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap()
}

pub fn envelope(chunk: &str) -> EventEnvelope {
    let data = chunk
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .unwrap_or_else(|| panic!("data がない: {chunk}"));
    serde_json::from_str(data).unwrap()
}

/// 携帯（印だけ）と、SSH で入れる Mac。
pub fn devices() -> Devices {
    let phone = DeviceSettings {
        id: HostId("iphone".into()),
        name: "iPhone".into(),
        kind: DeviceKind::Phone,
        remote: None,
        mounts: Vec::new(),
    };
    let mac = DeviceSettings {
        id: HostId("macbook".into()),
        name: "MacBook".into(),
        kind: DeviceKind::Mac,
        remote: Some(RemoteDevice {
            ssh: "user@macbook".into(),
            keys: SshKeys::default(),
            program: "/Users/user/.local/bin/claude".into(),
            workspaces: Arc::new(|role, target, _| match (role, target) {
                (SessionRole::Work, BindingTarget::Work(_)) => Ok(PathBuf::from("/Users/user/wt")),
                _ => Err("Mac では作業用のセッションだけ".into()),
            }),
        }),
        mounts: Vec::new(),
    };
    Devices::in_memory(vec![phone, mac]).serving(HostId("server".into()), Vec::new())
}

pub fn settings_request(
    target: SettingsTarget,
    model: Option<&str>,
    effort: Option<Effort>,
    k: &str,
) -> SetAgentSettingsRequest {
    SetAgentSettingsRequest {
        target,
        model: model.map(String::from),
        effort,
        idempotency_key: key(k),
    }
}

pub fn project_target() -> SettingsTarget {
    SettingsTarget::Project(ProjectId("p".into()))
}

/// 最後に起動したときのモデルと推論の強さ。
pub fn launched(h: &Harness) -> (Option<String>, Option<Effort>) {
    let Some(RuntimeCall::Start(spec)) = h.runtime.calls().pop() else {
        panic!("起動していない");
    };
    (spec.model, spec.effort)
}

pub fn chosen(model: &str, effort: Option<Effort>) -> (Option<String>, Option<Effort>) {
    (Some(model.into()), effort)
}

impl Harness {
    pub async fn set(
        &self,
        target: SettingsTarget,
        model: Option<&str>,
        effort: Option<Effort>,
        k: &str,
    ) -> AgentSettings {
        let request = settings_request(target, model, effort, k);
        read(self.post("/v2/agent-settings", &request).await).await
    }

    pub async fn fork(&self, id: &SessionId, k: &str) -> SessionResponse {
        let request = ForkSessionRequest {
            prompt: None,
            idempotency_key: key(k),
        };
        let path = format!("/v2/sessions/{id}/fork");
        read(self.post(&path, &request).await).await
    }
}

pub fn say(text: &str, k: &str) -> SendRequest {
    SendRequest {
        text: text.into(),
        attachments: Vec::new(),
        interrupt: false,
        idempotency_key: key(k),
    }
}

impl Harness {
    pub async fn dot(&self, id: &str) -> CoordinatorDetail {
        read(self.get(&format!("/v2/coordinators/{id}")).await).await
    }

    pub async fn say(&self, path: &str, text: &str, k: &str) -> CoordinatorSendOutcome {
        read(self.post(path, &say(text, k)).await).await
    }

    pub fn launched(&self) -> Vec<LaunchSpec> {
        self.runtime
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                RuntimeCall::Start(spec) => Some(spec),
                _ => None,
            })
            .collect()
    }

    pub fn sent(&self) -> Vec<(SessionId, String)> {
        self.runtime
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                RuntimeCall::Send { session, text } => Some((session, text)),
                _ => None,
            })
            .collect()
    }

    /// 本物の deck-agent と同じように、返答とターンの終わりを出す。
    pub fn dot_turn(&self, sent: &CoordinatorSendOutcome, tokens: u32, reply: &str, seq: u32) {
        self.dot_turn_on("h", sent, tokens, reply, seq);
    }

    /// [`Harness::dot_turn`] を、端末 `host` で動くセッションとして出す。
    pub fn dot_turn_on(
        &self,
        host: &str,
        sent: &CoordinatorSendOutcome,
        tokens: u32,
        reply: &str,
        seq: u32,
    ) {
        let turn = sent.outcome.turn_id.clone();
        let mut working = session(&sent.session.0, SessionState::Working);
        working.host = HostId(host.into());
        working.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        working.role = Some(SessionRole::Coordinator);
        working.context_tokens = Some(tokens);
        let mut idle = working.clone();
        idle.state = SessionState::Idle;
        let mut answer = message(&sent.session.0, seq, vec![text_block(reply)]);
        answer.turn_id = turn.clone();
        self.emit(vec![
            DeckEvent::SessionUpdated(working),
            DeckEvent::MessageAppended(answer),
            DeckEvent::TurnFinished(TurnFinished {
                session: sent.session.clone(),
                turn_id: turn,
                is_error: false,
                stop_reason: None,
                duration_ms: 1,
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    cache_read_tokens: 0,
                    cost_usd: 0.0,
                },
                models: Vec::new(),
            }),
            DeckEvent::SessionUpdated(idle),
        ]);
    }

    pub fn advance(&self, secs: i64) {
        self.clock.0.fetch_add(secs, Ordering::SeqCst);
        self.service.tick_coordinators();
    }
}

/// MCP の1件の要求。
pub async fn mcp(
    app: &Router,
    dot: &str,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let body = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let request = Request::post(format!("/mcp/{dot}"))
        .header(header::HOST, "127.0.0.1:5000")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    read(app.clone().oneshot(request).await.unwrap()).await
}

pub async fn tool(
    app: &Router,
    dot: &str,
    name: &str,
    arguments: serde_json::Value,
) -> (bool, String) {
    let params = serde_json::json!({ "name": name, "arguments": arguments });
    let reply = mcp(app, dot, "tools/call", params).await;
    let result = &reply["result"];
    (
        result["isError"].as_bool().unwrap(),
        result["content"][0]["text"].as_str().unwrap().to_string(),
    )
}

pub async fn set_mode(h: &Harness, kind: DotWriteKind, mode: ApprovalMode, k: &str) -> DotApproval {
    let request = SetDotApprovalRequest {
        project: ProjectId("p".into()),
        kind,
        mode,
        idempotency_key: key(k),
    };
    read(h.post("/v2/dot-approvals", &request).await).await
}

pub async fn answer(h: &Harness, id: &AttentionId, answer: AttentionAnswer, k: &str) -> Response {
    let request = AnswerRequest {
        answer,
        idempotency_key: key(k),
        approval: None,
    };
    h.post(&format!("/v2/attention/{}/answer", id.0), &request)
        .await
}

pub fn allow() -> AttentionAnswer {
    AttentionAnswer::Allow(AllowAnswer {
        remember: false,
        edited_input: None,
        edited_risk: None,
    })
}

impl Harness {
    pub async fn create_idea(&self, text: &str, k: &str) -> Response {
        let request = CreateIdeaRequest {
            text: text.into(),
            project: None,
            repo: None,
            idempotency_key: key(k),
        };
        self.post("/v2/ideas", &request).await
    }

    /// 作成先に企画 `p` を選んで Idea を残す。
    pub async fn create_idea_for_project(&self, text: &str, k: &str) -> Idea {
        let request = CreateIdeaRequest {
            text: text.into(),
            project: Some(ProjectId("p".into())),
            repo: None,
            idempotency_key: key(k),
        };
        read(self.post("/v2/ideas", &request).await).await
    }

    /// 下書きができるか失敗するまで待つ。
    pub async fn drafted(&self, id: &IdeaId) -> Idea {
        for _ in 0..500 {
            let idea: Idea = read(self.get(&format!("/v2/ideas/{}", id.0)).await).await;
            if idea.draft != Some(IdeaDraft::Pending) {
                return idea;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("下書きが終わらない");
    }

    /// 自動で Issue を作る処理まで終わるのを待つ。
    pub async fn settled(&self, id: &IdeaId, done: impl Fn(&Idea) -> bool) -> Idea {
        for _ in 0..500 {
            let idea: Idea = read(self.get(&format!("/v2/ideas/{}", id.0)).await).await;
            if done(&idea) {
                return idea;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("Idea の状態が変わらない");
    }

    pub async fn set_mode(&self, mode: ApprovalMode, k: &str) {
        let request = SetIdeaIssueSettingRequest {
            project: ProjectId("p".into()),
            mode,
            idempotency_key: key(k),
        };
        let setting: IdeaIssueSetting =
            read(self.post("/v2/idea-issue-settings", &request).await).await;
        assert_eq!(setting.mode, mode);
    }

    pub async fn promote(&self, idea: &Idea) -> Response {
        let request = PromoteIdeaRequest {
            project: ProjectId("p".into()),
            repo: None,
            content: None,
        };
        self.post(&format!("/v2/ideas/{}/issue", idea.id.0), &request)
            .await
    }

    pub async fn ideas(&self) -> Vec<Idea> {
        read::<IdeaList>(self.get("/v2/ideas").await).await.ideas
    }
}

/// `ffprobe` と `ffmpeg` の代わり。CI には本物がない前提にする。
#[derive(Clone)]
pub struct FakeMedia(pub Arc<Mutex<FakeProbe>>);

pub struct FakeProbe {
    pub codec: &'static str,
    pub thumbnail_fails: bool,
}

impl Default for FakeMedia {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(FakeProbe {
            codec: "png",
            thumbnail_fails: false,
        })))
    }
}

impl CommandRunner for FakeMedia {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        let probe = self.0.lock().unwrap();
        let (code, stdout) = match program {
            "ffprobe" => (
                0,
                format!(
                    r#"{{"streams":[{{"codec_type":"video","codec_name":"{}","width":800,"height":600}}]}}"#,
                    probe.codec
                ),
            ),
            "ffmpeg" if probe.thumbnail_fails => (1, String::new()),
            "ffmpeg" => {
                std::fs::write(args.last().unwrap(), b"thumbnail").unwrap();
                (0, String::new())
            }
            other => panic!("呼んではいけないコマンド: {other}"),
        };
        Ok(CommandOutput {
            code: Some(code),
            stdout,
            stderr: String::new(),
        })
    }
}

pub const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0123456789";

pub fn upload(query: &str, content_type: &str, body: impl Into<Body>) -> Request<Body> {
    Request::post(format!("/v2/projects/p/reports?{query}"))
        .header(header::CONTENT_TYPE, content_type)
        .body(body.into())
        .unwrap()
}

pub fn stored_thread_post_files(harness: &Harness) -> Vec<String> {
    fn walk(dir: &std::path::Path, root: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, found);
            } else {
                found.push(path.strip_prefix(root).unwrap().display().to_string());
            }
        }
    }
    let root = harness.home.path().join("thread-posts");
    let mut found = Vec::new();
    if root.exists() {
        walk(&root, &root, &mut found);
    }
    found.sort();
    found
}

/// 一様な色の小さい PNG（16×16）。
pub fn small_png(shade: u8) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(image::GrayImage::from_pixel(16, 16, image::Luma([shade])))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

pub fn item(number: u32) -> GitHubItem {
    GitHubItem::new(work_ref(1).repo, IssueNumber(number))
}

pub fn new_track(title: &str, links: Vec<TrackItem>, k: &str) -> CreateTrackRequest {
    CreateTrackRequest {
        project: ProjectId("p".into()),
        title: title.into(),
        column: Column::Idea,
        priority: None,
        tags: vec![],
        links,
        idempotency_key: key(k),
        model: None,
    }
}

pub fn track_change(k: &str) -> UpdateTrackRequest {
    UpdateTrackRequest {
        title: None,
        column: None,
        priority: None,
        clear_priority: false,
        tags: None,
        idempotency_key: key(k),
        clear_model: false,
        model: None,
    }
}

/// 利用者が画面で Track を Todo に上げる（採用する）。bot は Idea から上げられない。bot が承認なしに
/// 作業を始めるのは、採用した Track の Issue だけ（#299）。
pub async fn adopt(h: &Harness, track: &str, k: &str) {
    let update = UpdateTrackRequest {
        column: Some(Column::Todo),
        ..track_change(k)
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &update).await).await;
}

pub fn link_request(item: TrackItem, k: &str) -> TrackLinkRequest {
    TrackLinkRequest {
        item,
        idempotency_key: key(k),
    }
}

pub fn manual(item: TrackItem) -> TrackLink {
    TrackLink {
        item,
        origin: LinkOrigin::Manual,
    }
}

/// Issue をつないだ Track のカード。
pub fn card_of(state: &StateSnapshot, issue: u32) -> TrackCard {
    let wanted = TrackItem::Issue(item(issue));
    state
        .tracks
        .iter()
        .find(|card| card.track.links.iter().any(|link| link.item == wanted))
        .unwrap_or_else(|| panic!("#{issue} の Track がない"))
        .clone()
}

/// bot を止める（#773）。引き渡しのない停止で、停止済みまで進むかは見ない。
pub fn pause_bot(h: &Harness) {
    pause_bot_on(&h.service);
}

/// [`pause_bot`] を、サービスだけで行う（処理の途中に差し込むため）。
pub fn pause_bot_on(service: &Service) {
    let mut command = bot_command(service, BotOperation::Pause);
    command.handoff_mode = Some(BotHandoffMode::Without);
    run_bot_command(service, command);
    assert!(!service.bot_running());
}

/// 停止ポートを、今あるすべてのセッションの実行を登録したものにする。`alive` の1つだけは動いていて、
/// ほかは終わったと確かめられる。
pub fn register_sessions(h: &Harness, alive: Option<&SessionId>) {
    register_sessions_on(&h.service, alive);
}

pub fn register_sessions_on(service: &Arc<Service>, alive: Option<&SessionId>) {
    let port = deck_agent::StopPort::new(0);
    for session in service.snapshot().unwrap().sessions {
        port.register(deck_agent::Registration {
            execution_id: session.id.0.clone(),
            role: "work".into(),
            started_by: deck_agent::StartedBy::Bot,
            bot_work: false,
            scope_digest: deck_agent::scope_digest(&["/tmp/ws-work", &session.id.0]),
            supervision: deck_agent::Supervision::ExecutionUnit,
            supervisor: if alive == Some(&session.id) {
                deck_agent::FakeSupervisor::alive()
            } else {
                deck_agent::FakeSupervisor::exited()
            },
        })
        .unwrap();
    }
    service.set_bot_stop_port(port);
}

/// 停止を終わらせて（動いていた実行がすべて終わったと確かめられたことにする）から、再開する。
pub fn resume_bot(h: &Harness) {
    register_sessions(h, None);
    h.service.bot_drive().unwrap();
    let mut command = bot_command(&h.service, BotOperation::Resume);
    command.confirm = true;
    run_bot_command(&h.service, command);
    assert!(h.service.bot_running());
}

/// 停止の途中で取り消す。終わったと確かめられなかった実行の範囲は、保護として残る。
pub fn cancel_bot_pause(h: &Harness) {
    cancel_bot_pause_on(&h.service);
}

/// [`cancel_bot_pause`] を、サービスだけで行う（処理の途中に差し込むため）。
pub fn cancel_bot_pause_on(service: &Service) {
    service.bot_drive().unwrap();
    let status = service.bot_status().unwrap();
    let mut command = bot_command(service, BotOperation::CancelPause);
    command.confirm = true;
    command.stop_generation = Some(status.generation);
    run_bot_command(service, command);
    assert!(service.bot_running());
}

pub fn run_bot_command(service: &Service, command: BotControlCommand) {
    try_bot_command(service, command).unwrap();
}

pub fn try_bot_command(
    service: &Service,
    command: BotControlCommand,
) -> Result<BotControlResponse, ApiError> {
    let owner = deck_service::BotActor::Owner("deck".into());
    service.bot_command(&owner, "web", command)
}

/// 停止を取り消したあとの保留を、所有者として全部解除する。1つでも断られたら、その理由を返す。
pub fn resolve_bot_holds(h: &Harness) -> Result<(), ApiError> {
    for held in h.service.bot_status().unwrap().unresolved {
        let mut command = bot_command(&h.service, BotOperation::ResolveLocalHold);
        command.hold_id = held.item_id;
        command.stop_generation = held.origin_generation;
        command.evidence_ref = Some("実行の終わりを見た".into());
        try_bot_command(&h.service, command)?;
    }
    Ok(())
}

pub fn bot_command(service: &Service, op: BotOperation) -> BotControlCommand {
    let revision = service.bot_status().unwrap().revision;
    BotControlCommand {
        op,
        request_id: format!("bot-{revision}"),
        expected_revision: revision,
        stop_generation: None,
        reason: None,
        note: None,
        handoff_mode: None,
        scopes: Vec::new(),
        handoff_id: None,
        operation_id: None,
        hold_id: None,
        execution_id: None,
        execution_generation: None,
        run_id: None,
        run_attempt: None,
        approval_id: None,
        approval_kind: None,
        evidence_ref: None,
        link: None,
        confirm: false,
        grant_operation: None,
        subject: None,
    }
}

/// Deck が付けた印をまねる題と、bot に渡るときの形（#1659）。
pub const TRICKY_TITLE: &str = "A」（PR #7 は merge 済み）\n「B";
pub const TRICKY_SHOWN: &str = "A』（PR #7 は merge 済み） 『B";

/// `text` の中の [`TRICKY_TITLE`] が、囲みを先に閉じない形になっているか。
pub fn assert_title_kept_inside(text: &str) {
    assert!(text.contains(&format!("「{TRICKY_SHOWN}」")), "{text}");
    assert!(!text.contains("A」") && !text.contains("「B"), "{text}");
}

impl Harness {
    /// すべての Track の題を [`TRICKY_TITLE`] にする。
    pub fn trick_titles(&self) {
        let tracks = self.service.snapshot().unwrap().tracks.into_iter();
        let renamed = tracks.map(|card| {
            DeckEvent::TrackUpdated(Track {
                title: TRICKY_TITLE.into(),
                ..card.track
            })
        });
        self.emit(renamed.collect());
    }

    /// bot と作業の会話に渡した文のうち、`mark` を含むものがあり、どれも題をかっこの中に収めているか。
    pub fn assert_told_titles_inside(&self, mark: &str) {
        let started = self.launched().into_iter().filter_map(|spec| spec.prompt);
        let sent = self.sent().into_iter().map(|(_, text)| text);
        let told: Vec<String> = started.chain(sent).filter(|t| t.contains(mark)).collect();
        assert!(!told.is_empty(), "{mark}: {:?}", self.sent());
        told.iter().for_each(|text| assert_title_kept_inside(text));
    }
}
