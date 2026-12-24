//! 実行役（executor）：セッションを動かすコーディングエージェントの CLI ごとの違いをまとめる型（#90）。
//!
//! 実行役ごとに違うのは、起動の引数と環境変数、出力の行の読み方、入力（発言・権限への答え・中断）の
//! 行の書き方。子プロセスの起動・回収（[`crate::ProcessCliLauncher`]）と、読むスレッドや出来事の受け渡し
//! （[`crate::ClaudeRuntime`]）はどの実行役でも同じものを使う。
//!
//! 今ある実行役は [`ClaudeCodeExecutor`] だけ。Codex などを足すときは、[`Executor`] と
//! [`ExecutorSession`] を実装し、[`crate::ProcessCliLauncher::with_executor`] で渡す。
//!
//! [`crate::ClaudeIdeaDrafter`] と [`crate::ClaudePrReviewer`] は出力を自分で Claude Code の形として
//! 読むので、Claude Code を起動する起動役でだけ使う。

use std::fmt;

use deck_api::{AgentSession, DeckEvent, HostId, SessionId, Timestamp, TraceSpan, TurnId};

use crate::machine::Machine;
use crate::otel::TraceExport;
use crate::{
    AgentError, ImageInput, LaunchSpec, LimitSeen, PauseStop, PauseView, PermissionDecision,
};

/// コーディングエージェントの CLI 1種類。
pub trait Executor: Send + Sync + fmt::Debug {
    /// 実行役の名前（`claude_code` など）。起動の記録（[`crate::launch_stamp`]）に残す。
    fn name(&self) -> &'static str;
    /// [`crate::ProcessCliLauncher`] の既定のプログラム（PATH から探す名前）。
    fn default_program(&self) -> &'static str;
    /// 起動の引数。プロンプトは引数でなく stdin に書く。
    fn args(&self, spec: &LaunchSpec) -> Result<Vec<String>, AgentError>;
    /// 起動するプロセスに足す環境変数。別の端末で動かすときも付ける。
    fn launch_env(&self) -> &'static [(&'static str, &'static str)];
    /// CLI の版を聞く引数（#225 の③）。聞けない実行役は `None`（版は読まず「不明」のまま）。
    fn version_args(&self) -> Option<&'static [&'static str]> {
        None
    }
    /// 実行役自身のトレース（OpenTelemetry）を `export` へ送らせる環境変数。送らせられない実行役は `None`。
    fn trace_env(
        &self,
        _export: &TraceExport,
        _session: &SessionId,
    ) -> Option<Vec<(String, String)>> {
        None
    }
    /// 1つのセッションの状態を作る。`pid` は起動した子プロセス（まだ起こしていなければ 0）。
    fn session(
        &self,
        spec: &LaunchSpec,
        id: SessionId,
        host: HostId,
        pid: u32,
    ) -> Box<dyn ExecutorSession>;
}

/// 1つのセッションの状態。CLI の出力の行と Deck からの操作を受けて、[`SessionOutput`] を返す。
/// 子プロセスやスレッドは持たない（持つのは [`crate::ClaudeRuntime`]）。
pub trait ExecutorSession: Send {
    /// 今の記録。
    fn snapshot(&self) -> AgentSession;
    /// 終わっていればその終了コード（シグナルで終わったときは `Some(None)`）。
    fn exit_code(&self) -> Option<Option<i32>>;
    /// ターンを処理している。
    fn busy(&self) -> bool;
    /// ターンの外で動き続けている裏の作業（コマンド、サブエージェント）の数。プロセスを終わらせると
    /// 失われる。知らせない実行役は 0（#807）。
    fn background_tasks(&self) -> usize {
        0
    }
    /// Deck が終わらせようとしている。このあとシグナルで終わっても失敗にしない。
    fn set_closing(&mut self);
    /// 起動する前に読んだ CLI の版（#225 の③）。[`ExecutorSession::started`] より先に呼ぶ。CLI が
    /// 自分で知らせる版があれば、届いたときにそちらで置き換えてよい。
    fn note_cli_version(&mut self, _version: String) {}
    /// 起動した直後に1回呼ぶ。
    fn started(&mut self, now: Timestamp) -> SessionOutput;
    /// 発言を送る。返す値は (作業中だったので後で処理される, 出力)。
    fn send(
        &mut self,
        text: &str,
        images: &[ImageInput],
        turn: TurnId,
        now: Timestamp,
    ) -> Result<(bool, SessionOutput), AgentError>;
    /// 権限の確認（`request_id`）に答える。
    fn answer_permission(
        &mut self,
        request_id: &str,
        decision: PermissionDecision,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError>;
    /// 今のターンを止める。`request_id` は CLI への要求に付ける ID。
    fn interrupt(&mut self, request_id: &str, now: Timestamp) -> Result<SessionOutput, AgentError>;
    /// プロセスを終わらせる前に、今のターンを止める。利用者や bot が止めたことにはしない（#1237）。
    fn interrupt_to_close(
        &mut self,
        request_id: &str,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        self.interrupt(request_id, now)
    }
    /// 版を切り替える前に、操作の切れ目で一時停止するように頼む・やめる（#1237）。何度付けても同じ。
    /// 切れ目で止められない実行役は何もしない（ターンの終わりまで待つ）。
    fn set_pausing(&mut self, _pausing: bool, _now: Timestamp) -> SessionOutput {
        SessionOutput::default()
    }
    /// 今の様子。
    fn pause_view(&self) -> PauseView {
        PauseView {
            in_turn: self.busy(),
            ..PauseView::default()
        }
    }
    /// 前に呼んでから、一時停止で止まった知らせを取り出す。
    fn take_stops(&mut self) -> Vec<PauseStop> {
        Vec::new()
    }
    /// 前に呼んでから届いた、利用枠の知らせを取り出す（#1223）。知らせない実行役は空。
    fn take_limits(&mut self) -> Vec<LimitSeen> {
        Vec::new()
    }
    /// 時間で変わる状態を進める。[`crate::ClaudeRuntime`] が、出来事を取り出すたびに呼ぶ。
    fn tick(&mut self, _now: Timestamp) -> SessionOutput {
        SessionOutput::default()
    }
    /// CLI の stdout の1行。
    fn line(&mut self, line: &str, now: Timestamp) -> SessionOutput;
    /// プロセスが終わった。
    fn exit(&mut self, code: Option<i32>, now: Timestamp) -> SessionOutput;
}

/// 状態を変えた結果。`events` と `spans` は deck-service に渡し、`replies` は CLI の stdin に書く。
#[derive(Debug, Default)]
pub struct SessionOutput {
    pub events: Vec<DeckEvent>,
    pub replies: Vec<String>,
    /// 実行の記録（#160）。出来事とは別に保存する。
    pub spans: Vec<TraceSpan>,
}

/// Claude Code（`claude -p --input-format stream-json --output-format stream-json`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClaudeCodeExecutor;

/// Deck が起動する `claude` に渡す環境変数。
const CLAUDE_LAUNCH_ENV: [(&str, &str); 3] = [
    ("CLAUDE_CODE_ENTRYPOINT", "project-deck"),
    // `running`・`requires_action`・`idle` の出来事を出させる。
    ("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS", "1"),
    // 裏のサブエージェントが動いていても、ターンの終わりで `idle` を出させる（#1237）。裏だけ動く会話を
    // 「作業中」と見せるのは、`background_tasks_changed` を見て Deck が決める。
    ("CLAUDE_CODE_BG_TASKS_REPORT_RUNNING", "0"),
];

impl ClaudeCodeExecutor {
    /// [`Executor::name`] の値。
    pub const NAME: &'static str = "claude_code";
}

impl Executor for ClaudeCodeExecutor {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn default_program(&self) -> &'static str {
        "claude"
    }

    fn version_args(&self) -> Option<&'static [&'static str]> {
        Some(&["--version"])
    }

    fn args(&self, spec: &LaunchSpec) -> Result<Vec<String>, AgentError> {
        crate::claude_args(spec)
    }

    fn launch_env(&self) -> &'static [(&'static str, &'static str)] {
        &CLAUDE_LAUNCH_ENV
    }

    fn trace_env(
        &self,
        export: &TraceExport,
        session: &SessionId,
    ) -> Option<Vec<(String, String)>> {
        Some(crate::otel::trace_env(export, session))
    }

    fn session(
        &self,
        spec: &LaunchSpec,
        id: SessionId,
        host: HostId,
        pid: u32,
    ) -> Box<dyn ExecutorSession> {
        Box::new(Machine::new(spec, id, host, pid).with_ms_clock(crate::runtime::now_ms))
    }
}

impl ExecutorSession for Machine {
    fn snapshot(&self) -> AgentSession {
        Machine::snapshot(self)
    }

    /// `init` の `claude_code_version` が届いたら、そちらで置き換わる。
    fn note_cli_version(&mut self, version: String) {
        Machine::note_cli_version(self, version);
    }

    fn exit_code(&self) -> Option<Option<i32>> {
        Machine::exit_code(self)
    }

    fn busy(&self) -> bool {
        Machine::busy(self)
    }

    fn background_tasks(&self) -> usize {
        Machine::background_tasks(self)
    }

    fn set_closing(&mut self) {
        self.closing = true;
    }

    fn started(&mut self, now: Timestamp) -> SessionOutput {
        Machine::started(self, now)
    }

    fn send(
        &mut self,
        text: &str,
        images: &[ImageInput],
        turn: TurnId,
        now: Timestamp,
    ) -> Result<(bool, SessionOutput), AgentError> {
        Machine::send(self, text, images, turn, now)
    }

    fn answer_permission(
        &mut self,
        request_id: &str,
        decision: PermissionDecision,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        Machine::answer_permission(self, request_id, decision, now)
    }

    fn interrupt(&mut self, request_id: &str, now: Timestamp) -> Result<SessionOutput, AgentError> {
        Machine::interrupt(self, request_id, now)
    }

    fn interrupt_to_close(
        &mut self,
        request_id: &str,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        Machine::interrupt_to_close(self, request_id, now)
    }

    fn set_pausing(&mut self, pausing: bool, now: Timestamp) -> SessionOutput {
        Machine::set_pausing(self, pausing, now)
    }

    fn pause_view(&self) -> PauseView {
        Machine::pause_view(self)
    }

    fn take_stops(&mut self) -> Vec<PauseStop> {
        Machine::take_stops(self)
    }

    fn take_limits(&mut self) -> Vec<LimitSeen> {
        Machine::take_limits(self)
    }

    fn tick(&mut self, now: Timestamp) -> SessionOutput {
        Machine::tick(self, now)
    }

    fn line(&mut self, line: &str, now: Timestamp) -> SessionOutput {
        Machine::line(self, line, now)
    }

    fn exit(&mut self, code: Option<i32>, now: Timestamp) -> SessionOutput {
        Machine::exit(self, code, now)
    }
}
