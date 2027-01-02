//! Codex app-server（stdio の双方向 JSON-RPC）の実行役（#90 設計 v2.9）。
//!
//! [`CodexAppServerExecutor`] は #550 の [`Executor`] の裏に置く。`exec --json` と ACP は使わない。
//! ワイヤの形は固定スキーマ（契約テストの fixture）が正本で、このファイルの形は「検証済み版の許可リスト」
//! （[`KNOWN_VERSIONS`]）に載った版でだけ有効になる。**許可リストは空**（実バイナリの契約テストが通るまで、
//! どの版も起動できない＝fail closed）。
//!
//! 承認の扱いは §3：server 発の要求の元 RPC ID は [`ApprovalBindings`] にだけ持ち、人の回答と期限処理が
//! 同じ表・同じ印で一つの終端だけを取る。許可（accept）は、表示でき、worktree の内側に収まる単発の操作に
//! 限る。`acceptForSession`・execpolicy／network-policy の amendment・managed network・permissions・
//! MCP elicitation・未知の要求は許可に割り当てない。
//! ここまでは、確認を使う仮の版だけの話で、確認を使わない版（[`Approvals::Never`]）では、来た確認を全部断る。

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use deck_api::{
    AgentSession, ApprovalOffer, AttentionId, AttentionItem, AttentionKind, AttentionResolved,
    AttentionStatus, ContentBlock, ConversationMessage, DeckEvent, Freshness, HostId, MessageRole,
    ObservationSource, OwnedProcess, Ownership, PERMISSION_WAIT_SECS, PermissionRequest, Provider,
    SessionId, SessionObservation, SessionState, TextBlock, TimeoutDefault, Timestamp, Truncation,
    TurnFinished, TurnId, Usage, attention_groups::REDACTED_HEAD, private_key_header, unseen_char,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::approval::{Admit, ApprovalBindings, ApprovalMethod, PendingBinding, Reopen, RpcId};
use crate::{
    AgentError, ApprovalAnswer, ApprovalAnswerPlan, ApprovalAnswerSessionError, ApprovalChoice,
    ApprovalExpiry, ApprovalPolicy, ApprovalValidationError, BeginSend, CancelUnrepresentable,
    DeclineUnrepresentable, Executor, ExecutorRoute, ExecutorSession, ExecutorSignal,
    ExpireApprovalErrorKind, ExpiryPlan, ImageInput, LaunchGeneration, LaunchKind,
    LaunchPreparationError, LaunchPreparationRequest, LaunchRecheck, LaunchSpec,
    PermissionDecision, PreparedLaunch, ProviderTurnId, Readiness, ReadinessStage, Reclaimed,
    RecoveryTarget, ResumeBinding, SandboxMode, SessionOutput, StartFrom, Supervision,
};

mod accept;
mod binary;
mod desk;
mod launch_inputs;
mod leftover;
mod readback;
mod requests;

use accept::{AcceptPass, Decision, rpc_reply};
use leftover::Leftover;
use readback::SettingsRead;
use requests::Request;

pub use binary::{BinaryIdentity, BinaryRefusal, VerifiedBinary, inspect_binary};
pub use desk::{CodexDenial, CodexDesk, CodexRefusal, CodexSetup, private_dir};
pub use launch_inputs::{
    Approvals, FORBIDDEN as FORBIDDEN_NAMES, HomeItem, InputContent, InputDirs, InputLayer,
    InputName, InputRefusal, InputRefusalReason, KNOWN_VERSIONS, KnownVersion, LaunchInputs,
    PermissionProfile, Setting, inspect_launch_inputs, render_config,
};

/// 初版の最低の検証候補（これ未満は不可。新しい版も自動では可にしない）。
pub const MIN_CODEX_VERSION: (u32, u32, u32) = (0, 177, 4);

/// 起動前に必ず確認する能力（検証済み版の許可リスト＋固定スキーマで確かめたものだけ）。
pub const REQUIRED_CAPABILITIES: [&str; 5] = [
    "thread/start",
    "thread/resume",
    "turn/interrupt",
    "approval/commandExecution",
    "approval/fileChange",
];

/// 要求に `availableDecisions` が無いときに、固定スキーマが許す決定。
const DEFAULT_DECISIONS: [&str; 3] = ["accept", "decline", "cancel"];

/// ホストの隔離の独立した確認。Codex の設定・作業ディレクトリの検査は、承認後も効く隔離の証明ではない
/// （承認で sandbox の外へ出られる）ので、OS／コンテナ側の隔離をこの口で確認する。確認できなければ起動しない。
pub trait HostIsolationCheck: Send + Sync + std::fmt::Debug {
    /// `cwd` で動かす app-server が、ホストの隔離（承認後も効く境界）の内側にあると確認できれば `true`。
    fn verified(&self, cwd: &std::path::Path) -> bool;
}

/// 検証済み版・方針・隔離の設定。管理側が明示有効化するまで Codex は起動しない。
#[derive(Debug, Clone)]
pub struct CodexProfile {
    /// 固定して確かめた版の表。**既定は [`KNOWN_VERSIONS`]（空）**で、どの実行ファイルも通さない。差し替えるのは
    /// 試験だけ。
    pub known_versions: &'static [KnownVersion],
    /// 調べ終えた実行ファイル（[`inspect_binary`]）。版は、その中身のハッシュで決める。
    pub binary: Option<VerifiedBinary>,
    /// Codex が従う設定の置き場所。`CODEX_HOME` と `HOME` はここで決める。
    pub dirs: Option<InputDirs>,
    /// `CODEX_HOME` と `HOME` のほかに渡す環境変数（`PATH` など）。親の環境は引き継がない。
    pub env: Vec<(String, String)>,
    /// 許可リストの版で確かめた能力。[`REQUIRED_CAPABILITIES`] を全て含まなければ起動しない。
    pub verified_capabilities: Vec<String>,
    /// 版の行（[`KnownVersion::approvals`]）が決めるものと同じでなければ、起動しない。
    pub approval_policy: ApprovalPolicy,
    /// 確認を使わない版では渡さない。
    pub sandbox: SandboxMode,
    /// 管理者が承認した workspace-write のプロファイル。なければ read-only だけ。
    pub workspace_write_approved: bool,
    /// 承認のレビュー先が利用者（自動 review への差し替えを認めない）。
    pub review_by_user: bool,
    /// ホストの隔離の確認。**既定は `None`（未確認）で、起動しない**。
    pub host_isolation: Option<std::sync::Arc<dyn HostIsolationCheck>>,
    pub profile_revision: u64,
}

impl Default for CodexProfile {
    /// 既定：on-request・read-only・レビュー先は利用者。許可リストと能力は空（起動不可）。
    fn default() -> Self {
        Self {
            known_versions: KNOWN_VERSIONS,
            binary: None,
            dirs: None,
            env: Vec::new(),
            verified_capabilities: Vec::new(),
            approval_policy: ApprovalPolicy::OnRequest,
            sandbox: SandboxMode::ReadOnly,
            workspace_write_approved: false,
            review_by_user: true,
            host_isolation: None,
            profile_revision: 0,
        }
    }
}

impl CodexProfile {
    /// 実行ファイルの版の行。
    fn known(&self) -> Option<&'static KnownVersion> {
        let sha256 = &self.binary.as_ref()?.sha256;
        self.known_versions.iter().find(|row| row.sha256 == sha256)
    }

    /// 子に渡す環境の全部。
    fn child_env(&self, dirs: &InputDirs) -> Option<Vec<(String, String)>> {
        let mut env = Vec::new();
        for (key, dir) in [("CODEX_HOME", &dirs.codex_home), ("HOME", &dirs.home)] {
            // 検査したフォルダと違う所を読ませない。
            // 相対パスは、検査する側と、企画の作業フォルダで動く子とで、別の場所になる。
            if !dir.is_absolute() || self.env.iter().any(|(set, _)| set == key) {
                return None;
            }
            env.push((key.to_string(), dir.to_str()?.to_string()));
        }
        env.extend(self.env.iter().cloned());
        Some(env)
    }
}

/// 試験用の故障の注入。本番の設定では使わない。
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CodexFaults {
    /// 照合後・消費前の変換・構築失敗を起こす（人回答側・期限側の両方）。
    pub adapter_failure: bool,
    /// 起動の入力をもう一度見る（[`Executor::launch_recheck`]）前に呼ぶ。
    pub before_recheck: Option<fn()>,
}

/// Codex app-server の実行役。
#[derive(Debug, Clone, Default)]
pub struct CodexAppServerExecutor {
    profile: CodexProfile,
    resume: Option<ResumeBinding>,
    faults: CodexFaults,
}

impl CodexAppServerExecutor {
    pub const NAME: &'static str = "codex_app_server";

    pub fn new(profile: CodexProfile) -> Self {
        Self {
            profile,
            resume: None,
            faults: CodexFaults::default(),
        }
    }

    /// 再開の束縛（保存済み）。
    pub fn with_resume(mut self, resume: ResumeBinding) -> Self {
        self.resume = Some(resume);
        self
    }

    #[doc(hidden)]
    pub fn with_faults(mut self, faults: CodexFaults) -> Self {
        self.faults = faults;
        self
    }

    /// 起動の前の検査のうち、`config.toml` の中身の比べを除いた全部。
    fn admit(
        &self,
        request: &LaunchPreparationRequest<'_>,
    ) -> Result<PreparedLaunch, LaunchPreparationError> {
        use LaunchPreparationError as E;
        let spec = request.spec;
        // 別の端末（SSH）では動かさない。作業フォルダは絶対パス。
        if spec.remote.is_some() || !spec.run_dir().is_absolute() {
            return Err(E::InvalidLaunchSpec);
        }
        let generation = spec.generation.as_deref();
        if generation.and_then(LaunchGeneration::parse).is_none() {
            return Err(E::InvalidLaunchSpec);
        }
        // 子孫まで終わったと確かめられない所では、作業フォルダを放せない。
        if request.supervision != Supervision::ExecutionUnit {
            return Err(E::SupervisionUnavailable);
        }
        let (Some(binary), Some(known)) = (&self.profile.binary, self.profile.known()) else {
            return Err(E::BinaryUnverified);
        };
        if parse_version(known.version).is_none_or(|version| version < MIN_CODEX_VERSION) {
            return Err(E::UnsupportedVersion);
        }
        // 版の行が決めた方針のほかは使わない（on-failure・untrusted は、どの行も使わない）。
        if self.profile.approval_policy != known.approval_policy() {
            return Err(E::ApprovalPolicyRejected);
        }
        match self.profile.sandbox {
            SandboxMode::ReadOnly => {}
            SandboxMode::WorkspaceWrite if self.profile.workspace_write_approved => {}
            SandboxMode::WorkspaceWrite | SandboxMode::DangerFullAccess => {
                return Err(E::SandboxRejected);
            }
        }
        if !self.profile.review_by_user {
            return Err(E::ReviewTargetMissing);
        }
        // 隔離を独立に確認できないホストでは起動しない。
        if !self
            .profile
            .host_isolation
            .as_ref()
            .is_some_and(|check| check.verified(spec.run_dir()))
        {
            return Err(E::HostIsolationUnverified);
        }
        if !REQUIRED_CAPABILITIES
            .iter()
            .all(|cap| self.profile.verified_capabilities.iter().any(|c| c == cap))
        {
            return Err(E::CapabilityUnavailable);
        }
        let dirs = self.profile.dirs.as_ref();
        let dirs = dirs.ok_or(E::ApprovalPolicyRejected)?;
        let env = self.profile.child_env(dirs).ok_or(E::InvalidLaunchSpec)?;
        spec.run_dir().to_str().ok_or(E::InvalidLaunchSpec)?;
        let inputs = request.inputs.as_ref();
        let inputs = inputs.ok_or(E::ApprovalPolicyRejected)?;
        if !inputs.refusals.is_empty() {
            eprintln!(
                "deck-agent: Codex の起動の入力を断った: {:?}",
                inputs.refusals
            );
            return Err(E::ApprovalPolicyRejected);
        }
        if request.kind == LaunchKind::Resume {
            let ok = match (&request.resume, &self.resume) {
                (Some(asked), Some(bound)) => {
                    asked == bound
                        && asked.cwd == spec.run_dir()
                        && asked.profile_revision == self.profile.profile_revision
                        && matches!(spec.start, StartFrom::Resume(_))
                }
                _ => false,
            };
            if !ok {
                return Err(E::ResumeBindingMismatch);
            }
        }
        Ok(PreparedLaunch {
            program: Some(binary.path.clone()),
            version: Some(known.version.to_string()),
            cwd: spec.run_dir().to_path_buf(),
            // 承認方針と sandbox は argv でなく thread 要求で明示する（応答で照合する）。
            argv: vec!["app-server".to_string()],
            env,
            approval_policy: Some(self.profile.approval_policy),
            sandbox: known.profile().is_none().then_some(self.profile.sandbox),
            required_capabilities: REQUIRED_CAPABILITIES.map(String::from).to_vec(),
            inputs: Some(inputs.clone()),
        })
    }
}

/// `codex-cli 0.177.4` のような出力から、版の部分（最後の語）を取り出す。
fn version_token(text: &str) -> Option<String> {
    let token = text.split_whitespace().last()?;
    parse_version(token).map(|_| token.to_string())
}

fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.trim_start_matches('v').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((major, minor, patch))
}

fn policy_str(policy: ApprovalPolicy) -> &'static str {
    match policy {
        ApprovalPolicy::Untrusted => "untrusted",
        ApprovalPolicy::OnRequest => "on-request",
        ApprovalPolicy::OnFailure => "on-failure",
        ApprovalPolicy::Never => "never",
    }
}

fn sandbox_str(sandbox: SandboxMode) -> &'static str {
    match sandbox {
        SandboxMode::ReadOnly => "read-only",
        SandboxMode::WorkspaceWrite => "workspace-write",
        SandboxMode::DangerFullAccess => "danger-full-access",
    }
}

/// 応答（`SandboxPolicy`、型付きオブジェクト）の `type` 値。要求側の文字列（`SandboxMode`）とは形が違う。
fn sandbox_policy_type(sandbox: SandboxMode) -> &'static str {
    match sandbox {
        SandboxMode::ReadOnly => "readOnly",
        SandboxMode::WorkspaceWrite => "workspaceWrite",
        SandboxMode::DangerFullAccess => "dangerFullAccess",
    }
}

/// 応答の `SandboxPolicy`（型付きオブジェクト）の実効値が、要求した方針と同じか。種別だけでなく、
/// `networkAccess`（偽）と `writableRoots`（作業ディレクトリの内側だけ）を検査する。必須の欄の欠落・型違いは拒否する。
fn sandbox_effective_ok(policy: &Value, mode: SandboxMode, cwd: &Path) -> bool {
    let Some(object) = policy.as_object() else {
        return false;
    };
    if object.get("type").and_then(Value::as_str) != Some(sandbox_policy_type(mode)) {
        return false;
    }
    if object.get("networkAccess").and_then(Value::as_bool) != Some(false) {
        return false; // 有効・欠落・非真偽値のいずれも不可。
    }
    match mode {
        SandboxMode::ReadOnly => true,
        SandboxMode::WorkspaceWrite => {
            // 一時領域（`/tmp` と `$TMPDIR`）は作業ディレクトリの外。書込み可の領域に含めないため、
            // 2欄とも必須で、除外（真）だけを通す。欠落・型違い・偽（一時領域を書込み可）は拒否する。
            let temp_excluded = ["excludeSlashTmp", "excludeTmpdirEnvVar"]
                .iter()
                .all(|key| object.get(*key).and_then(Value::as_bool) == Some(true));
            temp_excluded
                && object
                    .get("writableRoots")
                    .and_then(Value::as_array)
                    .is_some_and(|roots| {
                        roots.iter().all(|root| {
                            root.as_str()
                                .is_some_and(|r| Path::new(r).is_absolute() && inside(cwd, r))
                        })
                    })
        }
        SandboxMode::DangerFullAccess => false,
    }
}

/// 権限の型で起こした thread の応答に、型より広い sandbox が出ているか。出ていないのはよい。知らない種類も、広いとみなす。
/// `:workspace` の本物の応答は未確認なので、`/tmp` 系の除外か `writableRoots` がない `workspaceWrite` も広いとみなす。
fn sandbox_contradicts(policy: &Value, cwd: &Path) -> bool {
    let kinds = [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite];
    !policy.is_null()
        && !kinds
            .into_iter()
            .any(|mode| sandbox_effective_ok(policy, mode, cwd))
}

/// `text` の中の `from`（とその下）の道のりを、`to` に読み替える。名前が続くもの（`from-other`）は替えない。
fn read_as(text: &str, from: &Path, to: &Path) -> String {
    let (Some(from), Some(to)) = (from.to_str(), to.to_str()) else {
        return text.into();
    };
    if from == to || from.is_empty() {
        return text.into();
    }
    let named = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(from) {
        let after = &rest[at + from.len()..];
        let other = after.chars().next().is_some_and(named);
        out += &rest[..at];
        out += if other { from } else { to };
        rest = after;
    }
    out + rest
}

/// 応答の実効 cwd（`thread/start`・`thread/resume` 応答の `cwd`）が、要求した作業ディレクトリと同じか。
/// 欠落・非文字列・相対パス・不一致は拒否する。
fn effective_cwd_ok(response_cwd: Option<&Value>, cwd: &Path) -> bool {
    response_cwd
        .and_then(Value::as_str)
        .is_some_and(|actual| Path::new(actual).is_absolute() && Path::new(actual) == cwd)
}

/// 承認要求の送り先。人（user）に固定する。自動レビュー（auto_review 等）は使わない。
const APPROVALS_REVIEWER: &str = "user";

impl Executor for CodexAppServerExecutor {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn default_program(&self) -> &'static str {
        "codex"
    }

    // `version_args` は既定の `None`：版は中身のハッシュで決め、検査していない実行ファイルを `--version` で動かさない。

    /// 検査を通った内容（[`PreparedLaunch`]）からしか起こさない。`spec` から組み立てる道は、どれもここで断る。
    fn args(&self, _spec: &LaunchSpec) -> Result<Vec<String>, AgentError> {
        Err(AgentError::Spawn(
            "Codex は、検査を通った内容からだけ起こす".into(),
        ))
    }

    fn launch_env(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    // `trace_env` は既定の `None`：版と対応を確認するまで、新しいトレース環境を渡さない。

    fn route(&self) -> ExecutorRoute {
        ExecutorRoute::CodexAppServer
    }

    fn supervise_descendants(&self) -> bool {
        true
    }

    fn session(
        &self,
        spec: &LaunchSpec,
        id: SessionId,
        host: HostId,
        pid: u32,
    ) -> Box<dyn ExecutorSession> {
        Box::new(CodexSession::new(
            spec,
            id,
            host,
            pid,
            &self.profile,
            self.resume.as_ref().map(|r| r.thread_id.clone()),
            self.faults,
        ))
    }

    fn inspect_launch(&self, spec: &LaunchSpec) -> Option<LaunchInputs> {
        let (known, dirs) = (self.profile.known()?, self.profile.dirs.as_ref()?);
        Some(inspect_launch_inputs(known, dirs, spec.run_dir()))
    }

    fn launch_recheck(
        &self,
        spec: &LaunchSpec,
        prepared: &PreparedLaunch,
    ) -> Option<LaunchRecheck> {
        let (known, dirs) = (self.profile.known(), self.profile.dirs.clone());
        let (binary, before) = (self.profile.binary.clone(), prepared.inputs.clone());
        let (cwd, hook) = (spec.run_dir().to_path_buf(), self.faults.before_recheck);
        Some(Box::new(move || {
            if let Some(hook) = hook {
                hook();
            }
            if !binary.is_some_and(|binary| binary.is_unchanged()) {
                return Err(LaunchPreparationError::BinaryUnverified);
            }
            let (Some(known), Some(dirs), Some(before)) = (known, dirs, before) else {
                return Err(LaunchPreparationError::ApprovalPolicyRejected);
            };
            // 前の結果に断る理由はないので、増えた理由もここに出る。
            let changed = inspect_launch_inputs(known, &dirs, &cwd).changed_from(&before);
            if !changed.is_empty() {
                eprintln!("deck-agent: Codex の起動の入力が、検査の後に変わった: {changed:?}");
                return Err(LaunchPreparationError::ApprovalPolicyRejected);
            }
            Ok(())
        }))
    }

    fn prepare_launch(
        &self,
        request: &LaunchPreparationRequest<'_>,
    ) -> Result<PreparedLaunch, LaunchPreparationError> {
        let prepared = self.admit(request)?;
        let from = self.profile.known().zip(self.profile.dirs.as_ref());
        let config = from
            .zip(prepared.cwd.to_str())
            .and_then(|((known, dirs), cwd)| render_config(known, dirs, &[cwd]));
        let inputs = prepared.inputs.as_ref();
        if !config.is_some_and(|config| inputs.is_some_and(|inputs| inputs.has_config(&config))) {
            eprintln!("deck-agent: Codex の config.toml が、この起動のものでない");
            return Err(LaunchPreparationError::ApprovalPolicyRejected);
        }
        Ok(prepared)
    }
}

// ---- セッション -------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    AwaitInitialize,
    AwaitAuth,
    /// 効いている設定の読み返し。`thread/start` の前と、その応答の後の2回。
    AwaitSettings,
    AwaitThread,
    /// 起動の入力の、最後の検査（[`ExecutorSession::admit`]）。
    AwaitInputs,
    Ready,
    Rejected,
}

/// Deck が出した RPC（server 発の要求とは別の ID 空間）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Initialize,
    Auth,
    Settings(SettingsRead),
    Thread,
    TurnStart,
    Interrupt,
    /// 残ったコマンドを止める・確かめる（[`leftover`]）。
    Clean,
    Terminals,
}

/// 応答を待っている `turn/start`。いつも1つまで（応答が来るまで、次の発言を始めない）。
#[derive(Debug, Default)]
struct Attempt {
    /// 呼ぶ側が決めた試行の ID。合図に付けて返す。`None` は、合図を待つ者がいない（最初の発言）。
    id: Option<String>,
    /// 応答の期限の見張りが見る番号。
    serial: u64,
    /// まだ会話に出していない発言。受け付けられたと分かった時に出す。
    message: Option<(TurnId, String)>,
    /// 開始より先に、前のターンのものではない item か要求が届いた。
    active: bool,
    /// 応答より先に始まったターン。この発言のターンとみなす。
    started: Option<String>,
    /// 応答を待つ間に終わったターンと、その終わり方。
    ended: Vec<(String, TurnEnd)>,
    /// 応答を待つ間に開始を見たターン（`threadId` のない通知も含む）。どれがこの発言のものかは、応答の ID で分かる。
    seen: Vec<String>,
    /// 応答を待つ間に届いた、承認の要求のターン。
    asked: Vec<String>,
}

impl Attempt {
    /// この発言のターンは、もう終わっている（応答だけが残っている）。
    fn over(&self) -> bool {
        let ended = |started| self.ended.iter().any(|(turn, _)| turn == started);
        self.started.as_ref().is_some_and(ended)
    }

    /// 応答を待つ間に、この発言のものかもしれない動きを見た。
    fn moved(&self) -> bool {
        self.active || self.started.is_some() || !(self.ended.is_empty() && self.seen.is_empty())
    }
}

/// 「止める途中」の印。対象のターンごとに1つ（#90 設計 v2.9l 2.6）。
#[derive(Debug)]
struct Stop {
    serial: u64,
    what: StopOf,
    /// `turn/interrupt`（コマンドなら `clean`）を出した。
    sent: bool,
    /// 利用者が頼んだ。残ったコマンドを、前のターンのものも含めて全部止める。
    user: bool,
    /// Deck が止めて、もう終わったターン。このターンのコマンドだけを止める。
    turns: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum StopOf {
    /// 応答を待っている `turn/start`。どのターンかは、まだ分からない。
    Attempt,
    Turn(ProviderTurnId),
    /// ターンが終わった後に残ったコマンド。
    Commands,
}

#[derive(Debug)]
struct PendingCard {
    attention: AttentionId,
    /// 最後に知らせた、選べる答え。
    choices: Vec<ApprovalChoice>,
}

#[derive(Debug)]
struct CodexSession {
    session: AgentSession,
    /// Codex を動かすフォルダ（専用の写し）。Codex との照合はこれで行う。
    cwd: PathBuf,
    /// 会話の作業フォルダ。利用者に見せる文では、`cwd` をこれに読み替える。
    shown_cwd: PathBuf,
    /// 動かしている版の行。読み返した設定を比べるのに使う。
    known: Option<&'static KnownVersion>,
    dirs: Option<InputDirs>,
    policy: ApprovalPolicy,
    sandbox: SandboxMode,
    resume_thread: Option<String>,
    stage: Stage,
    /// 読み返しで、まだ応答の来ていない数。
    unread: usize,
    next_call: i64,
    calls: HashMap<i64, Call>,
    thread_id: Option<String>,
    current_turn: Option<ProviderTurnId>,
    /// Deck が送って、まだターンの終わりを確かめていない発言。
    deck_turn: Option<TurnId>,
    starting: Option<Attempt>,
    next_attempt: u64,
    bindings: ApprovalBindings,
    cards: HashMap<String, PendingCard>,
    rpc_to_deck: HashMap<RpcId, String>,
    /// fileChange の item ごとの対象パス（関連 item からパッチと対象を結合する）。
    /// fileChange item の (対象パス, 変更内容の指紋)。パッチ本体と対象を結び付けて承認の指紋に使う。
    file_items: HashMap<String, Vec<FileChange>>,
    /// `turn/completed` で終了を確認できたターン（新しいものが後ろ。上限あり）。
    completed_turns: Vec<String>,
    /// 今のターンで始まった item の ID（`threadId` のない通知を読んでよいかを決める）。
    turn_items: HashSet<String>,
    /// 止めている途中のターン。どれかが残る間は、新しい発言を受けない。
    stops: Vec<Stop>,
    left: Leftover,
    next_stop: u64,
    /// 止めると頼まれた回数。もう止めている相手でも数える。
    stop_count: u64,
    /// 今のターンの `turn/started` を反映した。応答の ID で今のターンにしただけでは立てない。
    turn_started: bool,
    /// 組み立てた承認の返信の送信券。無ければ、出してはいけない（失効したか、許可の範囲外）。
    tickets: HashMap<String, Ticket>,
    /// fileChange の item ごとの差分の版（内容が変わるたびに増える。未登録は 0 = 未反映）。
    patch_versions: HashMap<String, u64>,
    next_deck_request: u64,
    next_seq: u32,
    cli_version: Option<String>,
    emitted: Option<AgentSession>,
    exited: Option<Option<i32>>,
    closing: bool,
    /// 準備の途中で中断された。最初の発言は始めない。
    unwanted: bool,
    /// 終わり方。閉じ始めたときに決めて、変えない。
    failed: bool,
    fatal: bool,
    faults: CodexFaults,
    /// 未知・未対応の server 要求の件数（診断。本文は残さない）。
    unsupported: u32,
    /// 今の thread のものと言えないので読まなかった通知の件数（診断。本文は残さない）。
    foreign: u32,
    /// 確認を使わないのに、確認を求めてきた回数。
    uninvited: u32,
}

/// 確認を使わない Codex が、確認を求めてよい回数。これに達したら、設定が効いていないとみて終わらせる。
const MAX_UNINVITED: u32 = 3;

/// 通知がどの thread のものか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// 今の thread。
    Mine,
    /// `threadId` がない。
    Unnamed,
    /// 別の thread（下請けの会話など）。
    Other,
}

impl CodexSession {
    fn new(
        spec: &LaunchSpec,
        id: SessionId,
        host: HostId,
        pid: u32,
        profile: &CodexProfile,
        resume_thread: Option<String>,
        faults: CodexFaults,
    ) -> Self {
        let parent = match &spec.start {
            StartFrom::Fork(from) => Some(from.clone()),
            _ => None,
        };
        Self {
            session: AgentSession {
                id: id.clone(),
                provider: Provider::Codex,
                role: Some(spec.role),
                ownership: Ownership::Owned(OwnedProcess { pid }),
                state: SessionState::Working,
                observed: None,
                freshness: Freshness::Fresh,
                host,
                cwd: Some(spec.cwd.display().to_string()),
                name: None,
                model: spec.model.clone(),
                effort: spec.effort,
                permission_mode: None,
                cli_version: None,
                parent,
                usage: spec.prior_usage.clone(),
                context_tokens: None,
                last_message_preview: None,
                started_at: None,
                restart_handling: None,
                paused_for_update: None,
                paused_hold: None,
            },
            cwd: spec.run_dir().to_path_buf(),
            shown_cwd: spec.cwd.clone(),
            known: profile.known(),
            dirs: profile.dirs.clone(),
            policy: profile.approval_policy,
            sandbox: profile.sandbox,
            resume_thread,
            stage: Stage::AwaitInitialize,
            unread: 0,
            next_call: 0,
            calls: HashMap::new(),
            thread_id: None,
            current_turn: None,
            deck_turn: None,
            starting: None,
            next_attempt: 0,
            bindings: ApprovalBindings::new(id, LaunchGeneration(0)),
            cards: HashMap::new(),
            rpc_to_deck: HashMap::new(),
            file_items: HashMap::new(),
            completed_turns: Vec::new(),
            turn_items: HashSet::new(),
            stops: Vec::new(),
            left: Leftover::default(),
            next_stop: 0,
            stop_count: 0,
            turn_started: false,
            tickets: HashMap::new(),
            patch_versions: HashMap::new(),
            next_deck_request: 0,
            next_seq: spec.first_seq,
            cli_version: None,
            emitted: None,
            exited: None,
            closing: false,
            unwanted: false,
            failed: false,
            fatal: false,
            faults,
            unsupported: 0,
            foreign: 0,
            uninvited: 0,
        }
    }

    fn call(&mut self, kind: Call, request: Request, params: Value) -> String {
        self.next_call += 1;
        let id = self.next_call;
        self.calls.insert(id, kind);
        json!({ "id": id, "method": request.method(), "params": params }).to_string()
    }

    /// 許可を書いてよい版か。
    fn accept_pass(&self) -> Option<AcceptPass> {
        AcceptPass::of(self.known?)
    }

    fn permission_profile(&self) -> Option<&'static PermissionProfile> {
        self.known?.profile()
    }

    /// thread の応答で、コマンドの権限が決めたとおりか。
    fn permissions_ok(&self, result: &Value) -> bool {
        match self.permission_profile() {
            // sandbox は型付きオブジェクト（{"type":"readOnly",…}）。文字列は固定版の形ではないので拒否する。
            // 種別に加え、実効値（networkAccess・writableRoots・/tmp 系）も検査する。
            None => result
                .get("sandbox")
                .is_some_and(|v| sandbox_effective_ok(v, self.sandbox, &self.cwd)),
            Some(profile) => {
                let mut active = profile.active.iter();
                !profile.active.is_empty()
                    && active.all(|(at, want)| result.pointer(at) == Some(&want.json()))
                    && !sandbox_contradicts(&result["sandbox"], &self.cwd)
            }
        }
    }

    fn refresh(&mut self, now: Timestamp, out: &mut SessionOutput) {
        if self.emitted.as_ref() == Some(&self.session) {
            return;
        }
        self.emitted = Some(self.session.clone());
        let mut session = self.session.clone();
        session.observed = Some(SessionObservation {
            at: now,
            source: ObservationSource::StreamJson,
        });
        out.events.push(DeckEvent::SessionUpdated(session));
    }

    fn message(
        &mut self,
        role: MessageRole,
        text: &str,
        turn: Option<TurnId>,
        uuid: Option<String>,
        at: Timestamp,
    ) -> ConversationMessage {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        ConversationMessage {
            attachments: Vec::new(),
            session: self.session.id.clone(),
            seq,
            role,
            blocks: vec![ContentBlock::Text(TextBlock { text: text.into() })],
            at,
            turn_id: turn,
            uuid,
            parent_uuid: None,
            parent_tool_use_id: None,
        }
    }

    /// 契約に合わない／必須フレームが壊れた。ターンを始めず、保留を失効させ、世代は回収に回す。
    fn reject(&mut self, now: Timestamp, out: &mut SessionOutput) {
        self.stage = Stage::Rejected;
        self.fatal = true;
        self.end(None, now, out);
    }

    /// `turn/start` の応答が契約に合わない。会話に出していない発言は、ターンの終わりも出さない（[`Self::end`]）。
    fn reject_attempt(&mut self, attempt: Attempt, now: Timestamp, out: &mut SessionOutput) {
        self.starting = Some(attempt);
        self.reject(now, out);
    }

    /// ターンと判断待ちを閉じて、「終わる途中」にする。このあとは何も読まず、状態も変えない。終わりは、消えたと
    /// 証明されてから [`ExecutorSession::reclaimed`] で出す。
    fn end(&mut self, code: Option<i32>, now: Timestamp, out: &mut SessionOutput) {
        if self.exited.is_some() {
            return;
        }
        self.exited = Some(code);
        // app-server は自分では終わらない。Deck が終わらせたとき以外の EOF・終了は、終了コードによらず失敗
        // （送信済みの処理の結果は未確認）。
        self.failed = !self.closing || self.fatal;
        self.stops.clear();
        self.forget_commands();
        // 終わっていないターンは、結果を未確認として閉じる。保留の承認は全て失効させる。
        // まだ会話に出していない発言は、届いたか分からない。ターンの終わりも出さない。
        let untold = self.starting.take().is_some_and(|a| a.message.is_some());
        if let Some(turn) = self.deck_turn.take().filter(|_| !untold) {
            out.events.push(finished(
                &self.session.id,
                Some(turn),
                self.failed,
                "process_exited",
                0,
            ));
        }
        self.fail_pending(now, out);
        self.current_turn = None;
        self.session.state = SessionState::Interrupted;
        self.refresh(now, out);
    }

    /// 保留中の承認を全て失効させる（`WaitingPermission` を残さない）。印は世代の間は残す。
    fn fail_pending(&mut self, now: Timestamp, out: &mut SessionOutput) {
        for request_id in self.bindings.fail_all_pending() {
            self.dismiss_card(&request_id, now, out);
        }
    }

    fn settle_state(&mut self) {
        if self.exited.is_some() {
            return;
        }
        self.session.state = if self.bindings.pending_len() > 0 {
            SessionState::WaitingPermission
        } else if self.turn_open()
            || self.recovery_open()
            || (self.stage != Stage::Ready && !self.closing)
        {
            // 準備の途中も、まだ手は空いていない。
            SessionState::Working
        } else if self.closing {
            // 終わるのを待っているだけで、手が空いたのではない。
            SessionState::Interrupted
        } else {
            SessionState::Idle
        };
    }

    /// ターンが動いているか、`turn/start` の応答を待っている。
    fn turn_open(&self) -> bool {
        self.current_turn.is_some() || self.deck_turn.is_some() || self.starting.is_some()
    }

    fn read_settings(&mut self, out: &mut SessionOutput) {
        self.stage = Stage::AwaitSettings;
        self.unread = SettingsRead::ALL.len();
        let cwd = self.cwd.display().to_string();
        for read in SettingsRead::ALL {
            let (request, params) = read.request(&cwd);
            let frame = self.call(Call::Settings(read), request, params);
            out.replies.push(frame);
        }
    }

    fn start_thread(&mut self, out: &mut SessionOutput) {
        self.stage = Stage::AwaitThread;
        let mut params = json!({
            "cwd": self.cwd.display().to_string(),
            "approvalPolicy": policy_str(self.policy),
            "approvalsReviewer": APPROVALS_REVIEWER,
        });
        // 権限の型と sandbox は、いっしょに使えない。型は `config.toml` で選んである。
        if self.permission_profile().is_none() {
            params["sandbox"] = json!(sandbox_str(self.sandbox));
        }
        let request = match &self.resume_thread {
            Some(thread) => {
                params["threadId"] = json!(thread);
                Request::ThreadResume
            }
            None => Request::ThreadStart,
        };
        let frame = self.call(Call::Thread, request, params);
        out.replies.push(frame);
    }

    /// 発言 `turn` でターンを始める。始められなければ、何も変えずに断る。列は持たない（順番は呼ぶ側が持つ）。
    fn begin(
        &mut self,
        turn: TurnId,
        text: &str,
        id: Option<String>,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        if let Some(code) = self.exited {
            return Err(AgentError::Exited { code });
        }
        // Ready の前は送らない（初回プロンプトも）。
        let thread = self
            .thread_id
            .clone()
            .filter(|_| self.stage == Stage::Ready);
        let Some(thread) = thread else {
            return Err(AgentError::Protocol("Codex の準備ができていない".into()));
        };
        if self.busy() || self.closing {
            return Err(AgentError::Protocol("Codex の手が空いていない".into()));
        }
        let mut out = SessionOutput::default();
        self.next_attempt += 1;
        self.deck_turn = Some(turn.clone());
        self.starting = Some(Attempt {
            id,
            serial: self.next_attempt,
            message: Some((turn, text.to_string())),
            ..Attempt::default()
        });
        out.turn_asked = Some(self.next_attempt);
        self.turn_items.clear();
        let frame = self.call(
            Call::TurnStart,
            Request::TurnStart,
            json!({ "threadId": thread, "input": [{ "type": "text", "text": text }] }),
        );
        out.replies.push(frame);
        self.settle_state();
        self.refresh(now, &mut out);
        Ok(out)
    }

    /// 受け付けられた発言を、会話に出す。
    fn tell_message(
        &mut self,
        message: Option<(TurnId, String)>,
        now: Timestamp,
        out: &mut SessionOutput,
    ) {
        let Some((turn, text)) = message else {
            return;
        };
        let uuid = Some(turn.0.clone());
        let message = self.message(MessageRole::User, &text, Some(turn), uuid, now);
        out.events.push(DeckEvent::MessageAppended(message));
        self.session.last_message_preview = Some(text.chars().take(120).collect());
    }

    fn response(&mut self, id: i64, frame: &Value, now: Timestamp, out: &mut SessionOutput) {
        let Some(call) = self.calls.remove(&id) else {
            return; // 知らない応答は無視する（成功や承認には解釈しない）。
        };
        let result = frame.get("result");
        let failed = frame.get("error").is_some() || result.is_none();
        match call {
            Call::Initialize => {
                let agent = result
                    .and_then(|r| r.get("userAgent"))
                    .and_then(Value::as_str);
                let Some(agent) = agent.filter(|_| !failed) else {
                    return self.reject(now, out);
                };
                // 実行ファイルの版と、initialize の識別情報の版が食い違うか、版が読めなければ拒否する。
                let seen = agent
                    .split(|c: char| c == '/' || c.is_whitespace())
                    .find_map(|part| parse_version(part).map(|_| part.to_string()));
                if self.cli_version.is_some() && self.cli_version != seen {
                    return self.reject(now, out);
                }
                self.stage = Stage::AwaitAuth;
                out.replies
                    .push(json!({ "method": "initialized" }).to_string());
                let frame = self.call(
                    Call::Auth,
                    Request::AccountRead,
                    json!({ "refreshToken": false }),
                );
                out.replies.push(frame);
            }
            Call::Auth => {
                let account = result.and_then(|r| r.get("account"));
                if failed || !account.is_some_and(Value::is_object) {
                    return self.reject(now, out); // 認証を確認できなければ、初回発話を送らない。
                }
                // MCP のサーバーは thread の開始で起こされるので、その前に読む。
                self.read_settings(out);
            }
            Call::Settings(read) => {
                let cwd = self.cwd.display().to_string();
                let refusal = match (self.known, result.filter(|_| !failed)) {
                    (Some(known), Some(result)) => {
                        read.refusal(known, self.dirs.as_ref(), &cwd, result)
                    }
                    _ => Some("読み返せない".into()),
                };
                if let Some(key) = refusal {
                    eprintln!("deck-agent: Codex で効いている設定を断った: {read:?} {key}");
                    return self.reject(now, out);
                }
                self.unread = self.unread.saturating_sub(1);
                if self.unread > 0 {
                    return;
                }
                if self.thread_id.is_none() {
                    return self.start_thread(out);
                }
                // 起こした後に入力が変わっていないかを見るまで、まだ使わない（[`ExecutorSession::admit`]）。
                self.stage = Stage::AwaitInputs;
            }
            Call::Thread => {
                let result = result.filter(|_| !failed);
                let thread = result
                    .and_then(|r| r.get("thread"))
                    .and_then(|t| t.get("id"))
                    .and_then(Value::as_str);
                // 有効な方針と権限を応答で照合する。欠落や不一致は拒否（ターン開始で上書きしない）。
                let policy = result
                    .and_then(|r| r.get("approvalPolicy"))
                    .and_then(Value::as_str);
                let permitted = result.is_some_and(|r| self.permissions_ok(r));
                // 承認の送り先は人。欠落・不一致（自動レビュー等）は作業開始前に拒否する。
                let reviewer = result
                    .and_then(|r| r.get("approvalsReviewer"))
                    .and_then(Value::as_str);
                // 実効 cwd も照合する（起動・再開とも。要求した作業ディレクトリ以外では動かさない）。
                let cwd_ok = effective_cwd_ok(result.and_then(|r| r.get("cwd")), &self.cwd);
                let resumed_ok = self
                    .resume_thread
                    .as_deref()
                    .is_none_or(|asked| Some(asked) == thread);
                match (thread, policy, reviewer) {
                    (Some(thread), Some(p), Some(r))
                        if p == policy_str(self.policy)
                            && permitted
                            && r == APPROVALS_REVIEWER
                            && cwd_ok
                            && resumed_ok =>
                    {
                        self.thread_id = Some(thread.to_string());
                        // thread の開始で、企画が信頼済みに書き換えられていないかも見る。
                        self.read_settings(out);
                    }
                    _ => self.reject(now, out),
                }
            }
            Call::TurnStart => {
                let attempt = self.starting.take().unwrap_or_default();
                // 断られたと言えるのは、相手がエラーを返したときだけ。ほかの壊れた応答は、下で契約違反にする。
                if frame.get("error").is_some_and(Value::is_object) {
                    // 動いたかもしれない発言を「断られた」とは言えない。どのターンの終わりを待てばよいかも分からない。
                    if attempt.moved() || self.current_turn.is_some() {
                        return self.reject_attempt(attempt, now, out);
                    }
                    self.finish_stop(&StopOf::Attempt, None);
                    self.clean_up(now, out);
                    self.deck_turn = None;
                    if let Some(attempt) = attempt.id {
                        out.signals.push(ExecutorSignal::TurnRejected {
                            session: self.session.id.clone(),
                            generation: self.bindings.generation(),
                            attempt,
                            reason: error_line(frame.get("error")),
                        });
                    }
                    self.settle_state();
                    self.refresh(now, out);
                    return;
                }
                match result
                    .and_then(|r| r.pointer("/turn/id"))
                    .and_then(Value::as_str)
                {
                    Some(turn) => self.turn_accepted(turn, attempt, now, out),
                    // どのターンが始まったか分からないので、終わりも確かめられない。
                    None => self.reject_attempt(attempt, now, out),
                }
            }
            Call::Interrupt => {}
            Call::Clean => self.cleaned(!failed, now, out),
            Call::Terminals => self.listed(result.filter(|_| !failed), now, out),
        }
    }

    fn notification(
        &mut self,
        method: &str,
        params: &Value,
        now: Timestamp,
        out: &mut SessionOutput,
    ) {
        let origin = self.origin(params);
        if method.starts_with("item/") {
            self.note_activity(origin, params, now, out);
        }
        match method {
            "turn/started" => {
                let turn = params.pointer("/turn/id").and_then(Value::as_str);
                // 別の thread の開始で今のターンを替えると、「止める」が違うターンに向き、元のターンが終わっても
                // 作業中のまま残る。終わったターンの開始が遅れて届いても、生き返らせない。`threadId` のない開始は、
                // `turn/start` の応答で分かるのを待つ。
                if let (Origin::Unnamed, Some(turn)) = (origin, turn) {
                    if let Some(attempt) = &mut self.starting {
                        attempt.seen.push(turn.to_string());
                    } else if self.current_turn.as_ref().is_some_and(|now| now.0 == turn) {
                        self.turn_started = true;
                        self.send_stops(out);
                        return;
                    }
                }
                let Some(turn) = turn.filter(|_| origin == Origin::Mine) else {
                    self.foreign = self.foreign.saturating_add(1);
                    return;
                };
                if self.stage != Stage::Ready {
                    // まだ何も頼んでいない。
                    return self.reject(now, out);
                }
                if self.completed_turns.iter().any(|done| done == turn) {
                    return;
                }
                let mut message = None;
                let first = self.starting.as_mut().is_some_and(|attempt| {
                    // ほかのターンも見ていれば、どちらがこの発言のものかは、応答まで決めない。
                    let first = attempt.started.is_none()
                        && attempt.ended.is_empty()
                        && attempt.seen.iter().all(|seen| seen == turn);
                    if first {
                        attempt.started = Some(turn.to_string());
                        message = attempt.message.take();
                    }
                    attempt.seen.push(turn.to_string());
                    first
                });
                self.tell_message(message, now, out);
                self.begin_turn(turn);
                self.turn_started = true;
                if first {
                    self.name_stop(turn);
                }
                self.send_stops(out);
                self.settle_state();
                self.refresh(now, out);
            }
            "turn/completed" => {
                // 別の thread の終わりは、この thread の証拠にならない。形が知らないものでも、今のターンは止めない。
                if origin == Origin::Other {
                    self.foreign = self.foreign.saturating_add(1);
                    return;
                }
                // 終了の証拠は、thread ID・ターン ID・終端 status が全部そろった通知だけ。欠けた通知や、
                // 終わっていない status（`inProgress` や未知の値）を終了と読むと、元のターンの終端証拠なしに
                // 送信の制限が外れるので、偽陽性の終了通知は契約違反として拒否する（以後、発話を始めない）。
                let completed = params.pointer("/turn/id").and_then(Value::as_str);
                let status = params.pointer("/turn/status").and_then(Value::as_str);
                let terminal =
                    status.filter(|s| matches!(*s, "completed" | "interrupted" | "failed"));
                let (Origin::Mine, Some(completed), Some(status)) = (origin, completed, terminal)
                else {
                    return self.reject(now, out);
                };
                let end = TurnEnd::new(status, params.pointer("/turn/error"));
                if !self.completed_turns.iter().any(|done| done == completed) {
                    self.completed_turns.push(completed.to_string());
                    if self.completed_turns.len() > 64 {
                        self.completed_turns.remove(0);
                    }
                    let over = StopOf::Turn(ProviderTurnId(completed.to_string()));
                    self.finish_stop(&over, Some(completed));
                    self.clean_up(now, out);
                    // どの発言のターンかは、応答の ID で分かる。
                    if let Some(attempt) = &mut self.starting {
                        attempt.ended.push((completed.to_string(), end.clone()));
                    }
                }
                // 今のターン以外（古い・別のターン）の完了では、今のターンの状態を動かさない。
                let matches_current = self
                    .current_turn
                    .as_ref()
                    .is_some_and(|current| completed == current.0);
                if !matches_current {
                    // 回収中の元のターンの終端が、別のターンの終了のあとに届いた場合：ここで初めて手が空く。
                    self.settle_state();
                    self.refresh(now, out);
                    return;
                }
                self.current_turn = None;
                if self.starting.as_ref().is_some_and(|a| a.message.is_some()) {
                    // この発言のターンかは、応答で分かる。終わりは、発言を会話に出した後で出す。
                    self.fail_pending(now, out);
                    self.settle_state();
                    self.refresh(now, out);
                    return;
                }
                self.end_turn(&end, now, out);
            }
            "item/started" => {
                let item = &params["item"];
                if !self.reads_item(origin, item.get("id")) {
                    return;
                }
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    self.turn_items.insert(id.to_string());
                }
                if item.get("type").and_then(Value::as_str) == Some("fileChange")
                    && let Some(id) = item.get("id").and_then(Value::as_str)
                {
                    self.update_file_item(id, item.get("changes"), now, out);
                }
                if item.get("type").and_then(Value::as_str) == Some("commandExecution")
                    && let Some(id) = item.get("id").and_then(Value::as_str)
                {
                    self.command_started(id, params);
                }
            }
            // パッチの更新：旧承認を失効し、最新のパッチで出し直す。別スレッドの通知は読まない。
            "item/fileChange/patchUpdated" => {
                if self.reads_item(origin, params.get("itemId"))
                    && let Some(id) = params.get("itemId").and_then(Value::as_str)
                {
                    self.update_file_item(id, params.get("changes"), now, out);
                }
            }
            "item/completed" => {
                let item = &params["item"];
                // ターンの後に終わることもあるので、今のターンの item かは見ない。
                if origin != Origin::Other && self.command_ended(item.get("id")) {
                    return self.clean_up(now, out);
                }
                if !self.reads_item(origin, item.get("id")) {
                    return;
                }
                if item.get("type").and_then(Value::as_str) == Some("fileChange")
                    && let Some(id) = item.get("id").and_then(Value::as_str)
                    && item.get("changes").is_some()
                {
                    self.update_file_item(id, item.get("changes"), now, out);
                }
                if item.get("type").and_then(Value::as_str) == Some("agentMessage")
                    && let Some(text) = item.get("text").and_then(Value::as_str)
                {
                    let turn = self.deck_turn.clone();
                    let uuid = item.get("id").and_then(Value::as_str).map(String::from);
                    let message = self.message(MessageRole::Assistant, text, turn, uuid, now);
                    self.session.last_message_preview = Some(text.chars().take(120).collect());
                    out.events.push(DeckEvent::MessageAppended(message));
                    self.refresh(now, out);
                }
            }
            "serverRequest/resolved" => self.request_resolved(origin, params, now, out),
            // 表示の delta・reasoning・usage・未知の通知：確定 item が正本。未知の任意通知は成功や承認に解釈しない。
            _ => {}
        }
    }

    /// 応答を待つ間に届いた item と要求が、待っている発言のものかもしれなければ、残す。もう終わったターンのもの（裏で
    /// 動き続けたコマンドの終わりなど）は除く。返事より後に並ばないよう、発言は先に会話に出す。
    fn note_activity(
        &mut self,
        origin: Origin,
        params: &Value,
        now: Timestamp,
        out: &mut SessionOutput,
    ) {
        let turn = params.get("turnId").and_then(Value::as_str);
        // 終わったターンの記録は古いものから捨てるので、長く動くコマンドは、動いているものの記録でも見る。
        let old = self.command_runs(params.pointer("/item/id").or(params.get("itemId")))
            || turn.is_some_and(|turn| self.completed_turns.iter().any(|done| done == turn));
        let Some(attempt) = self.starting.as_mut().filter(|_| !old) else {
            return;
        };
        if origin == Origin::Other {
            return;
        }
        attempt.active = true;
        // どのターンがこの発言のものか決まらない間は、応答まで出さない。
        let sure =
            attempt.ended.is_empty() && attempt.seen.iter().all(|seen| Some(seen.as_str()) == turn);
        if origin == Origin::Mine && sure {
            let message = attempt.message.take();
            self.tell_message(message, now, out);
        }
    }

    fn origin(&self, params: &Value) -> Origin {
        match params.get("threadId").filter(|thread| !thread.is_null()) {
            None => Origin::Unnamed,
            Some(thread) if thread.as_str() == self.thread_id.as_deref() => Origin::Mine,
            Some(_) => Origin::Other,
        }
    }

    /// item の通知を読むか。`threadId` がないものは、今のターンで始まった item だけを読む。読まないものは数える。
    fn reads_item(&mut self, origin: Origin, id: Option<&Value>) -> bool {
        let read = match origin {
            Origin::Mine => true,
            Origin::Unnamed => id
                .and_then(Value::as_str)
                .is_some_and(|id| self.turn_items.contains(id)),
            Origin::Other => false,
        };
        if !read {
            self.foreign = self.foreign.saturating_add(1);
        }
        read
    }

    /// 今のターンにする。何も動いていない所から始まるときは、先に届いた item をこのターンのものとして残す。
    fn begin_turn(&mut self, turn: &str) {
        if self.current_turn.as_ref().is_none_or(|now| now.0 != turn) {
            self.turn_started = false;
        }
        if self.current_turn.as_ref().is_some_and(|now| now.0 != turn) {
            self.turn_items.clear();
        }
        self.current_turn = Some(ProviderTurnId(turn.to_string()));
    }

    /// `turn/start` の応答。応答を待つ間に終わったターンの ID なら、受け付けられたことだけが分かる（今のターンには
    /// しない）。先に始まったターンと ID が違うときと、前の発言で終わったターンの ID のときは、どのターンの終わりを
    /// 待てばよいか分からないので、契約違反にする。
    fn turn_accepted(
        &mut self,
        turn: &str,
        attempt: Attempt,
        now: Timestamp,
        out: &mut SessionOutput,
    ) {
        if attempt.started.as_ref().is_some_and(|first| first != turn) {
            return self.reject_attempt(attempt, now, out);
        }
        let ended = attempt.ended.iter().find(|(id, _)| id == turn);
        let old = self.completed_turns.iter().any(|done| done == turn);
        let other = self.current_turn.as_ref().is_some_and(|now| now.0 != turn);
        if ended.is_none() && (old || other) {
            return self.reject_attempt(attempt, now, out);
        }
        self.tell_message(attempt.message, now, out);
        if let Some(attempt) = attempt.id {
            out.signals.push(ExecutorSignal::TurnAccepted {
                session: self.session.id.clone(),
                generation: self.bindings.generation(),
                attempt,
            });
        }
        if let Some((_, end)) = ended {
            // 応答より先に終わった。受け付けられたことだけが分かる。
            self.finish_stop(&StopOf::Attempt, Some(turn));
            self.clean_up(now, out);
            if self.deck_turn.is_some() && self.current_turn.is_none() {
                return self.end_turn(end, now, out);
            }
        } else {
            self.begin_turn(turn);
            self.turn_started |= attempt.seen.iter().any(|seen| seen == turn);
            self.name_stop(turn);
            self.send_stops(out);
        }
        self.settle_state();
        self.refresh(now, out);
    }

    /// 今の発言のターンが終わった。
    fn end_turn(&mut self, end: &TurnEnd, now: Timestamp, out: &mut SessionOutput) {
        let failed = !matches!(end.reason.as_str(), "completed" | "interrupted");
        self.turn_items.clear();
        // 今のターンの保留中の承認は、終わったターンのものなので失効させる。
        self.fail_pending(now, out);
        self.forget_requests();
        if let Some(error) = end.error.as_ref().filter(|_| failed) {
            let text = format!("Codex のターンが失敗した：{error}");
            let turn = self.deck_turn.clone();
            let message = self.message(MessageRole::System, &text, turn, None, now);
            out.events.push(DeckEvent::MessageAppended(message));
        }
        out.events.push(finished(
            &self.session.id,
            self.deck_turn.take(),
            failed,
            &end.reason,
            0,
        ));
        self.settle_state();
        self.refresh(now, out);
    }

    /// 提供元で要求が片づいた。答えたときにも、答える前にターンの開始・完了・中断で消えたときにも届くので、
    /// 相手が受け取ったことや、実行したことの証拠にはしない（#90 設計 v2.9 3章）。
    fn request_resolved(
        &mut self,
        origin: Origin,
        params: &Value,
        now: Timestamp,
        out: &mut SessionOutput,
    ) {
        let known = RpcId::from_value(&params["requestId"])
            .filter(|_| origin == Origin::Mine)
            .and_then(|rpc| self.rpc_to_deck.get(&rpc).cloned().map(|id| (rpc, id)));
        let Some((rpc, request_id)) = known else {
            self.foreign = self.foreign.saturating_add(1);
            return;
        };
        if self.bindings.revoke_pending(&request_id).is_some() {
            // 答える相手がもういない。同じ ID で新しい要求が来たら、新しいカードを出す。
            self.rpc_to_deck.remove(&rpc);
            self.dismiss_card(&request_id, now, out);
            self.settle_state();
            self.refresh(now, out);
            return;
        }
        // 答えを組み立てたあと。まだ書いていない返信は出さない。書いている途中なら、まだこの ID を使うので、書き
        // 終えたら忘れる。もう書いた返信には何もしない。
        self.bindings.withdraw(&request_id);
        if let Some(ticket) = self.tickets.get_mut(&request_id)
            && ticket.state == TicketState::Sending
        {
            ticket.closed = true;
            return;
        }
        if self.armed(&request_id) {
            self.tickets.remove(&request_id);
        }
        self.rpc_to_deck.remove(&rpc);
    }

    /// 終わったターンの要求を忘れ、まだ書いていない返信を出さない。同じ ID が後のターンで使われたら、新しいカードを
    /// 出す（出さないと、待ったまま止まる）。書いている途中の返信の ID だけは、書き終えるまで残す。
    fn forget_requests(&mut self) {
        self.tickets
            .retain(|_, ticket| ticket.state == TicketState::Sending);
        let tickets = &mut self.tickets;
        self.rpc_to_deck
            .retain(|_, request_id| match tickets.get_mut(request_id) {
                Some(ticket) => {
                    ticket.closed = true;
                    true
                }
                None => false,
            });
    }

    fn armed(&self, request_id: &str) -> bool {
        let ticket = self.tickets.get(request_id);
        ticket.is_some_and(|ticket| ticket.state == TicketState::Armed)
    }

    /// 組み立てた返信を1回だけ書けるようにする。
    fn arm(&mut self, request_id: &str, allow: Option<ScopeStamp>, rpc: &RpcId) {
        let ticket = Ticket {
            allow,
            rpc: rpc.clone(),
            state: TicketState::Armed,
            closed: false,
        };
        self.tickets.insert(request_id.to_string(), ticket);
    }

    /// いま選べる答え。「断る」は、作業を止めずに断れるときだけ出す。取消しか返せない要求では、押した言葉と起きることが
    /// 違わないように、「断って止める」だけにする。どちらも返せなければ、ターンを止めることで断る。
    fn choices(&self, binding: &PendingBinding) -> Vec<ApprovalChoice> {
        // 差分の中身が届いていない（版がない）変更は許可できない。
        let reflected = binding
            .reopen
            .as_ref()
            .is_none_or(|reopen| self.patch_versions.contains_key(&reopen.item_id));
        // 今のターンの要求だけを許可できる（ほかは、書く直前に失効する）。止めている途中のターンの要求は許可できない。
        let going = binding.turn.is_some()
            && binding.turn == self.current_turn
            && !binding
                .turn
                .as_ref()
                .is_some_and(|turn| self.is_stopped(turn));
        // 応答を待つ間は、この発言のものと決まったターンだけ。決まらないうちに止めたなら、応答まで許可できない。
        let of = binding.turn.as_ref().map(|turn| &turn.0);
        let settled = self
            .starting
            .as_ref()
            .is_none_or(|start| start.started.as_ref() == of)
            && !self.stops.iter().any(|stop| stop.what == StopOf::Attempt);
        let allow =
            binding.allow_in_scope && reflected && going && settled && self.accept_pass().is_some();
        let deny = binding.decline_representable;
        [
            (allow, ApprovalChoice::AllowOnce),
            (deny, ApprovalChoice::Deny),
            (
                binding.cancel_representable || !deny,
                ApprovalChoice::Cancel,
            ),
        ]
        .into_iter()
        .filter_map(|(open, choice)| open.then_some(choice))
        .collect()
    }

    /// 開いているカードの、選べる答えが変わっていれば知らせる。
    fn tell_choices(&mut self, out: &mut SessionOutput) {
        let now = self.cards.iter().filter_map(|(id, card)| {
            let choices = self.choices(self.bindings.pending(id)?);
            (choices != card.choices).then(|| (id.clone(), choices))
        });
        for (id, choices) in now.collect::<Vec<_>>() {
            let Some(card) = self.cards.get_mut(&id) else {
                continue;
            };
            card.choices.clone_from(&choices);
            out.signals.push(ExecutorSignal::ApprovalChoices {
                attention: card.attention.clone(),
                generation: self.bindings.generation(),
                choices,
            });
        }
    }

    /// 許可を消費したときの束縛（世代・thread・turn・item・差分版）が、今も同じか。
    fn still_in_scope(&self, stamp: &ScopeStamp) -> bool {
        stamp.generation == self.bindings.generation()
            && stamp.thread == self.thread_id
            && stamp.turn.is_some()
            && stamp.turn == self.current_turn
            && stamp.item.as_ref().is_none_or(|(item, version)| {
                self.patch_versions.get(item).copied() == Some(*version)
            })
    }

    /// カードを「答えずに閉じた」にする。
    fn dismiss_card(&mut self, request_id: &str, now: Timestamp, out: &mut SessionOutput) {
        if let Some(card) = self.cards.remove(request_id) {
            out.events
                .push(DeckEvent::AttentionResolved(AttentionResolved {
                    id: card.attention,
                    status: AttentionStatus::Dismissed,
                    answer: None,
                    resolved_at: now,
                    resolution: None,
                }));
        }
    }

    /// server 発の要求。承認の2種類だけを判断待ちにし、それ以外は許可の代わりにターンを止める。
    fn server_request(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
        now: Timestamp,
        out: &mut SessionOutput,
    ) {
        let Some(rpc) = RpcId::from_value(id) else {
            return; // ID の型が不明なものには応答できない。
        };
        self.note_activity(self.origin(params), params, now, out);
        let kind = match method {
            "item/commandExecution/requestApproval" => Some(ApprovalMethod::CommandExecution),
            "item/fileChange/requestApproval" => Some(ApprovalMethod::FileChange),
            _ => None,
        };
        let Some(kind) = kind else {
            // managed network・permissions・MCP elicitation・未知の要求：許可不可。型で確認済みの拒否は
            // 持たないので、JSON-RPC のエラーで断り、許可の代わりに今のターンを止める。
            self.unsupported = self.unsupported.saturating_add(1);
            out.replies.push(rpc_error(&rpc, "unsupported request"));
            self.request_interrupt(false, out);
            if self.permission_profile().is_some() {
                self.count_uninvited(now, out);
            }
            return;
        };
        if self.stage != Stage::Ready {
            // ターンを始めていないのに、承認を求めてきた。
            return self.reject(now, out);
        }
        if self.permission_profile().is_some() {
            return self.decline_uninvited(&rpc, params, now, out);
        }
        if params.get("threadId").and_then(Value::as_str) != self.thread_id.as_deref() {
            // 別のスレッドの要求への承認転送は受けない。
            out.replies.push(rpc_error(&rpc, "unexpected request"));
            return;
        }
        let (fingerprint, allow_in_scope, decisions, shown) = self.inspect(kind, params);
        if let Some(existing) = self.rpc_to_deck.get(&rpc).cloned() {
            // 再送でカードを増やさない。同じ ID に別の内容の要求は断る。
            let same = self
                .bindings
                .admit(
                    true,
                    &self.session.id.clone(),
                    self.bindings.generation(),
                    &existing,
                    &fingerprint,
                )
                .map_or_else(|e| e == Admit::AlreadyConsumed, |_| true);
            if !same {
                out.replies.push(rpc_error(&rpc, "conflicting request id"));
            }
            return;
        }
        if let Some(attempt) = &mut self.starting
            && let Some(turn) = params.get("turnId").and_then(Value::as_str)
        {
            attempt.asked.push(turn.to_string());
        }
        let binding = PendingBinding {
            rpc_id: rpc,
            turn: params
                .get("turnId")
                .and_then(Value::as_str)
                .map(|t| ProviderTurnId(t.to_string()))
                .or_else(|| self.current_turn.clone()),
            fingerprint,
            allow_in_scope: allow_in_scope && decisions.iter().any(|d| d == "accept"),
            cancel_representable: decisions.iter().any(|d| d == "cancel"),
            decline_representable: decisions.iter().any(|d| d == "decline"),
            reopen: (kind == ApprovalMethod::FileChange).then(|| Reopen {
                item_id: params
                    .get("itemId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                grant_root: params
                    .get("grantRoot")
                    .and_then(Value::as_str)
                    .map(String::from),
                accept_available: decisions.iter().any(|d| d == "accept"),
                reason: given(params, "reason").cloned(),
            }),
        };
        self.open_card(binding, kind, shown, now, out);
    }

    /// 確認を使わない Codex からの確認を、だれにも見せずに断る。束縛を作らないので、後から答える道もない。
    fn decline_uninvited(
        &mut self,
        rpc: &RpcId,
        params: &Value,
        now: Timestamp,
        out: &mut SessionOutput,
    ) {
        let offered = decisions(params);
        let offers = |decision: &str| offered.iter().any(|d| d == decision);
        if offers("decline") {
            out.replies.push(rpc_reply(rpc, Decision::Decline));
        } else if offers("cancel") {
            out.replies.push(rpc_reply(rpc, Decision::Cancel));
        } else {
            out.replies.push(rpc_error(rpc, "unsupported request"));
            self.request_interrupt(false, out);
        }
        self.count_uninvited(now, out);
    }

    fn count_uninvited(&mut self, now: Timestamp, out: &mut SessionOutput) {
        self.uninvited += 1;
        eprintln!(
            "deck-agent: 確認を使わない Codex が、確認か質問をした（{}回目）",
            self.uninvited
        );
        if self.uninvited >= MAX_UNINVITED {
            self.reject(now, out);
        }
    }

    /// 束縛を登録し、判断待ち（カード）を開く。出し直しにも使う。
    fn open_card(
        &mut self,
        binding: PendingBinding,
        kind: ApprovalMethod,
        shown: CardText,
        now: Timestamp,
        out: &mut SessionOutput,
    ) {
        if self.closing {
            // 終わらせている途中。答える機会がもうない。
            return;
        }
        let rpc = binding.rpc_id.clone();
        // 答えに添えてもらう版と、選べる答え。開くのと同じロックの中で決める。
        let choices = self.choices(&binding);
        let approval = ApprovalOffer {
            generation: self.bindings.generation().to_string(),
            fingerprint: binding.fingerprint.clone(),
            choices: choices.iter().map(|c| c.name().to_string()).collect(),
            delivery: None,
        };
        self.next_deck_request += 1;
        let request_id = format!(
            "cx-{}-{}",
            self.bindings.generation(),
            self.next_deck_request
        );
        self.bindings.insert(request_id.clone(), binding);
        self.rpc_to_deck.insert(rpc, request_id.clone());
        let attention = AttentionId(format!("permission:{}:{request_id}", self.session.id));
        let tool = match kind {
            ApprovalMethod::CommandExecution => "commandExecution",
            ApprovalMethod::FileChange => "fileChange",
        };
        // UI へは安全な表示項目だけ。RPC ID と provider の thread／turn／item の ID は渡さない。
        out.events.push(DeckEvent::AttentionOpened(AttentionItem {
            id: attention.clone(),
            kind: AttentionKind::Permission,
            status: AttentionStatus::Open,
            ask: format!("{tool} を許可してよいですか"),
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: None,
            session: Some(self.session.id.clone()),
            permission: Some(PermissionRequest {
                request_id: request_id.clone(),
                tool_name: tool.to_string(),
                tool_use_id: None,
                block_id: None,
                input_preview: shown.text,
                truncation: shown.truncation,
                blocked_path: None,
                cwd: None,
                approval: Some(approval),
            }),
            answer: None,
            created_at: now,
            resolved_at: None,
            deadline: Timestamp::from_unix_secs(now.unix_secs() + PERMISSION_WAIT_SECS),
            on_timeout: TimeoutDefault::Cancel,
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
        }));
        let card = PendingCard { attention, choices };
        self.cards.insert(request_id, card);
        self.session.state = SessionState::WaitingPermission;
        self.refresh(now, out);
    }

    /// 要求を検査して (指紋, 許可境界内の単発か, 使える決定, カードの文) を返す。
    fn inspect(
        &self,
        kind: ApprovalMethod,
        params: &Value,
    ) -> (String, bool, Vec<String>, CardText) {
        let decisions = decisions(params);
        let reason = given(params, "reason");
        match kind {
            ApprovalMethod::CommandExecution => {
                let command = params.get("command").and_then(Value::as_str).unwrap_or("");
                let cwd = params.get("cwd").and_then(Value::as_str).unwrap_or("");
                let network = given(params, "networkApprovalContext").is_some();
                // sandbox の追加の権限。カードに出していないので、許可できない。
                let extra = given(params, "additionalPermissions").map(Value::to_string);
                let ok = !command.is_empty()
                    && !cwd.is_empty()
                    && !network
                    && extra.is_none()
                    && inside(&self.cwd, cwd);
                let extra = extra.unwrap_or_default();
                // 端末への書き込みなど、コマンドの実行でないもの。カードでは見分けられないので、許可できない。
                let kind = given(params, "kind").filter(|v| **v != "command");
                let kind = kind.map(Value::to_string);
                let ok = ok && kind.is_none();
                let kind = kind.unwrap_or_default();
                let shown = self.card(Some(cwd), reason, command);
                (
                    fingerprint(&[
                        "command",
                        command,
                        cwd,
                        if network { "net" } else { "" },
                        &extra,
                        &kind,
                        &reason.map(Value::to_string).unwrap_or_default(),
                    ]),
                    ok && shown.complete(),
                    decisions,
                    shown,
                )
            }
            ApprovalMethod::FileChange => {
                let item = params.get("itemId").and_then(Value::as_str).unwrap_or("");
                let grant = params.get("grantRoot").and_then(Value::as_str);
                let (fingerprint, ok, shown) = self.file_change_view(item, grant, reason);
                (fingerprint, ok, decisions, shown)
            }
        }
    }

    /// カードの文。写しの道のりは、会話の作業フォルダに読み替える（指紋と範囲の検査は、届いた値のまま）。
    fn card(&self, cwd: Option<&str>, reason: Option<&Value>, body: &str) -> CardText {
        let read_as = |text: &str| read_as(text, &self.cwd, &self.shown_cwd);
        let cwd = cwd.map(read_as);
        let reason = reason.map(|reason| match reason.as_str() {
            Some(text) => Value::String(read_as(text)),
            None => reason.clone(),
        });
        CardText::new(cwd.as_deref(), reason.as_ref(), &read_as(body))
    }

    /// パッチ承認の (指紋, 許可境界内か, カードの文)。変更を全件型検査し、元・移動先・内容を同じ指紋に束縛する。
    /// 1件でも欠落・不明・空 diff・範囲外があれば、一括で許可しない。
    fn file_change_view(
        &self,
        item: &str,
        grant: Option<&str>,
        reason: Option<&Value>,
    ) -> (String, bool, CardText) {
        let changes = self.file_items.get(item).cloned().unwrap_or_default();
        let root_ok = grant.is_none_or(|root| inside(&self.cwd, root));
        let ok = PATCH_ALLOW_SUPPORTED && changes_in_scope(&changes, root_ok);
        let mut parts = vec!["fileChange"];
        for change in &changes {
            parts.push(&change.digest);
        }
        parts.push(grant.unwrap_or(""));
        let why = reason.map(Value::to_string).unwrap_or_default();
        parts.push(&why);
        let files: Vec<String> = changes.iter().map(FileChange::label).collect();
        let shown = self.card(None, reason, &files.join("\n"));
        (fingerprint(&parts), ok && shown.complete(), shown)
    }

    /// item の変更一覧を（再）登録する。内容が変わったら、その item に束縛された保留中の承認を失効し、
    /// 最新の内容で出し直す（旧 ID への回答は束縛なしで拒否される）。
    fn update_file_item(
        &mut self,
        item: &str,
        changes: Option<&Value>,
        now: Timestamp,
        out: &mut SessionOutput,
    ) {
        let parsed = parse_file_changes(changes, &self.cwd);
        let signature = |list: &[FileChange]| -> Vec<(String, bool)> {
            list.iter().map(|c| (c.digest.clone(), c.valid)).collect()
        };
        let changed = self
            .file_items
            .get(item)
            .is_none_or(|old| signature(old) != signature(&parsed));
        self.file_items.insert(item.to_string(), parsed);
        if changed {
            *self.patch_versions.entry(item.to_string()).or_insert(0) += 1;
            // 旧版の許可。まだ書いていなければ失効させる（回収は、答えた側が「書かなかった」を受け取って行う）。
            // もう書き始めたものは取り戻せないので、今のターンを止めて、更新後の差分が許可なしに進まないようにする。
            let stale: Vec<(String, TicketState)> = self
                .tickets
                .iter()
                .filter(|(_, ticket)| {
                    let item_of = |stamp: &ScopeStamp| stamp.item.clone().map(|(item, _)| item);
                    ticket.allow.as_ref().and_then(item_of).as_deref() == Some(item)
                })
                .map(|(id, ticket)| (id.clone(), ticket.state))
                .collect();
            let written = stale.iter().any(|(_, state)| *state != TicketState::Armed);
            for (id, state) in stale {
                if state == TicketState::Sending {
                    // 書き終えるまで券は要る。更新のたびに中断を出さないよう、許可であることだけ忘れる。
                    if let Some(ticket) = self.tickets.get_mut(&id) {
                        ticket.allow = None;
                    }
                } else {
                    self.tickets.remove(&id);
                }
            }
            if written {
                self.request_interrupt(false, out);
            }
        }
        for request_id in self.bindings.pending_for_item(item) {
            let Some(reopen) = self.bindings.reopen_of(&request_id) else {
                continue;
            };
            let (fingerprint, ok, shown) =
                self.file_change_view(item, reopen.grant_root.as_deref(), reopen.reason.as_ref());
            if self.bindings.fingerprint_of(&request_id).as_deref() == Some(fingerprint.as_str()) {
                continue; // 内容が同じなら、旧承認のまま。
            }
            let Some(old) = self.bindings.revoke_pending(&request_id) else {
                continue;
            };
            self.dismiss_card(&request_id, now, out);
            self.rpc_to_deck.remove(&old.rpc_id);
            let binding = PendingBinding {
                fingerprint,
                allow_in_scope: ok && reopen.accept_available,
                ..old
            };
            self.open_card(binding, ApprovalMethod::FileChange, shown, now, out);
        }
    }

    /// 回収の対象が、今の世代の、今のターンか。
    fn is_current_target(&self, target: &RecoveryTarget) -> bool {
        target.generation == self.bindings.generation()
            && target.session_id == self.session.id
            && target.turn_id.is_some()
            && target.turn_id == self.current_turn
    }

    /// 止めているターンが、まだ終わっていない。元のターンの終端通知（thread・ターン ID・終端 status つき）を受けるまで
    /// `true`。別のターンへ切り替わっただけでは閉じない（元の終端証拠なしに、新規入力の制限を外さない）。
    fn recovery_open(&self) -> bool {
        !self.stops.is_empty()
    }

    /// 今のターンを止める。`turn/interrupt` を出すのは、ここから始まる道だけ。印を付けるのと、まだ書いていない許可の
    /// 失効を、同じロックの中で行うので、「止める」を受け付けた後に、そのターンの許可が書かれることはない（#90 設計
    /// v2.9l 2.6 の I13）。止めるものがないか、もう止めていれば、何もしない。
    fn request_interrupt(&mut self, user: bool, out: &mut SessionOutput) {
        let what = match &self.current_turn {
            Some(turn) => StopOf::Turn(turn.clone()),
            None if self.starting.as_ref().is_some_and(|start| !start.over()) => StopOf::Attempt,
            None => return,
        };
        self.mark_stop(what, user, out);
        self.send_stops(out);
    }

    /// 印を付ける。1回の操作で付ける印は、同じ番号にする（見張りは1つ）。
    fn mark_stop(&mut self, what: StopOf, user: bool, out: &mut SessionOutput) {
        self.stop_count += 1;
        self.revoke_allows();
        if let Some(stop) = self.stops.iter_mut().find(|stop| stop.what == what) {
            stop.user |= user;
            return;
        }
        let serial = *out.stop_started.get_or_insert_with(|| {
            self.next_stop += 1;
            self.next_stop
        });
        self.stops.push(Stop {
            serial,
            what,
            sent: false,
            user,
            turns: Vec::new(),
        });
    }

    /// 応答を待っていた `turn/start` の印を、そのターンの印にする。
    fn name_stop(&mut self, turn: &str) {
        let waiting = |stop: &Stop| stop.what == StopOf::Attempt;
        let Some(at) = self.stops.iter().position(waiting) else {
            return;
        };
        let mut stop = self.stops.remove(at);
        stop.what = StopOf::Turn(ProviderTurnId(turn.to_string()));
        self.merge_stop(stop);
        self.revoke_allows();
    }

    /// 印を足す。同じ相手をもう止めていれば、1つにまとめる。期限は、先に頼んだほうのまま。
    fn merge_stop(&mut self, stop: Stop) {
        let Some(same) = self.stops.iter_mut().find(|same| same.what == stop.what) else {
            return self.stops.push(stop);
        };
        same.serial = same.serial.min(stop.serial);
        same.user |= stop.user;
        same.turns.extend(stop.turns);
        // 後から増えたコマンドのために、`clean` はもう1回出す。
        same.sent &= stop.what != StopOf::Commands;
    }

    fn is_stopped(&self, turn: &ProviderTurnId) -> bool {
        let of = |stop: &Stop| matches!(&stop.what, StopOf::Turn(of) if of == turn);
        self.stops.iter().any(of)
    }

    /// まだ書いていない許可を、全部失効させる。断りは書いてよい。どのターンのものかは見ない（許可を書けるのは今のターン
    /// だけで、今は替わられたターンも、後で今のターンに戻り得る）。
    fn revoke_allows(&mut self) {
        self.tickets
            .retain(|_, ticket| ticket.state != TicketState::Armed || ticket.allow.is_none());
    }

    /// 今のターンの中断を、まだなら出す。始まったと分かる前に出すと、提供元が断り得るので、それまで待つ。
    fn send_stops(&mut self, out: &mut SessionOutput) {
        let (Some(thread), Some(turn)) = (self.thread_id.clone(), self.current_turn.clone()) else {
            return;
        };
        let what = StopOf::Turn(turn.clone());
        let unsent = |stop: &&mut Stop| stop.what == what && !stop.sent;
        if self.turn_started
            && let Some(stop) = self.stops.iter_mut().find(unsent)
        {
            stop.sent = true;
            let frame = self.call(
                Call::Interrupt,
                Request::TurnInterrupt,
                json!({ "threadId": thread, "turnId": turn.0 }),
            );
            out.replies.push(frame);
        }
    }

    /// 対象が、応答を待っている `turn/start` のターンか。応答の前に届いた要求は、ターンの ID を知っているが、今の
    /// ターンはまだ決まっていない。前の発言のカードが残っていることもあるので、応答を待つ間に届いた要求のターンだけを、
    /// この発言のものとみなす。
    fn is_starting(&self, target: &RecoveryTarget) -> bool {
        let (Some(start), Some(turn)) = (&self.starting, &target.turn_id) else {
            return false;
        };
        self.current_turn.is_none()
            && !start.over()
            && start.asked.contains(&turn.0)
            && !self.completed_turns.contains(&turn.0)
            && target.generation == self.bindings.generation()
            && target.session_id == self.session.id
    }

    fn target(&self, turn: Option<ProviderTurnId>) -> RecoveryTarget {
        RecoveryTarget {
            session_id: self.session.id.clone(),
            generation: self.bindings.generation(),
            turn_id: turn,
        }
    }
}

fn admit_to_answer(e: Admit) -> ApprovalAnswerSessionError {
    match e {
        Admit::WrongRoute => ApprovalAnswerSessionError::WrongRoute,
        Admit::StaleGeneration => ApprovalAnswerSessionError::StaleGeneration,
        Admit::FingerprintMismatch => ApprovalAnswerSessionError::FingerprintMismatch,
        Admit::AlreadyConsumed => ApprovalAnswerSessionError::AlreadyConsumed,
        Admit::RpcBindingMissing => ApprovalAnswerSessionError::RpcBindingMissing,
    }
}

fn admit_to_validation(e: Admit) -> ApprovalValidationError {
    match e {
        Admit::WrongRoute => ApprovalValidationError::WrongRoute,
        Admit::StaleGeneration => ApprovalValidationError::StaleGeneration,
        Admit::FingerprintMismatch => ApprovalValidationError::FingerprintMismatch,
        Admit::AlreadyConsumed => ApprovalValidationError::AlreadyConsumed,
        Admit::RpcBindingMissing => ApprovalValidationError::RpcBindingMissing,
    }
}

fn admit_to_expire(e: Admit) -> ExpireApprovalErrorKind {
    match e {
        Admit::WrongRoute => ExpireApprovalErrorKind::WrongRoute,
        Admit::StaleGeneration => ExpireApprovalErrorKind::StaleGeneration,
        Admit::FingerprintMismatch => ExpireApprovalErrorKind::FingerprintMismatch,
        Admit::AlreadyConsumed => ExpireApprovalErrorKind::AlreadyConsumed,
        Admit::RpcBindingMissing => ExpireApprovalErrorKind::RpcBindingMissing,
    }
}

/// 要求が受け付ける答え。`acceptForSession` や amendment のオブジェクトは割り当てない（文字列の
/// accept/decline/cancel だけ）。
fn decisions(params: &Value) -> Vec<String> {
    match params.get("availableDecisions").and_then(Value::as_array) {
        Some(list) => list
            .iter()
            .filter_map(Value::as_str)
            .filter(|d| DEFAULT_DECISIONS.contains(d))
            .map(String::from)
            .collect(),
        None => DEFAULT_DECISIONS.map(String::from).to_vec(),
    }
}

/// 断られた・失敗したわけの文。1行にして、長すぎれば、伏字の効かない切れ端を残さないように [`keep`] で切る。
fn error_line(error: Option<&Value>) -> String {
    const MAX_CHARS: usize = 4_096;
    let text = error.and_then(|error| error.get("message")?.as_str());
    let words: Vec<&str> = text.unwrap_or_default().split_whitespace().collect();
    keep(&words.join(" "), MAX_CHARS).trim_end().to_owned()
}

fn rpc_error(rpc: &RpcId, message: &str) -> String {
    json!({ "id": rpc.to_value(), "error": { "code": -32601, "message": message } }).to_string()
}

/// 利用上限で失敗したターンの `stop_reason`（#2172）。作業の失敗と見分けるため。
pub const USAGE_LIMIT: &str = "usage_limit";

/// ターンの終わり方。
#[derive(Debug, Clone)]
struct TurnEnd {
    /// 提供元の終端 status か、[`USAGE_LIMIT`]。
    reason: String,
    /// 失敗のわけ。秘密は、サービスが保存の前に伏せる。
    error: Option<String>,
}

impl TurnEnd {
    /// `error` の形は公開の仕様に合わせた。本物の Codex の上限切れでは確かめていない。
    fn new(status: &str, error: Option<&Value>) -> Self {
        let info = error.and_then(|error| error.get("codexErrorInfo")?.as_str());
        let limited = status == "failed" && info == Some("usageLimitExceeded");
        let message = error_line(error);
        Self {
            reason: if limited { USAGE_LIMIT } else { status }.into(),
            error: (!message.is_empty()).then_some(message),
        }
    }
}

fn finished(
    session: &SessionId,
    turn: Option<TurnId>,
    is_error: bool,
    reason: &str,
    ms: u32,
) -> DeckEvent {
    DeckEvent::TurnFinished(TurnFinished {
        session: session.clone(),
        turn_id: turn,
        is_error,
        stop_reason: Some(reason.to_string()),
        duration_ms: ms,
        // usage は取得不能なら 0 でなく「不明」にしたいが、共通型に欠落を表す欄がないので 0 を置く
        // （通知の usage は単純に足さない。固定スキーマの確認後に任意欄を足す）。
        usage: Usage {
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cost_usd: 0.0,
        },
        models: Vec::new(),
    })
}

/// 要求の欄。ないものと null は同じに扱う。
fn given<'a>(params: &'a Value, key: &str) -> Option<&'a Value> {
    params.get(key).filter(|v| !v.is_null())
}

/// カードに出す本文（コマンド・ファイルの一覧）の長さの上限（文字）。超えた分は省き、許可できなくする。
const CARD_BODY_CHARS: usize = 20_000;
/// 本文の前に置く1行（場所・理由）の長さの上限（文字）。
const CARD_LINE_CHARS: usize = 4_000;

/// 理由の行の頭。Deck の説明と取り違えないよう、だれの言い分かを書く。
const REASON_LABEL: &str = "Codex の説明";

/// 確認のカードに出す文。
struct CardText {
    text: String,
    truncation: Option<Truncation>,
    /// 理由があるのに、読めない形だった。
    unreadable: bool,
}

impl CardText {
    /// 場所と理由は、本文の中の似た行と取り違えないよう、1行にして本文より前に置く。
    /// 理由の欄の名前と形は、本物の Codex では確かめていない。文字列でなければ、読めない理由として扱う。
    fn new(cwd: Option<&str>, reason: Option<&Value>, body: &str) -> Self {
        let mut text = String::new();
        let mut omitted = 0;
        let mut line = |label: &str, value: &str| {
            let part = Part::new(value, CARD_LINE_CHARS, visible);
            omitted += part.omitted;
            let more = part.omitted_mark("…", "…");
            text += &format!("({label}: {}{more})\n", part.text);
        };
        if let Some(cwd) = cwd {
            line("cwd", cwd);
        }
        let unreadable = reason.is_some_and(|reason| !reason.is_string());
        if unreadable {
            line(REASON_LABEL, "Deck には読めない形で届いた");
        } else if let Some(reason) = reason.and_then(Value::as_str)
            && !reason.trim().is_empty()
        {
            line(REASON_LABEL, reason);
        }
        let part = Part::new(body, CARD_BODY_CHARS, |c| match c {
            '\n' | '\t' => c.to_string(),
            c => visible(c),
        });
        omitted += part.omitted;
        text += &part.text;
        text += part.omitted_mark(
            "\n（長いので、ここから先は省いた）",
            "\n（秘密鍵の形があるので、ここから先は省いた）",
        );
        let number = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let truncation = (omitted > 0).then(|| Truncation {
            shown_chars: number(text.chars().count()),
            total_bytes: number(text.len() + omitted),
        });
        Self {
            text,
            truncation,
            unreadable,
        }
    }

    /// 許可の前に見るものが、全部出ているか。
    fn complete(&self) -> bool {
        self.truncation.is_none() && !self.unreadable
    }
}

/// カードの1つの欄。
struct Part {
    text: String,
    /// 省いた大きさ（バイト）。
    omitted: usize,
    has_key: bool,
}

impl Part {
    /// 秘密鍵の頭の行があれば、そこから先は出さずに省いた扱いにする。残すと、サービスの伏字が後ろの欄まで消し、
    /// 答える人に見えないコマンドを許可できてしまう。
    fn new(value: &str, max: usize, show: impl Fn(char) -> String) -> Self {
        let kept = keep(value, max);
        let mut text: String = kept.chars().map(show).collect();
        let mut omitted = value.len() - kept.len();
        let key = private_key_header(&text, 0);
        if let Some(at) = key {
            omitted += text.len() - at;
            text.truncate(at);
            text += &format!("{REDACTED_HEAD}: 秘密鍵]");
        }
        Self {
            text,
            omitted,
            has_key: key.is_some(),
        }
    }

    fn omitted_mark(&self, long: &'static str, key: &'static str) -> &'static str {
        match self {
            Part { has_key: true, .. } => key,
            Part { omitted: 0, .. } => "",
            _ => long,
        }
    }
}

/// 見えない文字を、見える形にする。
fn visible(c: char) -> String {
    if unseen_char(c) {
        c.escape_default().to_string()
    } else {
        c.to_string()
    }
}

/// `max` 文字までの頭の部分。空白か ASCII でない文字の後ろで切る（鍵の途中で切ると、残りが鍵の形でなくなり、
/// 伏せられない。鍵の形は ASCII だけ）。
fn keep(text: &str, max: usize) -> &str {
    let Some((end, _)) = text.char_indices().nth(max) else {
        return text;
    };
    let cut = text[..end]
        .char_indices()
        .rfind(|(_, c)| c.is_whitespace() || !c.is_ascii());
    &text[..cut.map_or(0, |(at, c)| at + c.len_utf8())]
}

fn fingerprint(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// パッチ（fileChange）の Allow を出せるか。**0.177.4 では出せない**。
///
/// 承認の返信（`{ "decision": "accept" }`）にはパッチの版を載せる欄がなく、サーバーは返信を読んだ
/// 時点の最新の差分に適用する。クライアントの排他（セッションの `Mutex`）が閉じられるのは「自分が
/// 読み終えた通知」までで、サーバーが送信済みでこちらが未読の更新、検査後・書込み中に届く更新は、
/// どう排他しても旧版への accept を防げない（書込み中に排他を持つと、書込みが詰まったとき読み取りが
/// 止まって相互待ちになる）。承認をパッチ版へ結び付けて適用まで保証する方式が無いので、Allow は
/// 出さず、拒否（decline／cancel）だけを通す。
const PATCH_ALLOW_SUPPORTED: bool = false;

/// 変更の全件が型検査を通り、許可境界内か（空は不可）。1件でも欠落・不明・空 diff・範囲外があれば偽。
fn changes_in_scope(changes: &[FileChange], root_ok: bool) -> bool {
    !changes.is_empty() && root_ok && changes.iter().all(|c| c.valid)
}

/// 許可を消費した時点の束縛。writer 直前に、世代・thread・turn・item・差分版が同じままかを照合する。
#[derive(Debug, Clone)]
struct ScopeStamp {
    generation: LaunchGeneration,
    thread: Option<String>,
    turn: Option<ProviderTurnId>,
    /// パッチ承認だけ：(item ID, 承認時の差分の版)。
    item: Option<(String, u64)>,
}

/// 承認の返信1件の送信券（#90 設計 v2.9l 2.3）。失効は、券を捨てることで表す。
#[derive(Debug)]
struct Ticket {
    /// 許可なら、消費した時点の束縛。断りは `None`（いつ書いても、許可より広いことは起きない）。
    allow: Option<ScopeStamp>,
    rpc: RpcId,
    state: TicketState,
    /// 書いている途中に、提供元では片づいた。書き終えたら `rpc` を忘れる。
    closed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TicketState {
    /// まだ書いていない。ここからだけ失効できる。
    Armed,
    /// 書き始めた。もう取り戻せない。
    Sending,
    Done,
}

/// パッチ承認の変更1件。`digest` は元の変更（元・移動先・種別・diff を含む JSON 全体）の指紋。
#[derive(Debug, Clone)]
struct FileChange {
    path: String,
    moved_to: Option<String>,
    digest: String,
    /// 型検査を通り、対象（元・移動先）が作業範囲内で、diff が非空。1件でも偽なら承認全体を許可しない。
    valid: bool,
}

impl FileChange {
    fn label(&self) -> String {
        match &self.moved_to {
            Some(to) => format!("{} -> {to}", self.path),
            None => self.path.clone(),
        }
    }
}

/// 公式 `FileUpdateChange`（`path`・`kind`・`diff`）の全件の型検査。`changes` が配列でなければ空（許可不可）。
/// 空の diff は実機の契約が確認できるまで許可不可にする。移動先は `kind.move_path`（`movePath`）。
fn parse_file_changes(changes: Option<&Value>, cwd: &Path) -> Vec<FileChange> {
    let Some(list) = changes.and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .map(|change| {
            let path = change.get("path").and_then(Value::as_str);
            let diff_ok = change
                .get("diff")
                .and_then(Value::as_str)
                .is_some_and(|d| !d.is_empty());
            let kind = change.get("kind").filter(|k| k.is_object());
            let kind_type = kind.and_then(|k| k.get("type")).and_then(Value::as_str);
            let kind_ok = matches!(kind_type, Some("add" | "delete" | "update"));
            let moved = kind
                .and_then(|k| k.get("move_path").or_else(|| k.get("movePath")))
                .filter(|m| !m.is_null());
            // 移動先は文字列で、作業範囲内。型が違う値は不明として許可しない。
            let (moved_to, moved_ok) = match moved {
                None => (None, true),
                Some(Value::String(to)) => (
                    Some(to.clone()),
                    kind_type == Some("update") && inside(cwd, to),
                ),
                Some(_) => (None, false),
            };
            let valid = path.is_some_and(|p| !p.is_empty() && inside(cwd, p))
                && diff_ok
                && kind_ok
                && moved_ok;
            FileChange {
                path: path.unwrap_or("").to_string(),
                moved_to,
                digest: fingerprint(&["change", &change.to_string()]),
                valid,
            }
        })
        .collect()
}

/// `path` が `root` の内側（`..` を含まない）にあるか。相対パスは `root` の下とみなす。
fn inside(root: &Path, path: &str) -> bool {
    let p = Path::new(path);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    if p.is_absolute() {
        p.starts_with(root)
    } else {
        !path.is_empty()
    }
}

impl ExecutorSession for CodexSession {
    fn snapshot(&self) -> AgentSession {
        self.session.clone()
    }

    fn exit_code(&self) -> Option<Option<i32>> {
        self.exited
    }

    fn busy(&self) -> bool {
        // 準備の途中も、最初の発言が残っている。版の切り替えは、終わるのを待つ。
        let preparing = self.stage != Stage::Ready && self.exited.is_none();
        preparing || self.recovery_open() || self.turn_open() || self.bindings.pending_len() > 0
    }

    fn set_closing(&mut self) {
        // 終わった後では、終わり方は変わらない。
        self.closing |= self.exited.is_none();
    }

    fn note_cli_version(&mut self, version: String) {
        let token = version_token(&version).unwrap_or(version);
        self.session.cli_version = Some(token.clone());
        self.cli_version = Some(token);
    }

    fn started(&mut self, now: Timestamp) -> SessionOutput {
        let mut out = SessionOutput::default();
        let frame = self.call(
            Call::Initialize,
            Request::Initialize,
            json!({
                "clientInfo": { "name": "project-deck", "title": "ProjectDeck", "version": "1" },
                // 残ったコマンドを止める口に要る。
                "capabilities": { "experimentalApi": true },
            }),
        );
        out.replies.push(frame);
        self.refresh(now, &mut out);
        out
    }

    fn send(
        &mut self,
        text: &str,
        images: &[ImageInput],
        turn: TurnId,
        now: Timestamp,
    ) -> Result<(bool, SessionOutput), AgentError> {
        if !images.is_empty() {
            return Err(AgentError::Protocol("Codex には画像を渡せない".into()));
        }
        Ok((false, self.begin(turn, text, None, now)?))
    }

    fn start_turn(
        &mut self,
        text: &str,
        attempt: &str,
        turn: TurnId,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        self.begin(turn, text, Some(attempt.to_string()), now)
    }

    fn can_start_turn(&self) -> bool {
        self.exited.is_none() && !self.busy() && !self.closing
    }

    fn turn_unanswered(&self, serial: u64) -> bool {
        self.starting.as_ref().is_some_and(|a| a.serial == serial)
    }

    /// Claude 互換の経路。Codex には呼ばない（呼ばれても何も消費しない）。
    fn answer_permission(
        &mut self,
        request_id: &str,
        _decision: PermissionDecision,
        _now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        Err(AgentError::UnknownRequest(request_id.to_string()))
    }

    fn interrupt(
        &mut self,
        _request_id: &str,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        if let Some(code) = self.exited {
            return Err(AgentError::Exited { code });
        }
        // まだ渡していない最初の発言は、取り消す。
        self.unwanted |= self.stage != Stage::Ready;
        let mut out = SessionOutput::default();
        self.request_interrupt(true, &mut out);
        // 今のターンが、応答待ちの発言のものとは限らない間は、その発言も止める。
        let now_running = self.current_turn.as_ref().map(|turn| &turn.0);
        let apart = |start: &Attempt| !start.over() && start.started.as_ref() != now_running;
        if self.starting.as_ref().is_some_and(apart) {
            self.mark_stop(StopOf::Attempt, true, &mut out);
        }
        self.stop_commands(now, &mut out);
        self.tell_choices(&mut out);
        self.refresh(now, &mut out);
        Ok(out)
    }

    /// もう答えを書けないので、判断待ちはすぐ閉じる。ターンの終わりは、子が終わるまで待つ。
    fn interrupt_to_close(
        &mut self,
        request_id: &str,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        let mut out = self.interrupt(request_id, now)?;
        self.fail_pending(now, &mut out);
        self.settle_state();
        self.refresh(now, &mut out);
        Ok(out)
    }

    /// 回収の対象（元の世代・ターン）だけを止める。今のターンが対象と違えば、何も送らない。
    fn interrupt_target(
        &mut self,
        _request_id: &str,
        target: &RecoveryTarget,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        if let Some(code) = self.exited {
            return Err(AgentError::Exited { code });
        }
        let mut out = SessionOutput::default();
        if self.is_current_target(target) || self.is_starting(target) {
            self.request_interrupt(false, &mut out);
            self.refresh(now, &mut out);
        }
        Ok(out)
    }

    fn stopping(&self, target: &RecoveryTarget) -> bool {
        let same =
            target.generation == self.bindings.generation() && target.session_id == self.session.id;
        let turn = target.turn_id.as_ref();
        let over = |turn: &ProviderTurnId| self.completed_turns.contains(&turn.0);
        (same && turn.is_some_and(|turn| self.is_stopped(turn) || (self.cleaning() && over(turn))))
            || (self.is_starting(target)
                && self.stops.iter().any(|stop| stop.what == StopOf::Attempt))
    }

    fn stop_open(&self, serial: u64) -> bool {
        self.stops.iter().any(|stop| stop.serial == serial)
    }

    fn recheck_stop(&mut self, serial: u64) -> SessionOutput {
        let mut out = SessionOutput::default();
        self.recheck_commands(serial, &mut out);
        out
    }

    fn background_tasks(&self) -> usize {
        self.left_commands()
    }

    fn line(&mut self, line: &str, now: Timestamp) -> SessionOutput {
        let mut out = SessionOutput::default();
        if self.exited.is_some() {
            return out;
        }
        let Ok(frame) = serde_json::from_str::<Value>(line) else {
            // 必須フレームの破損：以後の応答を信用しない。
            self.reject(now, &mut out);
            return out;
        };
        let method = frame.get("method").and_then(Value::as_str);
        let id = frame.get("id");
        match (method, id) {
            (Some(method), Some(id)) => {
                let params = frame.get("params").cloned().unwrap_or(Value::Null);
                self.server_request(id, method, &params, now, &mut out);
            }
            (Some(method), None) => {
                let params = frame.get("params").cloned().unwrap_or(Value::Null);
                self.notification(method, &params, now, &mut out);
            }
            (None, Some(id)) => {
                if let Some(id) = id.as_i64() {
                    self.response(id, &frame, now, &mut out);
                }
            }
            (None, None) => {}
        }
        self.tell_choices(&mut out);
        out
    }

    fn exit(&mut self, code: Option<i32>, now: Timestamp) -> SessionOutput {
        let mut out = SessionOutput::default();
        self.end(code, now, &mut out);
        out
    }

    fn reclaimed(
        &mut self,
        _proof: &Reclaimed,
        code: Option<i32>,
        now: Timestamp,
    ) -> SessionOutput {
        let mut out = SessionOutput::default();
        self.end(code, now, &mut out);
        self.exited = Some(code);
        self.session.state = if self.failed {
            SessionState::Failed
        } else {
            SessionState::Done
        };
        self.refresh(now, &mut out);
        out
    }

    fn readiness(&self) -> Readiness {
        match self.stage {
            Stage::Ready => Readiness::Ready,
            _ if self.closing => Readiness::Closing,
            Stage::Rejected => Readiness::Rejected,
            Stage::AwaitInitialize => Readiness::Initializing(ReadinessStage::Initialize),
            Stage::AwaitAuth => Readiness::Initializing(ReadinessStage::Auth),
            Stage::AwaitSettings if self.thread_id.is_some() => {
                Readiness::Initializing(ReadinessStage::SettingsAgain)
            }
            Stage::AwaitSettings => Readiness::Initializing(ReadinessStage::Settings),
            Stage::AwaitThread => Readiness::Initializing(ReadinessStage::Thread),
            Stage::AwaitInputs => Readiness::Initializing(ReadinessStage::Inputs),
        }
    }

    fn admit(
        &mut self,
        prompt: Option<(TurnId, &str)>,
        now: Timestamp,
    ) -> Option<(String, bool, SessionOutput)> {
        if self.stage != Stage::AwaitInputs || self.exited.is_some() || self.closing {
            return None;
        }
        let thread = self.thread_id.clone()?;
        self.stage = Stage::Ready;
        let prompt = prompt.filter(|_| !self.unwanted);
        let prompted = prompt.is_some();
        let out = match prompt {
            Some((turn, text)) => self.send(text, &[], turn, now).ok()?.1,
            None => {
                let mut out = SessionOutput::default();
                self.settle_state();
                self.refresh(now, &mut out);
                out
            }
        };
        Some((thread, prompted, out))
    }

    fn fatal(&self) -> bool {
        self.fatal
    }

    fn fatal_why(&self) -> Option<&'static str> {
        (self.uninvited >= MAX_UNINVITED)
            .then_some("Codex が、使わないはずの確認や質問を繰り返した")
    }

    fn set_generation(&mut self, generation: LaunchGeneration) {
        self.bindings = ApprovalBindings::new(self.session.id.clone(), generation);
    }

    fn route(&self) -> ExecutorRoute {
        ExecutorRoute::CodexAppServer
    }

    fn answer_approval(
        &mut self,
        answer: &ApprovalAnswer,
        now: Timestamp,
    ) -> Result<ApprovalAnswerPlan, ApprovalAnswerSessionError> {
        // 経路 → セッション／世代 → 要求 ID → 指紋 → 既消費。
        let binding = self
            .bindings
            .admit(
                answer.route == ExecutorRoute::CodexAppServer,
                &answer.session,
                answer.generation,
                &answer.request_id,
                &answer.fingerprint,
            )
            .map_err(admit_to_answer)?
            .clone();
        // 組立て時の期限。返信は作らず、照合済みの元 ID は消費する。
        if now >= answer.deadline {
            self.bindings.consume(&answer.request_id);
            let target = self.target(binding.turn.clone());
            return Err(ApprovalAnswerSessionError::DeadlineElapsed { target });
        }
        // 組立て可能性と返信型の検査（消費前）。
        if self.faults.adapter_failure {
            return Err(ApprovalAnswerSessionError::AdapterFailure);
        }
        enum Reply {
            Decision(Decision),
            Unrepresentable,
        }
        let reply = match answer.choice {
            ApprovalChoice::AllowOnce => {
                // 検査の後に止めたターンが、また今のターンに戻っていることもあるので、止めた回数でも見る。
                let asked = answer.stamp.as_ref();
                let stopped = asked.is_some_and(|stamp| stamp.0 != self.stop_count);
                let open = !stopped && self.choices(&binding).contains(&ApprovalChoice::AllowOnce);
                let Some(pass) = self.accept_pass().filter(|_| open) else {
                    // 保存する前の検査のあとに、範囲の外になった。人の確定は残し、返信は作らない（A7）。
                    self.bindings.consume(&answer.request_id);
                    let output = self.close_request(&answer.request_id, now);
                    let target = self.target(binding.turn);
                    return Ok(ApprovalAnswerPlan::AbortBeforeReply { output, target });
                };
                Reply::Decision(Decision::Accept(pass))
            }
            ApprovalChoice::Deny if binding.decline_representable => {
                Reply::Decision(Decision::Decline)
            }
            ApprovalChoice::Deny if binding.cancel_representable => {
                Reply::Decision(Decision::Cancel)
            }
            ApprovalChoice::Cancel if binding.cancel_representable => {
                Reply::Decision(Decision::Cancel)
            }
            // 取消と同じ効果が確認済みの拒否があれば元 ID へ返す。
            ApprovalChoice::Cancel if binding.decline_representable => {
                Reply::Decision(Decision::Decline)
            }
            _ => Reply::Unrepresentable,
        };
        let consumed = self
            .bindings
            .consume(&answer.request_id)
            .ok_or(ApprovalAnswerSessionError::RpcBindingMissing)?;
        let allow = (answer.choice == ApprovalChoice::AllowOnce).then(|| ScopeStamp {
            generation: self.bindings.generation(),
            thread: self.thread_id.clone(),
            turn: consumed.turn.clone(),
            item: consumed.reopen.as_ref().map(|reopen| {
                let version = self.patch_versions.get(&reopen.item_id).copied();
                (reopen.item_id.clone(), version.unwrap_or(0))
            }),
        });
        if !matches!(reply, Reply::Unrepresentable) {
            self.arm(&answer.request_id, allow, &consumed.rpc_id);
        }
        let output = self.close_request(&answer.request_id, now);
        match reply {
            Reply::Decision(decision) => {
                let frame = rpc_reply(&consumed.rpc_id, decision);
                let target = self.target(consumed.turn);
                Ok(ApprovalAnswerPlan::Reply {
                    output,
                    frame,
                    target,
                })
            }
            Reply::Unrepresentable => Ok(ApprovalAnswerPlan::Interrupt {
                output,
                cause: CancelUnrepresentable::CancelUnrepresentable,
                target: self.target(consumed.turn),
            }),
        }
    }

    fn expire_approval(
        &mut self,
        expiry: &ApprovalExpiry,
        now: Timestamp,
    ) -> Result<ExpiryPlan, ExpireApprovalErrorKind> {
        // 入口は人回答側と同じ順序。期限到達は呼出しの前提なので、人回答の「期限後は許可を送らない」検査は流用しない。
        let binding = self
            .bindings
            .admit(
                expiry.route == ExecutorRoute::CodexAppServer,
                &expiry.session,
                expiry.generation,
                &expiry.request_id,
                &expiry.fingerprint,
            )
            .map_err(admit_to_expire)?
            .clone();
        if self.faults.adapter_failure {
            return Err(ExpireApprovalErrorKind::AdapterFailure);
        }
        let consumed = self
            .bindings
            .consume(&expiry.request_id)
            .ok_or(ExpireApprovalErrorKind::RpcBindingMissing)?;
        let output = self.close_request(&expiry.request_id, now);
        if binding.decline_representable {
            self.arm(&expiry.request_id, None, &consumed.rpc_id);
            let frame = rpc_reply(&consumed.rpc_id, Decision::Decline);
            let target = self.target(consumed.turn);
            Ok(ExpiryPlan::Decline {
                output,
                frame,
                target,
            })
        } else {
            Ok(ExpiryPlan::Interrupt {
                output,
                cause: DeclineUnrepresentable::DeclineUnrepresentable,
                target: self.target(consumed.turn),
            })
        }
    }

    fn stop_count(&self) -> u64 {
        self.stop_count
    }

    fn close_request(&mut self, request_id: &str, now: Timestamp) -> SessionOutput {
        self.cards.remove(request_id);
        let mut out = SessionOutput {
            closed_requests: vec![request_id.to_string()],
            ..SessionOutput::default()
        };
        self.settle_state();
        self.refresh(now, &mut out);
        out
    }

    fn begin_send(
        &mut self,
        request_id: &str,
        deadline: Option<Timestamp>,
        now: Timestamp,
    ) -> BeginSend {
        if !self.armed(request_id) {
            return BeginSend::Revoked;
        }
        // 終わる途中（契約に合わない行を読んだあとも）は、子が動いていても出さない。
        let in_scope = self.exited.is_none()
            && self.tickets[request_id]
                .allow
                .as_ref()
                .is_none_or(|stamp| self.still_in_scope(stamp));
        let begin = if !in_scope {
            BeginSend::Revoked
        } else if deadline.is_some_and(|deadline| now >= deadline) {
            BeginSend::Deadline
        } else {
            BeginSend::Go
        };
        match self.tickets.get_mut(request_id) {
            Some(ticket) if begin == BeginSend::Go => ticket.state = TicketState::Sending,
            _ => drop(self.tickets.remove(request_id)),
        }
        begin
    }

    fn finish_send(&mut self, request_id: &str) {
        let Some(mut ticket) = self.tickets.remove(request_id) else {
            return;
        };
        if ticket.closed {
            self.rpc_to_deck.remove(&ticket.rpc);
        }
        // 書いた許可は、差分が変わったときに今のターンを止めるため、そのターンの間だけ覚えておく。
        let of_this_turn = |stamp: &ScopeStamp| stamp.turn == self.current_turn;
        if ticket.allow.as_ref().is_some_and(of_this_turn) {
            ticket.state = TicketState::Done;
            self.tickets.insert(request_id.to_string(), ticket);
        }
    }

    fn revoke_send(&mut self, request_id: &str) {
        if self.armed(request_id) {
            self.tickets.remove(request_id);
        }
    }

    fn nothing_to_recover(
        &self,
        request_id: &str,
        target: &RecoveryTarget,
        stopping: bool,
    ) -> bool {
        if self.exited.is_some()
            || target.generation != self.bindings.generation()
            || target.session_id != self.session.id
        {
            return false;
        }
        let over = |turn: &ProviderTurnId| self.completed_turns.contains(&turn.0);
        target.turn_id.as_ref().is_some_and(over)
            || (!stopping && self.bindings.is_withdrawn(request_id))
    }

    fn validate_approval(
        &self,
        answer: &ApprovalAnswer,
        now: Timestamp,
    ) -> Result<(), ApprovalValidationError> {
        let binding = self
            .bindings
            .admit(
                answer.route == ExecutorRoute::CodexAppServer,
                &answer.session,
                answer.generation,
                &answer.request_id,
                &answer.fingerprint,
            )
            .map_err(admit_to_validation)?;
        if now >= answer.deadline {
            return Err(ApprovalValidationError::DeadlineElapsed);
        }
        if !self.choices(binding).contains(&answer.choice) {
            return Err(ApprovalValidationError::ResponseNotAllowed);
        }
        Ok(())
    }

    fn approval_choices(&self, request_id: &str) -> Vec<ApprovalChoice> {
        let binding = self.bindings.pending(request_id);
        binding.map_or_else(Vec::new, |binding| self.choices(binding))
    }

    fn recovery_target(&self) -> Option<RecoveryTarget> {
        Some(self.target(self.current_turn.clone()))
    }

    fn open_approvals(&self) -> Vec<String> {
        self.bindings.pending_ids()
    }

    fn approval_fingerprint(&self, request_id: &str) -> Option<String> {
        self.bindings.fingerprint_of(request_id)
    }

    fn consumed_stamps(&self) -> usize {
        self.bindings.consumed_len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 長すぎるわけは、語の途中で切らない（トークンの切れ端は、伏字が効かない）。
    #[test]
    fn a_long_reason_is_cut_between_words() {
        let line = |message: String| error_line(Some(&json!({ "message": message })));
        let head = "a".repeat(4_090);
        assert_eq!(line(format!("{head}  ghp_0123456789")), head);
        assert_eq!(line(format!("{head}\n b")), format!("{head} b"));
        assert_eq!(line("a".repeat(4_097)), "");
    }

    fn ww(extra: Value) -> Value {
        let mut policy = json!({
            "type": "workspaceWrite", "networkAccess": false, "writableRoots": ["/work/a"],
            "excludeSlashTmp": true, "excludeTmpdirEnvVar": true,
        });
        for (key, value) in extra.as_object().unwrap() {
            if value.is_null() {
                policy.as_object_mut().unwrap().remove(key);
            } else {
                policy[key] = value.clone();
            }
        }
        policy
    }

    #[test]
    fn workspace_write_requires_both_temp_exclusions_and_in_workspace_roots() {
        let cwd = Path::new("/work");
        let mode = SandboxMode::WorkspaceWrite;
        assert!(sandbox_effective_ok(&ww(json!({})), mode, cwd));
        for bad in [
            json!({ "excludeSlashTmp": null }),
            json!({ "excludeTmpdirEnvVar": null }),
            json!({ "excludeSlashTmp": false }),
            json!({ "excludeTmpdirEnvVar": false }),
            json!({ "excludeSlashTmp": "true" }),
            json!({ "excludeTmpdirEnvVar": 1 }),
            json!({ "networkAccess": true }),
            json!({ "writableRoots": ["/etc"] }),
            json!({ "writableRoots": null }),
        ] {
            assert!(!sandbox_effective_ok(&ww(bad.clone()), mode, cwd), "{bad}");
        }
    }

    #[test]
    fn patch_allow_is_unsupported_but_the_scope_check_still_rejects_bad_changes() {
        const { assert!(!PATCH_ALLOW_SUPPORTED) }; // 0.177.4 ではパッチの Allow を出せない
        let cwd = Path::new("/work");
        let one = |change: Value| parse_file_changes(Some(&json!([change])), cwd);
        let ok = json!({ "path": "src/a.rs", "kind": { "type": "update", "move_path": null }, "diff": "-a\n+b" });
        assert!(changes_in_scope(&one(ok.clone()), true));
        assert!(
            !changes_in_scope(&one(ok.clone()), false),
            "grantRoot が境界外"
        );
        assert!(!changes_in_scope(&[], true), "空は不可");
        for bad in [
            json!({ "path": "src/a.rs", "kind": { "type": "update", "move_path": "../x.rs" }, "diff": "-a" }),
            json!({ "path": "src/a.rs", "kind": { "type": "update", "move_path": 5 }, "diff": "-a" }),
            json!({ "path": "src/a.rs", "kind": { "type": "update", "move_path": null }, "diff": "" }),
            json!({ "path": "src/a.rs", "diff": "-a" }),
            json!({ "path": "src/a.rs", "kind": { "type": "weird" }, "diff": "-a" }),
        ] {
            assert!(!changes_in_scope(&one(bad.clone()), true), "{bad}");
        }
        let mixed = parse_file_changes(Some(&json!([ok, { "diff": "-a" }])), cwd);
        assert!(!changes_in_scope(&mixed, true), "欠落した1件を飛ばさない");
    }

    /// 差分が変わったときの、旧版の許可。まだ書いていなければ失効だけ。もう書き始めたなら今のターンを止める（1回だけ）。
    /// 差分の許可は今は出せないので、券を直接作る。
    #[test]
    fn a_changed_patch_revokes_an_unsent_allow_and_stops_the_turn_of_a_sent_one() {
        for (state, stops) in [
            (TicketState::Armed, 0),
            (TicketState::Sending, 1),
            (TicketState::Done, 1),
        ] {
            let mut session = CodexSession::new(
                &LaunchSpec::work("/work"),
                SessionId("s".into()),
                HostId("h".into()),
                0,
                &CodexProfile::default(),
                None,
                CodexFaults::default(),
            );
            session.thread_id = Some("th".into());
            session.begin_turn("tu");
            session.turn_started = true;
            let change = |diff: &str| json!([{ "path": "a", "kind": { "type": "update", "move_path": null }, "diff": diff }]);
            let now = Timestamp::from_unix_secs(1).unwrap();
            let mut out = SessionOutput::default();
            session.update_file_item("i", Some(&change("-a")), now, &mut out);
            let stamp = ScopeStamp {
                generation: session.bindings.generation(),
                thread: session.thread_id.clone(),
                turn: session.current_turn.clone(),
                item: Some(("i".into(), 1)),
            };
            session.arm("r", Some(stamp), &RpcId::Number(1));
            if state != TicketState::Armed {
                assert_eq!(session.begin_send("r", None, now), BeginSend::Go);
            }
            if state == TicketState::Done {
                session.finish_send("r");
            }
            // 同じ内容の知らせでは、何も起きない。
            session.update_file_item("i", Some(&change("-a")), now, &mut out);
            assert!(out.replies.is_empty(), "{state:?}");
            for diff in ["-b", "-c"] {
                session.update_file_item("i", Some(&change(diff)), now, &mut out);
            }
            assert_eq!(out.replies.len(), stops, "{state:?}");
            assert_eq!(session.begin_send("r", None, now), BeginSend::Revoked);
            session.finish_send("r");
            assert!(session.tickets.is_empty(), "{state:?}");
        }
    }

    #[test]
    fn effective_cwd_must_be_the_requested_absolute_path() {
        let cwd = Path::new("/work");
        assert!(effective_cwd_ok(Some(&json!("/work")), cwd));
        for bad in [
            json!("/work/sub"),
            json!("/other"),
            json!("work"),
            json!(7),
            Value::Null,
        ] {
            assert!(!effective_cwd_ok(Some(&bad), cwd), "{bad}");
        }
        assert!(!effective_cwd_ok(None, cwd));
    }

    #[test]
    fn the_copy_is_read_as_the_work_folder() {
        let (copy, work) = (
            Path::new("/w/.deck-codex/a/tree"),
            Path::new("/w/o/r/issue-1"),
        );
        let text = "rm /w/.deck-codex/a/tree/x /w/.deck-codex/a/tree /w/.deck-codex/a/tree-2/y";
        assert_eq!(
            read_as(text, copy, work),
            "rm /w/o/r/issue-1/x /w/o/r/issue-1 /w/.deck-codex/a/tree-2/y"
        );
        assert_eq!(read_as(text, copy, copy), text);
    }
}
