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

use deck_api::{
    AgentSession, DeckEvent, HostId, SessionId, SessionSkill, Timestamp, TraceSpan, TurnId,
};

use crate::machine::Machine;
use crate::otel::TraceExport;
use crate::{
    AgentError, ApprovalAnswer, ApprovalAnswerPlan, ApprovalAnswerSessionError, ApprovalChoice,
    ApprovalExpiry, ApprovalValidationError, ExecutorRoute, ExecutorSignal,
    ExpireApprovalErrorKind, ExpiryPlan, ImageInput, LaunchGeneration, LaunchInputs, LaunchSpec,
    LimitSeen, PauseStop, PauseView, PermissionDecision, Reclaimed, RecoveryTarget, Supervision,
};

/// 起動の入力が、検査の後に変わっていないかをもう一度見る（[`Executor::launch_recheck`]）。
pub type LaunchRecheck = Box<dyn FnOnce() -> Result<(), LaunchPreparationError> + Send>;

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
    /// 子孫（子プロセスが始めたプロセス）が消えるまで、終了も実行枠の解放も待つか。
    ///
    /// `true` なら、直接の子が終わっても、子孫の停止を確認するまで、終わりの出来事を出さず、実行枠を空けない。
    /// 既定は `false`：直接の子の終わりだけを待つ（Claude の動き。#90 設計 v2.9 §2.2「孤児隔離の新規要件を既存
    /// Claude に暗黙適用しない」）。グループの作成・登録・停止の証拠（#773）は、この値で変わらない。
    fn supervise_descendants(&self) -> bool {
        false
    }
    /// この実行役のセッションが使う経路（保存済み `executor_route` と照合する）。
    fn route(&self) -> ExecutorRoute {
        ExecutorRoute::ClaudeCode
    }
    /// 起動の入力（実行役が従う設定のファイルなど）を読む。[`Self::prepare_launch`] に I/O をさせないために分ける。
    /// 検査をしない実行役は `None`。
    fn inspect_launch(&self, _spec: &LaunchSpec) -> Option<LaunchInputs> {
        None
    }
    /// もう一度読み、[`Self::prepare_launch`] が見たときから変わっていないかを確かめる。検査を通った内容から起こす
    /// 実行役（[`PreparedLaunch::program`] を決めるもの）だけに、起こす直前と、準備ができた後に聞く。
    /// ファイルを読むので、ロックの外の別のスレッドへ持ち出せる形で返す。`None` は、起動した時点で準備ができている
    /// 実行役（Claude）。
    fn launch_recheck(
        &self,
        _spec: &LaunchSpec,
        _prepared: &PreparedLaunch,
    ) -> Option<LaunchRecheck> {
        None
    }
    /// 起動の前の検査（v2.9 §2.1）。同期・I/Oなしで、実行先・argv・環境・実効の承認方針と sandbox を決める。
    /// 失敗したらプロセスを起動せず、他の実行役へ自動で代わらない。既定は、検査をしない実行役（Claude）のためのもので、
    /// 失敗しない。argv は決めずに空で返し、起動役が [`Self::args`] で作る（指示のファイルを読むので、ここでは呼ばない）。
    /// `version_args`・`trace_env` は実行も上書きもしない。
    fn prepare_launch(
        &self,
        request: &LaunchPreparationRequest<'_>,
    ) -> Result<PreparedLaunch, LaunchPreparationError> {
        Ok(PreparedLaunch {
            program: None,
            version: None,
            cwd: request.spec.cwd.clone(),
            argv: Vec::new(),
            env: self
                .launch_env()
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            approval_policy: None,
            sandbox: None,
            required_capabilities: Vec::new(),
            inputs: None,
        })
    }
}

/// 起動の区分。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchKind {
    Start,
    Resume,
}

/// 再開の束縛（保存済み。再開は同じ実行役・作業領域・プロファイル版・thread だけ）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeBinding {
    pub thread_id: String,
    pub cwd: std::path::PathBuf,
    pub profile_revision: u64,
}

/// [`Executor::prepare_launch`] の入力。束縛済みのプロファイル・設定版・要求の方針は実行役が持つ。
#[derive(Debug, Clone)]
pub struct LaunchPreparationRequest<'a> {
    pub spec: &'a LaunchSpec,
    pub kind: LaunchKind,
    /// この起動の終わりを、何を単位に確かめられるか（[`crate::CliLauncher::supervision`]）。
    pub supervision: Supervision,
    /// 起動の入力を読んだ結果（[`Executor::inspect_launch`]）。
    pub inputs: Option<LaunchInputs>,
    /// `kind == Resume` のとき、保存済みの束縛。
    pub resume: Option<ResumeBinding>,
}

/// Codex の承認方針。`on-failure` は旧互換で、初版は選べない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalPolicy {
    Untrusted,
    OnRequest,
    OnFailure,
    Never,
}

/// Codex の sandbox。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxMode {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

/// 検査を通った起動の内容。`env` にはプロファイルの値がそのまま入るので、記録や画面に出さない（`Debug` も名前だけ）。
///
/// `program` があれば、起動はこの値だけから組み立てる（[`crate::CliLauncher::launch_prepared`]）。検査をしない
/// 実行役（Claude）では `program` は `None`、`argv` は空で、「決めていない」の意味。起動は今までどおり
/// [`LaunchSpec`] から組み立てる。
#[derive(Clone, PartialEq, Eq)]
pub struct PreparedLaunch {
    /// 検証済みの実行先（絶対パス）。`None` は既存どおり launcher の `program`。
    pub program: Option<std::path::PathBuf>,
    /// 実行先の版。版を決めない実行役は `None`。
    pub version: Option<String>,
    pub cwd: std::path::PathBuf,
    pub argv: Vec<String>,
    /// 許可する環境変数（キーと値）。`program` があるときは、親の環境を引き継がず、これだけを渡す。
    pub env: Vec<(String, String)>,
    pub approval_policy: Option<ApprovalPolicy>,
    pub sandbox: Option<SandboxMode>,
    pub required_capabilities: Vec<String>,
    /// 検査した起動の入力。
    pub inputs: Option<LaunchInputs>,
}

impl fmt::Debug for PreparedLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env: Vec<&String> = self.env.iter().map(|(key, _)| key).collect();
        f.debug_struct("PreparedLaunch")
            .field("program", &self.program)
            .field("version", &self.version)
            .field("cwd", &self.cwd)
            .field("argv", &self.argv)
            .field("env", &env)
            .field("approval_policy", &self.approval_policy)
            .field("sandbox", &self.sandbox)
            .field("required_capabilities", &self.required_capabilities)
            .field("inputs", &self.inputs)
            .finish()
    }
}

/// 起動の前の検査で断った理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchPreparationError {
    BinaryUnverified,
    UnsupportedVersion,
    InvalidLaunchSpec,
    ApprovalPolicyRejected,
    SandboxRejected,
    ReviewTargetMissing,
    CapabilityUnavailable,
    ResumeBindingMismatch,
    /// ホストの隔離（承認後も効くもの）を独立に確認できない。
    HostIsolationUnverified,
    /// 実行ごとの cgroup で動かせないので、子孫まで終わったことを確かめられない。
    SupervisionUnavailable,
}

impl LaunchPreparationError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BinaryUnverified => "binary_unverified",
            Self::UnsupportedVersion => "unsupported_version",
            Self::InvalidLaunchSpec => "invalid_launch_spec",
            Self::ApprovalPolicyRejected => "approval_policy_rejected",
            Self::SandboxRejected => "sandbox_rejected",
            Self::ReviewTargetMissing => "review_target_missing",
            Self::CapabilityUnavailable => "capability_unavailable",
            Self::ResumeBindingMismatch => "resume_binding_mismatch",
            Self::HostIsolationUnverified => "host_isolation_unverified",
            Self::SupervisionUnavailable => "supervision_unavailable",
        }
    }
}

/// 起動のあと、送受信を始めてよいか（Codex の initialize → 認証 → thread の確認）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    Initializing(ReadinessStage),
    Ready,
    /// 契約に合わない。ターンを始めない。
    Rejected,
    /// 準備の途中で、Deck が閉じた。
    Closing,
}

/// 初期化のどこまで進んだか（期限の種類を分ける）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadinessStage {
    /// 子の起動と `initialize` の応答待ち（全体で10秒）。
    Initialize,
    /// 認証の確認待ち（30秒）。
    Auth,
    /// 効いている設定の読み返しの応答待ち（30秒）。
    Settings,
    /// `thread/start`・`thread/resume` の応答待ち（30秒）。
    Thread,
    /// thread の開始の後の、2回目の読み返しの応答待ち（30秒）。
    SettingsAgain,
    /// 起動の入力の、最後の検査待ち（30秒。[`Executor::launch_recheck`]）。
    Inputs,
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
    /// 発言を送る。返す値は (作業中だったので後で処理される, 出力)。Codex は、作業中なら断る。
    fn send(
        &mut self,
        text: &str,
        images: &[ImageInput],
        turn: TurnId,
        now: Timestamp,
    ) -> Result<(bool, SessionOutput), AgentError>;
    /// [`crate::AgentRuntime::start_turn`] の中身。始められなければ、何も変えずに断る。
    fn start_turn(
        &mut self,
        _text: &str,
        _attempt: &str,
        _turn: TurnId,
        _now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        Err(AgentError::Protocol(
            "この実行役は、試行を分けて渡せない".into(),
        ))
    }
    /// 今 [`ExecutorSession::start_turn`] で始められるか。
    fn can_start_turn(&self) -> bool {
        false
    }
    /// `serial` の `turn/start` の応答を、まだ待っているか。
    fn turn_unanswered(&self, _serial: u64) -> bool {
        false
    }
    /// 今 [`ExecutorSession::send_now`] で割り込めるか。割り込む渡し方のない実行役は `false`。
    fn can_send_now(&self) -> bool {
        false
    }
    /// 「今すぐ伝える」（#487）。今のターンを終わらせて、この発言に答えさせる。割り込めなければ、ふつうに送る。
    /// `request_id` は CLI への要求に付ける ID。返す値は [`ExecutorSession::send`] と同じ。
    fn send_now(
        &mut self,
        text: &str,
        images: &[ImageInput],
        turn: TurnId,
        _request_id: &str,
        now: Timestamp,
    ) -> Result<(bool, SessionOutput), AgentError> {
        self.send(text, images, turn, now)
    }
    /// 権限の確認（`request_id`）に答える。
    fn answer_permission(
        &mut self,
        request_id: &str,
        decision: PermissionDecision,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError>;
    /// 答えを待っている権限の確認を、保留にしてよいか（[`crate::AgentRuntime::may_hold`]）。
    fn may_hold(&self, _request_id: &str) -> bool {
        false
    }
    /// 今のターンを止める。`request_id` は CLI への要求に付ける ID。
    fn interrupt(&mut self, request_id: &str, now: Timestamp) -> Result<SessionOutput, AgentError>;
    /// 回収の対象（元の世代・ターン）を止める。既定は「今のターンを止める」（Claude は1ターンずつなので同じ）。
    /// 対象のターンが今のターンでなければ、何も送らずに空の出力を返す（別のターンを止めない）。
    fn interrupt_target(
        &mut self,
        request_id: &str,
        _target: &crate::RecoveryTarget,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        self.interrupt(request_id, now)
    }
    /// 対象のターンを止めている途中か（頼んでから、終わりを確かめるまで）。
    fn stopping(&self, _target: &crate::RecoveryTarget) -> bool {
        false
    }
    /// [`SessionOutput::stop_started`] で知らせた「止める」が、まだ終わっていないか。
    fn stop_open(&self, _serial: u64) -> bool {
        false
    }
    /// 「止める」の終わりを、もう一度確かめる。見張りが、終わるまでの間に何度か呼ぶ。
    fn recheck_stop(&mut self, _serial: u64) -> SessionOutput {
        SessionOutput::default()
    }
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
    /// 起動のあと、最初の発言に続けて1回だけ書く、技能の一覧を聞く行（#2431）。一覧のない実行役と、
    /// 一覧を出さない会話は `None`。
    fn ask_skills(&self) -> Option<String> {
        None
    }
    /// 技能の一覧。まだ分からなければ `None`。
    fn skills(&self) -> Option<Vec<SessionSkill>> {
        None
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
    /// 時間で変わる状態を進める。[`crate::ClaudeRuntime`] が、出来事を取り出すたびに呼ぶ。
    fn tick(&mut self, _now: Timestamp) -> SessionOutput {
        SessionOutput::default()
    }
    /// CLI の stdout の1行。
    fn line(&mut self, line: &str, now: Timestamp) -> SessionOutput;
    /// プロセスが終わった。Codex では「終わる途中」：ターンと判断待ちを閉じるだけで、終わりは
    /// [`ExecutorSession::reclaimed`] が出す。子がまだ動いていることもある。
    fn exit(&mut self, code: Option<i32>, now: Timestamp) -> SessionOutput;
    /// 子孫も含めて消えたと証明した（Codex 用）。[`ExecutorSession::exit`] のあとに1回だけ呼ぶ。証明がなければ呼べない。
    fn reclaimed(
        &mut self,
        _proof: &Reclaimed,
        _code: Option<i32>,
        _now: Timestamp,
    ) -> SessionOutput {
        SessionOutput::default()
    }
    /// 送受信を始めてよいか。Claude は起動した時点で `Ready`。
    fn readiness(&self) -> Readiness {
        Readiness::Ready
    }
    /// 起動の入力の最後の検査に通った（[`ReadinessStage::Inputs`]）。送受信を始め、最初の発言を渡す（途中で中断されて
    /// いれば渡さない）。返す値は (提供元の会話の ID, 発言を渡したか, 出力)。その段でないか、終わる途中なら、何もせず `None`。
    fn admit(
        &mut self,
        _prompt: Option<(TurnId, &str)>,
        _now: Timestamp,
    ) -> Option<(String, bool, SessionOutput)> {
        None
    }
    /// この起動の世代（[`LaunchSpec::generation`]）。Claude は使わない。
    fn set_generation(&mut self, _generation: LaunchGeneration) {}
    /// 承認の経路。
    fn route(&self) -> ExecutorRoute {
        ExecutorRoute::ClaudeCode
    }
    /// 人の承認の回答（Codex 用。v2.9 §3.1）。受付と消費の境界はここ。Claude は呼ばれない（誤経路は拒否）。
    fn answer_approval(
        &mut self,
        _answer: &ApprovalAnswer,
        _now: Timestamp,
    ) -> Result<ApprovalAnswerPlan, ApprovalAnswerSessionError> {
        Err(ApprovalAnswerSessionError::WrongRoute)
    }
    /// 承認の期限処理（Codex 用。v2.9 §3.3）。人の回答と同じ表・同じ印を使う。
    fn expire_approval(
        &mut self,
        _expiry: &ApprovalExpiry,
        _now: Timestamp,
    ) -> Result<ExpiryPlan, ExpireApprovalErrorKind> {
        Err(ExpireApprovalErrorKind::WrongRoute)
    }
    /// 承認の返信を書き始めてよいか。よければ「送信中」にして [`BeginSend::Go`] を返す。検査と状態の変更を、同じ
    /// ロックの中のこの1回の呼び出しで行うので、あとから届いた取り下げは、もう書き始めた返信を止めたことにならない
    /// （#90 設計 v2.9l 2.3）。呼ぶのは書き込みのスレッドだけ。`deadline` は人の答えにだけ渡す。
    fn begin_send(
        &mut self,
        _request_id: &str,
        _deadline: Option<Timestamp>,
        _now: Timestamp,
    ) -> BeginSend {
        BeginSend::Revoked
    }
    /// 承認の返信を書き終えた（届いたか分からないときも）。
    fn finish_send(&mut self, _request_id: &str) {}
    /// まだ書き始めていない承認の返信を、書かないことにする。
    fn revoke_send(&mut self, _request_id: &str) {}
    /// 答えを出さなかった要求の後始末が要らない：対象のターンが終わったか、提供元が要求を取り下げた。`stopping` は、
    /// ターンを止めるために選ばれた答え（取り下げだけでは、ターンは止まっていない）。
    fn nothing_to_recover(
        &self,
        _request_id: &str,
        _target: &RecoveryTarget,
        _stopping: bool,
    ) -> bool {
        false
    }
    /// 答えを保存する前の検査。状態を変えない（#90 設計 追補A）。
    fn validate_approval(
        &self,
        _answer: &ApprovalAnswer,
        _now: Timestamp,
    ) -> Result<(), ApprovalValidationError> {
        Err(ApprovalValidationError::WrongRoute)
    }
    /// いま選べる答え。答え終えたか、知らない要求なら空。
    fn approval_choices(&self, _request_id: &str) -> Vec<ApprovalChoice> {
        Vec::new()
    }
    /// 世代をまたぐ回収の対象（元世代で確認できたターンを持つ）。
    fn recovery_target(&self) -> Option<RecoveryTarget> {
        None
    }
    /// 「止める」を受けた回数（[`crate::ApprovalStamp`] に入れる）。
    fn stop_count(&self) -> u64 {
        0
    }
    /// 答えたか期限になった要求を閉じる：カードを消し、待ちを数え直す。`AttentionResolved` は出さない（答えを保存した
    /// 側が記録する）。
    fn close_request(&mut self, _request_id: &str, _now: Timestamp) -> SessionOutput {
        SessionOutput::default()
    }
    /// 保留中の承認要求の Deck 要求 ID。
    fn open_approvals(&self) -> Vec<String> {
        Vec::new()
    }
    /// 承認要求の操作指紋（UI へは出さない。deck-service が保存して回答・期限処理に添える）。
    fn approval_fingerprint(&self, _request_id: &str) -> Option<String> {
        None
    }
    /// 消費済み印の件数（容量の観測用。早期削除はしない）。
    fn consumed_stamps(&self) -> usize {
        0
    }
    /// 必須フレームの破損・契約不一致などで、このプロセスをもう信用できない。ランタイムが子を止める。
    fn fatal(&self) -> bool {
        false
    }
    /// 信用できなくなったわけのうち、会話に出す文が決まっているもの（「…ので」に続く）。
    fn fatal_why(&self) -> Option<&'static str> {
        None
    }
}

/// [`ExecutorSession::begin_send`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeginSend {
    Go,
    /// 失効した（取り下げ・差分の更新・ターンの終わり・契約違反など）。
    Revoked,
    /// 人の答えの期限を過ぎた。
    Deadline,
}

/// 状態を変えた結果。`replies` のほかは deck-service に渡し、`replies` は CLI の stdin に書く。
#[derive(Debug, Default)]
pub struct SessionOutput {
    pub events: Vec<DeckEvent>,
    pub replies: Vec<String>,
    /// 実行の記録（#160）。出来事とは別に保存する。
    pub spans: Vec<TraceSpan>,
    /// 利用枠の知らせ（#1223）。知らせない実行役は空。
    pub limits: Vec<LimitSeen>,
    /// ターンを止め始めた（#90 設計 v2.9l 2.6）。ランタイムが期限を計り、終わらなければ回収する。Claude は `None`。
    pub stop_started: Option<u64>,
    /// ターンを頼んだ（[`ExecutorSession::turn_unanswered`] の番号）。ランタイムが期限を計り、応答がなければ回収する。
    /// Claude は `None`。
    pub turn_asked: Option<u64>,
    /// 呼ぶ側への合図。`events` の後に渡す。Claude は空。
    pub signals: Vec<ExecutorSignal>,
    /// 答えたか期限になって閉じた承認の要求（[`ExecutorSession::close_request`]）。Claude は空。
    pub closed_requests: Vec<String>,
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

    fn can_send_now(&self) -> bool {
        Machine::can_send_now(self)
    }

    fn send_now(
        &mut self,
        text: &str,
        images: &[ImageInput],
        turn: TurnId,
        request_id: &str,
        now: Timestamp,
    ) -> Result<(bool, SessionOutput), AgentError> {
        Machine::send_now(self, text, images, turn, request_id, now)
    }

    fn answer_permission(
        &mut self,
        request_id: &str,
        decision: PermissionDecision,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        Machine::answer_permission(self, request_id, decision, now)
    }

    fn may_hold(&self, request_id: &str) -> bool {
        Machine::may_hold(self, request_id)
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

    fn ask_skills(&self) -> Option<String> {
        Machine::ask_skills(self)
    }

    fn skills(&self) -> Option<Vec<SessionSkill>> {
        Machine::skills(self)
    }

    fn pause_view(&self) -> PauseView {
        Machine::pause_view(self)
    }

    fn take_stops(&mut self) -> Vec<PauseStop> {
        Machine::take_stops(self)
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
