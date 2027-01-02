//! テスト用の差し替え。
//!
//! - [`FakeCliLauncher`]：本物の `claude` を起動せずに、決めた stream-json の行を返す（deck-agent のテスト用）。
//! - [`FakeAgentRuntime`]：deck-agent の実装なしで、deck-service をテストする。
//! - [`FakeIdeaDrafter`]：`claude` を呼ばずに Idea の下書きを返す。
//! - [`FakePrReviewer`]：`claude` を呼ばずに PR のレビューの判断を返す。

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

use deck_api::{DeckEvent, IssueText, SendOutcome, SessionId, TurnId};

use crate::{
    AgentError, AgentRuntime, AnswerCause, AnswerDelivery, ApprovalAnswer, ApprovalAnswerError,
    ApprovalAnswerErrorKind, ApprovalAnswerOutcome, ApprovalChoice, ApprovalExpiry,
    ApprovalExpiryOutcome, ApprovalRecovery, ApprovalSender, ApprovalStamp,
    ApprovalValidationError, CliChild, CliInput, CliLauncher, CliReader, CliWriter, ExecutorRoute,
    ExecutorSignal, ExpireApprovalError, ExpiryDeliveryCause, ExpiryPlanKind, IdeaDrafter,
    ImageInput, LaunchGeneration, LaunchSpec, PermissionDecision, PrReviewRequest, PrReviewer,
    PrVerdict, ProcessExit, StartFrom, StartedSession,
};

/// 起動ごとに、決めた行を stdout に返す子プロセスを作る。起動の設定と、stdin に書かれた行を記録する。
#[derive(Debug, Default)]
pub struct FakeCliLauncher {
    /// 起動するたびに先頭から1つずつ使う、stdout に出す行の列。
    pub scripts: Mutex<VecDeque<Vec<String>>>,
    /// 受け取った起動の設定。
    pub launched: Mutex<Vec<LaunchSpec>>,
    /// 起動したプロセスが stdin で受け取った行（プロセスごと）。
    pub written: Mutex<Vec<Arc<Mutex<Vec<String>>>>>,
}

impl FakeCliLauncher {
    pub fn with_scripts(scripts: Vec<Vec<String>>) -> Self {
        Self {
            scripts: Mutex::new(scripts.into()),
            ..Default::default()
        }
    }
}

impl CliLauncher for FakeCliLauncher {
    type Writer = FakeCliWriter;
    type Reader = FakeCliReader;

    /// 台本は Claude Code の stream-json で書く。
    fn executor(&self) -> &dyn crate::Executor {
        &crate::ClaudeCodeExecutor
    }

    fn launch(
        &self,
        spec: &LaunchSpec,
    ) -> Result<CliChild<FakeCliWriter, FakeCliReader>, AgentError> {
        let lines = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| AgentError::Spawn("FakeCliLauncher の台本が尽きた".into()))?;
        let mut launched = self.launched.lock().unwrap();
        launched.push(spec.clone());
        let written = Arc::new(Mutex::new(Vec::new()));
        self.written.lock().unwrap().push(Arc::clone(&written));
        let exit = Arc::new(Mutex::new(None));
        Ok(CliChild {
            pid: 10_000 + launched.len() as u32,
            stdin: FakeCliWriter {
                written,
                input_taken: false,
                exit: Arc::clone(&exit),
            },
            stdout: FakeCliReader {
                lines: lines.into(),
                exit,
            },
        })
    }
}

/// stdin を閉じるとすぐ終了コード 0 で、kill するとシグナル（終了コードなし）で終わったことにする。
#[derive(Debug)]
pub struct FakeCliWriter {
    written: Arc<Mutex<Vec<String>>>,
    input_taken: bool,
    exit: Arc<Mutex<Option<ProcessExit>>>,
}

/// [`FakeCliWriter`] の標準入力。
struct FakeCliInput {
    written: Arc<Mutex<Vec<String>>>,
    exit: Arc<Mutex<Option<ProcessExit>>>,
}

impl CliInput for FakeCliInput {
    fn write_line(&mut self, line: &str) -> Result<(), AgentError> {
        if let Some(exit) = *self.exit.lock().unwrap() {
            return Err(AgentError::Exited { code: exit.code });
        }
        // 起動ごとに聞く技能の一覧の行（#2431）は、発言や応答を数える試験の外なので残さない。
        if line != crate::skills::request() {
            self.written.lock().unwrap().push(line.to_string());
        }
        Ok(())
    }
}

impl Drop for FakeCliInput {
    fn drop(&mut self) {
        self.exit
            .lock()
            .unwrap()
            .get_or_insert(ProcessExit { code: Some(0) });
    }
}

impl CliWriter for FakeCliWriter {
    fn take_input(&mut self) -> Option<Box<dyn CliInput>> {
        if std::mem::replace(&mut self.input_taken, true) {
            return None;
        }
        Some(Box::new(FakeCliInput {
            written: Arc::clone(&self.written),
            exit: Arc::clone(&self.exit),
        }))
    }

    fn kill(&mut self) -> Result<(), AgentError> {
        self.exit
            .lock()
            .unwrap()
            .get_or_insert(ProcessExit { code: None });
        Ok(())
    }

    fn try_wait(&mut self) -> Result<Option<ProcessExit>, AgentError> {
        Ok(*self.exit.lock().unwrap())
    }

    fn wait(&mut self) -> Result<ProcessExit, AgentError> {
        // 偽物は自分では終わらないので、終わらせずに待つとテストが止まる。その使い方は誤りとして断る。
        self.try_wait()?.ok_or_else(|| {
            AgentError::Io("FakeCliWriter は標準入力を閉じるか kill のあとで待つ".into())
        })
    }
}

/// 台本の行を返し終えるか、プロセスが終わったら `None` を返す。
#[derive(Debug)]
pub struct FakeCliReader {
    lines: VecDeque<String>,
    exit: Arc<Mutex<Option<ProcessExit>>>,
}

impl CliReader for FakeCliReader {
    fn read_line(&mut self) -> Result<Option<String>, AgentError> {
        if self.exit.lock().unwrap().is_some() {
            return Ok(None);
        }
        Ok(self.lines.pop_front())
    }
}

/// [`FakeAgentRuntime`] が受けた呼び出し。
// テストで記録するだけなので、`LaunchSpec` を箱に入れて大きさをそろえない。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum RuntimeCall {
    Start(LaunchSpec),
    Send {
        session: SessionId,
        text: String,
    },
    /// 画像を添えた送信（画像がないときは `Send`）。
    SendImages {
        session: SessionId,
        text: String,
        images: Vec<ImageInput>,
    },
    /// 「今すぐ伝える」の送信（#487）。
    SendNow {
        session: SessionId,
        text: String,
    },
    /// Codex のターンの開始（[`AgentRuntime::start_turn`]）。
    StartTurn {
        session: SessionId,
        text: String,
        attempt: String,
    },
    AnswerPermission {
        session: SessionId,
        request_id: String,
        decision: PermissionDecision,
    },
    Interrupt(SessionId),
    Close(SessionId),
}

/// 呼び出しを記録し、`pending_events` に積んだ出来事を `drain_events` で返す [`AgentRuntime`]。
/// 起動したセッションだけを持ち、それ以外への操作は [`AgentError::NotOwned`] にする。
#[derive(Debug, Default)]
pub struct FakeAgentRuntime {
    pub calls: Vec<RuntimeCall>,
    pub pending_events: VecDeque<DeckEvent>,
    /// `drain_signals` で返す、Codex の合図。
    pub pending_signals: Vec<ExecutorSignal>,
    /// 手の空いていないセッション。[`AgentRuntime::can_run_now`] も [`AgentRuntime::can_start_turn`] も `false`。
    pub busy: BTreeSet<SessionId>,
    /// 次の [`AgentRuntime::start_turn`] を、何も渡さずに失敗にする。
    pub fail_turn: Option<AgentError>,
    /// `drain_spans` で返す実行の記録。
    pub pending_spans: Vec<deck_api::TraceSpan>,
    /// `drain_limits` で返す利用枠の知らせ。
    pub pending_limits: Vec<crate::LimitSeen>,
    pub owned: Vec<SessionId>,
    started: u32,
    turns: u32,
    /// 次の呼び出しを失敗にする（起動できないときの試験用）。
    pub fail_start: bool,
    pub fail_close: bool,
    /// 一時停止の様子（#1237）。入れたセッションだけが [`AgentRuntime::pause_view`] に出る。
    pub views: HashMap<SessionId, crate::PauseView>,
    /// `take_stops` で返す止まった知らせ。
    pub pending_stops: Vec<crate::PauseStop>,
    /// `set_pausing` の印が付いているセッション。
    pub pausing: BTreeSet<SessionId>,
    /// 順番待ちの、発言がメモリにしかないセッション。
    pub unstarted: Vec<SessionId>,
    /// `take_waiting` で返す発言。
    pub waiting: Vec<crate::WaitingMessages>,
    /// プロセスだけを止めたセッション。
    pub parked: Vec<SessionId>,
    /// ターンの外で裏の作業が動いているセッション。
    pub background: Vec<SessionId>,
    /// 終わらせたあと、子孫が残っていないと確かめたセッション。
    pub emptied: Vec<SessionId>,
    /// 入れると、[`AgentRuntime::approval_sender`] が、断りをここに足して「書けた」と返す送り口を返す。
    pub refused_approvals: Option<Arc<Mutex<Vec<ApprovalExpiry>>>>,
    /// その送り口が受け取って「書けた」と返した、人の答え。
    pub answered_approvals: Arc<Mutex<Vec<ApprovalAnswer>>>,
    /// 起動のたびに読めたことにする CLI の版（[`StartedSession::cli_version`]、#671）。
    pub cli_version: Option<String>,
}

impl FakeAgentRuntime {
    fn check_owned(&self, session: &SessionId) -> Result<(), AgentError> {
        if self.owned.contains(session) {
            Ok(())
        } else {
            Err(AgentError::NotOwned(session.clone()))
        }
    }
}

impl AgentRuntime for FakeAgentRuntime {
    fn executor_name(&self) -> &'static str {
        crate::ClaudeCodeExecutor::NAME
    }

    fn start(&mut self, spec: LaunchSpec) -> Result<StartedSession, AgentError> {
        if self.fail_start {
            return Err(AgentError::Spawn("台本の失敗".into()));
        }
        // 本物と同じく、`Resume` は元の ID を使う。
        let id = match &spec.start {
            StartFrom::Resume(id) => id.clone(),
            StartFrom::New | StartFrom::Fork(_) => match &spec.session_id {
                Some(id) => id.clone(),
                None => {
                    self.started += 1;
                    SessionId(format!("fake-session-{}", self.started))
                }
            },
        };
        self.calls.push(RuntimeCall::Start(spec));
        self.owned.retain(|owned| owned != &id);
        self.owned.push(id.clone());
        Ok(StartedSession {
            id,
            pid: 20_000 + self.owned.len() as u32,
            cli_version: self.cli_version.clone(),
        })
    }

    fn send(&mut self, session: &SessionId, text: &str) -> Result<SendOutcome, AgentError> {
        self.send_with_images(session, text, &[])
    }

    fn send_with_images(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        if !self.parked.contains(session) {
            self.check_owned(session)?;
        }
        self.parked.retain(|parked| parked != session);
        if !self.owned.contains(session) {
            self.owned.push(session.clone());
        }
        let (session_id, text) = (session.clone(), text.to_string());
        self.calls.push(if images.is_empty() {
            RuntimeCall::Send {
                session: session_id,
                text,
            }
        } else {
            RuntimeCall::SendImages {
                session: session_id,
                text,
                images: images.to_vec(),
            }
        });
        self.turns += 1;
        Ok(SendOutcome {
            turn_id: Some(TurnId(format!("fake-turn-{}", self.turns))),
            queued: false,
            duplicate: false,
        })
    }

    fn start_turn(
        &mut self,
        session: &SessionId,
        text: &str,
        attempt: &str,
    ) -> Result<(), AgentError> {
        self.check_owned(session)?;
        if let Some(error) = self.fail_turn.take() {
            return Err(error);
        }
        self.calls.push(RuntimeCall::StartTurn {
            session: session.clone(),
            text: text.to_string(),
            attempt: attempt.to_string(),
        });
        Ok(())
    }

    fn can_start_turn(&self, session: &SessionId) -> bool {
        self.owned.contains(session) && !self.busy.contains(session)
    }

    fn can_run_now(&self, session: &SessionId) -> bool {
        !self.busy.contains(session)
    }

    fn drain_signals(&mut self) -> Vec<ExecutorSignal> {
        std::mem::take(&mut self.pending_signals)
    }

    fn can_send_now(&self, _session: &SessionId) -> bool {
        true
    }

    fn send_now(
        &mut self,
        session: &SessionId,
        text: &str,
        _images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.check_owned(session)?;
        self.calls.push(RuntimeCall::SendNow {
            session: session.clone(),
            text: text.to_string(),
        });
        self.turns += 1;
        Ok(SendOutcome {
            turn_id: Some(TurnId(format!("fake-turn-{}", self.turns))),
            queued: false,
            duplicate: false,
        })
    }

    fn answer_permission(
        &mut self,
        session: &SessionId,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), AgentError> {
        self.check_owned(session)?;
        self.calls.push(RuntimeCall::AnswerPermission {
            session: session.clone(),
            request_id: request_id.to_string(),
            decision,
        });
        Ok(())
    }

    fn interrupt(&mut self, session: &SessionId) -> Result<(), AgentError> {
        if self.parked.contains(session) {
            return Ok(());
        }
        self.check_owned(session)?;
        self.calls.push(RuntimeCall::Interrupt(session.clone()));
        Ok(())
    }

    fn close(&mut self, session: &SessionId) -> Result<(), AgentError> {
        self.check_owned(session)?;
        if self.fail_close {
            return Err(AgentError::Io("台本の失敗".into()));
        }
        self.calls.push(RuntimeCall::Close(session.clone()));
        self.owned.retain(|s| s != session);
        Ok(())
    }

    fn set_pausing(&mut self, session: &SessionId, pausing: bool) -> Result<(), AgentError> {
        self.check_owned(session)?;
        if pausing {
            self.pausing.insert(session.clone());
        } else {
            self.pausing.remove(session);
        }
        Ok(())
    }

    fn pause_view(&self, session: &SessionId) -> Option<crate::PauseView> {
        self.views
            .get(session)
            .filter(|_| self.owned.contains(session))
            .cloned()
    }

    fn take_stops(&mut self) -> Vec<crate::PauseStop> {
        std::mem::take(&mut self.pending_stops)
    }

    fn background_sessions(&self) -> Vec<SessionId> {
        self.background.clone()
    }

    fn unstarted_sessions(&self) -> Vec<SessionId> {
        self.unstarted.clone()
    }

    fn take_waiting(&mut self) -> Vec<crate::WaitingMessages> {
        std::mem::take(&mut self.waiting)
    }

    fn left_nothing(&self, session: &SessionId) -> bool {
        self.emptied.contains(session)
    }

    fn parked_sessions(&self) -> Vec<SessionId> {
        self.parked.clone()
    }

    fn drain_events(&mut self) -> Vec<DeckEvent> {
        self.pending_events.drain(..).collect()
    }

    fn drain_spans(&mut self) -> Vec<deck_api::TraceSpan> {
        std::mem::take(&mut self.pending_spans)
    }

    fn drain_limits(&mut self) -> Vec<crate::LimitSeen> {
        std::mem::take(&mut self.pending_limits)
    }

    fn live_sessions(&self) -> Vec<SessionId> {
        self.owned.clone()
    }

    fn approval_sender(
        &mut self,
        _route: ExecutorRoute,
        _session: &SessionId,
        _generation: LaunchGeneration,
    ) -> Result<Box<dyn ApprovalSender>, ApprovalAnswerErrorKind> {
        let refused = self.refused_approvals.clone();
        let refused = refused.ok_or(ApprovalAnswerErrorKind::WrongRoute)?;
        let answered = self.answered_approvals.clone();
        Ok(Box::new(FakeApprovalSender { refused, answered }))
    }
}

/// 答えと断りを、いつも受け取る送り口。
struct FakeApprovalSender {
    refused: Arc<Mutex<Vec<ApprovalExpiry>>>,
    answered: Arc<Mutex<Vec<ApprovalAnswer>>>,
}

impl ApprovalSender for FakeApprovalSender {
    fn validate(&self, _: &ApprovalAnswer) -> Result<ApprovalStamp, ApprovalValidationError> {
        Ok(ApprovalStamp(0))
    }

    fn choices(&self, _: &str) -> Result<Vec<ApprovalChoice>, ApprovalValidationError> {
        Ok(Vec::new())
    }

    fn answer(&self, answer: ApprovalAnswer) -> Result<ApprovalAnswerOutcome, ApprovalAnswerError> {
        self.answered.lock().unwrap().push(answer);
        Ok(ApprovalAnswerOutcome {
            delivery: AnswerDelivery::Written,
            cause: AnswerCause::None,
            recovery: ApprovalRecovery::NotNeeded,
        })
    }

    fn expire(&self, expiry: ApprovalExpiry) -> Result<ApprovalExpiryOutcome, ExpireApprovalError> {
        self.refused.lock().unwrap().push(expiry);
        Ok(ApprovalExpiryOutcome {
            plan: ExpiryPlanKind::Decline,
            approval_delivery: AnswerDelivery::Written,
            cause: ExpiryDeliveryCause::None,
            recovery: ApprovalRecovery::NotNeeded,
        })
    }
}

/// 決めた下書きを返す [`IdeaDrafter`]。複製は同じ状態を共有する。
#[derive(Debug, Clone, Default)]
pub struct FakeIdeaDrafter(Arc<(Mutex<FakeDrafts>, Condvar)>);

#[derive(Debug, Default)]
struct FakeDrafts {
    ideas: Vec<String>,
    failure: Option<String>,
    paused: bool,
}

impl FakeIdeaDrafter {
    /// 受け取った一言。
    pub fn ideas(&self) -> Vec<String> {
        self.state().ideas.clone()
    }

    /// これ以降の下書きを失敗にする。`None` で成功に戻す。
    pub fn fail(&self, reason: Option<&str>) {
        self.state().failure = reason.map(str::to_string);
    }

    /// `true` の間は下書きを返さない。
    pub fn pause(&self, paused: bool) {
        self.state().paused = paused;
        self.0.1.notify_all();
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeDrafts> {
        self.0.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl IdeaDrafter for FakeIdeaDrafter {
    /// 題は「下書き: <一言>」、本文は「## 目的」と一言。
    fn draft(&self, idea: &str) -> Result<IssueText, AgentError> {
        let mut state = self.state();
        state.ideas.push(idea.to_string());
        while state.paused {
            state = self.0.1.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        match &state.failure {
            Some(reason) => Err(AgentError::Protocol(reason.clone())),
            None => Ok(IssueText {
                title: format!("下書き: {idea}"),
                body: format!("## 目的\n{idea}"),
            }),
        }
    }
}

/// 決めた判断を返す [`PrReviewer`]。既定は「通す」。複製は同じ状態を共有する。
#[derive(Debug, Clone, Default)]
pub struct FakePrReviewer(Arc<Mutex<FakeReviews>>);

#[derive(Debug, Default)]
struct FakeReviews {
    requests: Vec<PrReviewRequest>,
    /// PR の番号ごとの判断。ない番号は通す。
    verdicts: std::collections::HashMap<u32, PrVerdict>,
    failure: Option<String>,
    /// 飛ばす理由（[`AgentError::ReviewSkipped`]）。
    skipped: Option<String>,
    /// 名前（なければ `fake`）。
    name: Option<String>,
}

impl FakePrReviewer {
    /// 受け取った頼み。
    pub fn requests(&self) -> Vec<PrReviewRequest> {
        self.state().requests.clone()
    }

    /// `number` の PR を通さない。
    pub fn reject(&self, number: u32, reason: &str) {
        self.state().verdicts.insert(
            number,
            PrVerdict {
                pass: false,
                reason: reason.to_string(),
                test_ideas: None,
                kind: None,
            },
        );
    }

    /// `number` の PR を通し、テストの案を返す。
    pub fn suggest_tests(&self, number: u32, ideas: &str) {
        self.state().verdicts.insert(
            number,
            PrVerdict {
                pass: true,
                reason: "問題は見当たらない".into(),
                test_ideas: Some(ideas.to_string()),
                kind: None,
            },
        );
    }

    /// `number` の PR を、理由 `reason` で通す。
    pub fn pass_with(&self, number: u32, reason: &str) {
        self.reject(number, reason);
        self.state()
            .verdicts
            .entry(number)
            .and_modify(|v| v.pass = true);
    }

    /// `number` の PR を、当たった項目の名前 `kind` を付けて通さない。
    pub fn reject_as(&self, number: u32, kind: &str, reason: &str) {
        self.state().verdicts.insert(
            number,
            PrVerdict {
                pass: false,
                reason: reason.to_string(),
                test_ideas: None,
                kind: Some(kind.to_string()),
            },
        );
    }

    /// `number` の PR を通すように戻す。
    pub fn accept(&self, number: u32) {
        self.state().verdicts.remove(&number);
    }

    /// これ以降のレビューを失敗にする。`None` で戻す。
    pub fn fail(&self, reason: Option<&str>) {
        self.state().failure = reason.map(str::to_string);
    }

    /// これ以降のレビューを飛ばす（ログインしていない、など）。`None` で戻す。
    pub fn skip(&self, reason: Option<&str>) {
        self.state().skipped = reason.map(str::to_string);
    }

    /// 名前を変える（2人目の担当を見分けるため）。
    pub fn set_name(&self, name: &str) {
        self.state().name = Some(name.to_string());
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeReviews> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl PrReviewer for FakePrReviewer {
    fn review(&self, request: &PrReviewRequest) -> Result<PrVerdict, AgentError> {
        let mut state = self.state();
        state.requests.push(request.clone());
        if let Some(reason) = &state.failure {
            return Err(AgentError::Review(reason.clone()));
        }
        if let Some(reason) = &state.skipped {
            return Err(AgentError::ReviewSkipped(reason.clone()));
        }
        Ok(state
            .verdicts
            .get(&request.number)
            .cloned()
            .unwrap_or_else(|| PrVerdict {
                pass: true,
                reason: "問題は見当たらない".into(),
                test_ideas: None,
                kind: None,
            }))
    }

    fn name(&self) -> String {
        self.state().name.clone().unwrap_or_else(|| "fake".into())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::thread;

    use deck_api::SessionRole;

    use super::*;

    fn spec() -> LaunchSpec {
        LaunchSpec {
            route: Default::default(),
            role: SessionRole::Chat,
            started_by: crate::StartedBy::Bot,
            bot_work: false,
            by_person: false,
            bot_repos: Vec::new(),
            cwd: PathBuf::from("/tmp"),
            run_dir: None,
            start: StartFrom::New,
            prompt: None,
            model: None,
            effort: None,
            permission_mode: None,
            risk_policy: crate::RiskPolicy::default(),
            allowed_tools: vec!["Read".into()],
            system_prompt_files: vec![],
            system_prompt_texts: vec![],
            session_id: None,
            generation: None,
            first_seq: 1,
            add_dirs: vec![],
            mcp_config: None,
            mcp_server_names: Vec::new(),
            persist_session: true,
            prior_usage: None,
            remote: None,
            wait_ports: vec![],
            env: vec![],
            push_branch: None,
            plugin_dirs: vec![],
            claude_account: None,
            autonomy: None,
        }
    }

    #[test]
    fn cli_reader_and_writer_work_from_different_threads() {
        let launcher = FakeCliLauncher::with_scripts(vec![vec![
            r#"{"type":"system","subtype":"init"}"#.into(),
        ]]);
        let CliChild {
            mut stdin,
            mut stdout,
            ..
        } = launcher.launch(&spec()).unwrap();
        let reader = thread::spawn(move || stdout.read_line().unwrap());
        let mut input = stdin.take_input().unwrap();
        input.write_line(r#"{"type":"control_request"}"#).unwrap();
        assert_eq!(
            reader.join().unwrap().as_deref(),
            Some(r#"{"type":"system","subtype":"init"}"#)
        );
        assert_eq!(launcher.written.lock().unwrap()[0].lock().unwrap().len(), 1);
        assert_eq!(
            launcher.launched.lock().unwrap()[0].allowed_tools,
            vec!["Read"]
        );

        assert_eq!(stdin.try_wait().unwrap(), None, "まだ動いている");
        stdin.kill().unwrap();
        assert_eq!(stdin.wait().unwrap(), ProcessExit { code: None });
        assert_eq!(
            input.write_line("x"),
            Err(AgentError::Exited { code: None })
        );
        assert!(
            launcher.launch(&spec()).is_err(),
            "台本が尽きたら起動に失敗する"
        );
    }

    #[test]
    fn closing_stdin_ends_process_normally() {
        let launcher = FakeCliLauncher::with_scripts(vec![vec!["line".into()]]);
        let CliChild {
            mut stdin,
            mut stdout,
            ..
        } = launcher.launch(&spec()).unwrap();
        drop(stdin.take_input());
        assert_eq!(stdin.wait().unwrap(), ProcessExit { code: Some(0) });
        assert_eq!(stdout.read_line().unwrap(), None);
    }

    #[test]
    fn runtime_rejects_sessions_it_does_not_own() {
        let mut runtime = FakeAgentRuntime::default();
        let started = runtime.start(spec()).unwrap();
        assert!(runtime.send(&started.id, "hi").is_ok());
        let external = SessionId("external".into());
        assert_eq!(
            runtime.send(&external, "hi"),
            Err(AgentError::NotOwned(external.clone()))
        );
        runtime.close(&started.id).unwrap();
        assert!(
            runtime.interrupt(&started.id).is_err(),
            "閉じたセッションは持っていない"
        );
    }
}
