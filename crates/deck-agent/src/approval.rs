//! 承認の回答と期限処理の型、保留束縛と消費済み印の表（#90 設計 v2.9 §3.1・§3.3）。
//!
//! Codex の承認は、人の回答（[`AgentRuntime::answer_approval`](crate::AgentRuntime::answer_approval)）と
//! 期限処理（[`AgentRuntime::expire_approval`](crate::AgentRuntime::expire_approval)）が、同じ Deck 要求 ID
//! について一つの終端しか取れない。そのために両経路は [`ApprovalBindings`] という**同じ表**を使い、
//! 元の RPC ID を取り出す一回の操作で保留束縛を消費済み印に置き換える。
//!
//! 既存の [`crate::PermissionDecision`]（Claude 互換の `answer_permission`）は変えない。

use deck_api::{SessionId, Timestamp};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;

/// 起動世代：起動ごとに新しく作る UUID。大小は比べない。旧世代の回答は新世代に届かない。
///
/// 数え上げる番号にすると、サービスを起動し直したときに同じ値がまた出て、前の起動の判断待ちと要求 ID が重なる。
/// 停止ポートの実行世代（数値）とは別のもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LaunchGeneration(pub u128);

impl LaunchGeneration {
    /// 小文字の UUID だけを読む。保存した文字列とそのまま比べられるように、ほかの書き方は受けない。
    pub fn parse(text: &str) -> Option<Self> {
        let hex: String = text.split('-').collect();
        let generation = Self(u128::from_str_radix(&hex, 16).ok()?);
        (generation.to_string() == text).then_some(generation)
    }
}

impl fmt::Display for LaunchGeneration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hex = format!("{:032x}", self.0);
        let parts = [
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..],
        ];
        f.write_str(&parts.join("-"))
    }
}

/// provider（Codex）の turn ID。元の世代で確認できたものだけを持つ。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderTurnId(pub String);

/// セッションを動かす経路。保存済みの `executor_route` から deck-service が渡す（クライアント入力ではない）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ExecutorRoute {
    /// 既存の Claude（`answer_permission`）。
    #[default]
    ClaudeCode,
    /// Codex app-server（`answer_approval` / `expire_approval`）。
    CodexAppServer,
}

impl ExecutorRoute {
    /// 保存する名前。
    pub fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude_code",
            Self::CodexAppServer => "codex",
        }
    }

    /// 知らない名前は `None`。
    pub fn parse(name: &str) -> Option<Self> {
        [Self::ClaudeCode, Self::CodexAppServer]
            .into_iter()
            .find(|route| route.name() == name)
    }
}

/// 人が選べる決定（単発のみ）。編集付き許可・継続許可は Claude だけの能力で、ここには無い。画面から届く答えの型と
/// 同じもの。
pub use deck_api::ApprovalChoice;

/// 人の回答。判断者・時刻・セッションはサーバーが確定する（クライアント入力を信頼しない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalAnswer {
    pub route: ExecutorRoute,
    pub session: SessionId,
    pub generation: LaunchGeneration,
    pub request_id: String,
    pub fingerprint: String,
    pub decided_by: String,
    pub decided_at: Timestamp,
    pub choice: ApprovalChoice,
    /// 保存済みの人の承認期限。組立て時とwriter直前の検査に使う。
    pub deadline: Timestamp,
    /// 保存の前の検査の証票。検査の後に「止める」を受けていれば、許可を送らない。保存を挟む呼び出しでは必ず入れる
    /// （`None` は、保存を挟まないときだけ）。
    pub stamp: Option<ApprovalStamp>,
}

/// 保存の前の検査（[`crate::ApprovalSender::validate`]）を通った印。検査の時に、「止める」を何回受けていたか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalStamp(pub(crate) u64);

/// 期限処理の入力。deck-service 内部専用で、判断者や許可・拒否の選択は持たない。
/// 原因は常に `deadline_elapsed`（呼出し原因であり、送達原因ではない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalExpiry {
    pub route: ExecutorRoute,
    pub session: SessionId,
    pub generation: LaunchGeneration,
    pub request_id: String,
    pub fingerprint: String,
    pub deadline: Timestamp,
    pub expired_at: Timestamp,
}

/// 回収の状態（人回答・期限の両方で同じ型）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalRecovery {
    /// このエラー／結果では回収を開始していない（健全性の証明ではない）。
    NotNeeded,
    InterruptRequested,
    Reaping,
    AlreadyGone,
}

/// 元世代の回収の対象。呼出し元の申告では作らず、保存済みの勝者と内部の元世代束縛から得る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryTarget {
    pub session_id: SessionId,
    pub generation: LaunchGeneration,
    pub turn_id: Option<ProviderTurnId>,
}

// ---- 人回答側 ---------------------------------------------------------------------------

/// 人回答の上位エラーの kind（§3.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalAnswerErrorKind {
    RpcBindingMissing,
    StaleGeneration,
    FingerprintMismatch,
    WrongRoute,
    AlreadyConsumed,
    AdapterFailure,
}

/// 人回答の入口失敗。当該呼出しは ID 未消費・承認フレーム0件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovalAnswerError {
    pub kind: ApprovalAnswerErrorKind,
    pub recovery: ApprovalRecovery,
}

impl ApprovalAnswerError {
    pub fn not_needed(kind: ApprovalAnswerErrorKind) -> Self {
        Self {
            kind,
            recovery: ApprovalRecovery::NotNeeded,
        }
    }
}

/// `ExecutorSession::answer_approval` の内部エラー（列挙はこの7つのみ）。送り口（[`crate::ApprovalSender`]）が上位へ
/// 写像する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalAnswerSessionError {
    WrongRoute,
    StaleGeneration,
    FingerprintMismatch,
    AlreadyConsumed,
    RpcBindingMissing,
    /// 照合後・期限前・消費前の内部変換・返信構築の失敗。仕様上の取消表現不能は計画 `Interrupt`。
    AdapterFailure,
    /// 正しい保留束縛を完全に照合した後、組立て時に `now >= deadline`。返信は作らず元 ID は消費済み。
    DeadlineElapsed {
        target: RecoveryTarget,
    },
}

/// 取消を返信で表せない場合の原因（人回答側の計画 `Interrupt` の cause）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelUnrepresentable {
    CancelUnrepresentable,
}

/// `ExecutorSession::answer_approval` の成功値。
#[derive(Debug)]
pub enum ApprovalAnswerPlan {
    /// 元 ID への返信1件。`target` は承認の束縛が指す元の世代・ターン（送信後に今のターンから取り直さない）。
    /// `frame` は、[`crate::ExecutorSession::begin_send`] が許したときだけ書く。`output` の行とは別に扱う。
    Reply {
        output: crate::SessionOutput,
        frame: String,
        target: RecoveryTarget,
    },
    /// 取消・拒否のどちらも表せない。承認 `replies` は空。中断の発行はランタイムのみ。
    Interrupt {
        output: crate::SessionOutput,
        cause: CancelUnrepresentable,
        target: RecoveryTarget,
    },
    /// 人の許可を確定したあとに、出してよい範囲の外になっていた（A7）。元の ID は消費済み。`replies` は空。
    AbortBeforeReply {
        output: crate::SessionOutput,
        target: RecoveryTarget,
    },
}

/// 答えを保存する前の検査（[`crate::ExecutorSession::validate_approval`]）で断った理由。どれも、状態を変えず、
/// 中断も回収も始めない（#90 設計 追補A）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalValidationError {
    WrongRoute,
    StaleGeneration,
    FingerprintMismatch,
    AlreadyConsumed,
    RpcBindingMissing,
    /// 期限ちょうどから。選べる答えは見ない。
    DeadlineElapsed,
    /// いま選べる答えではない。ほかの答えは選べる。
    ResponseNotAllowed,
    /// 混んでいて、決めた時間のうちに調べられなかった。答えは変わらず選べる。
    Unavailable,
}

/// 送達の状態（人回答側 A1〜A7）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerDelivery {
    /// 対象フレーム全体の書込み完了。受理・適用は保証しない。
    Written,
    /// この承認返信が未発行・0バイトと確定。
    NotSent,
    /// 承認が届き、操作が始まった可能性も残る。
    Unknown,
}

/// 人回答側の送達原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerCause {
    None,
    DeadlineAtAssembly,
    DeadlineAtWriter,
    WriterRejected,
    CancelUnrepresentable,
    DeliveryUncertain,
    /// A7：確定したあと、返信を組み立てる前に、許可の範囲の外になっていた。
    ScopeRevokedAtAssembly,
}

/// 人回答側の結果。許容される組合せは §3.1 の表 A1〜A7 のみ（[`ApprovalAnswerOutcome::new`] が検査する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovalAnswerOutcome {
    pub delivery: AnswerDelivery,
    pub cause: AnswerCause,
    pub recovery: ApprovalRecovery,
}

impl ApprovalAnswerOutcome {
    /// 表に無い組合せは作らない。
    pub fn new(
        delivery: AnswerDelivery,
        cause: AnswerCause,
        recovery: ApprovalRecovery,
    ) -> Option<Self> {
        use AnswerCause as C;
        use AnswerDelivery as D;
        use ApprovalRecovery as R;
        let ok = match (delivery, cause) {
            (D::Written, C::None) => recovery == R::NotNeeded,
            (
                D::NotSent,
                C::DeadlineAtAssembly
                | C::DeadlineAtWriter
                | C::WriterRejected
                | C::CancelUnrepresentable
                | C::ScopeRevokedAtAssembly,
            ) => true,
            (D::Unknown, C::DeliveryUncertain) => {
                matches!(recovery, R::Reaping | R::AlreadyGone)
            }
            _ => false,
        };
        ok.then_some(Self {
            delivery,
            cause,
            recovery,
        })
    }
}

// ---- 期限側 -----------------------------------------------------------------------------

/// 期限側のエラー kind。人回答側と同じ6値（一致する印があるときは必ず `AlreadyConsumed`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpireApprovalErrorKind {
    RpcBindingMissing,
    StaleGeneration,
    FingerprintMismatch,
    WrongRoute,
    AlreadyConsumed,
    /// 期限側 `adapter_failure` は人回答側と同じ限定：照合後・消費前の変換・構築失敗に限り、計画 `Interrupt`（拒否を表せない）とは別（#90 設計 v2.9 §3.3）。
    AdapterFailure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpireApprovalError {
    pub kind: ExpireApprovalErrorKind,
    pub recovery: ApprovalRecovery,
}

impl ExpireApprovalError {
    pub fn not_needed(kind: ExpireApprovalErrorKind) -> Self {
        Self {
            kind,
            recovery: ApprovalRecovery::NotNeeded,
        }
    }
}

/// 拒否を表せないときの期限側の原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclineUnrepresentable {
    DeclineUnrepresentable,
}

/// `ExecutorSession::expire_approval` の成功値。
#[derive(Debug)]
pub enum ExpiryPlan {
    /// 元 ID への拒否1件。`target` は承認の束縛が指す元の世代・ターン。`frame` は [`ApprovalAnswerPlan::Reply`] と同じ。
    Decline {
        output: crate::SessionOutput,
        frame: String,
        target: RecoveryTarget,
    },
    /// 拒否を表せない。`replies` は空。
    Interrupt {
        output: crate::SessionOutput,
        cause: DeclineUnrepresentable,
        target: RecoveryTarget,
    },
}

/// `Decline` ↔ `decline`、`Interrupt { decline_unrepresentable }` ↔ `interrupt_unrepresentable`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpiryPlanKind {
    Decline,
    InterruptUnrepresentable,
}

/// 期限側の送達原因（5行に限定）。`deadline_elapsed` は呼出し原因で、ここには含めない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpiryDeliveryCause {
    None,
    WriterRejected,
    ZeroByteWriteFailure,
    DeliveryUncertain,
    DeclineUnrepresentable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovalExpiryOutcome {
    pub plan: ExpiryPlanKind,
    pub approval_delivery: AnswerDelivery,
    pub cause: ExpiryDeliveryCause,
    pub recovery: ApprovalRecovery,
}

impl ApprovalExpiryOutcome {
    /// §3.3 手順3の5行以外は作らない。
    pub fn new(
        plan: ExpiryPlanKind,
        approval_delivery: AnswerDelivery,
        cause: ExpiryDeliveryCause,
        recovery: ApprovalRecovery,
    ) -> Option<Self> {
        use AnswerDelivery as D;
        use ApprovalRecovery as R;
        use ExpiryDeliveryCause as C;
        use ExpiryPlanKind as P;
        let ok = match (plan, approval_delivery, cause) {
            (P::Decline, D::Written, C::None) => recovery == R::NotNeeded,
            (P::Decline, D::NotSent, C::WriterRejected)
            | (P::InterruptUnrepresentable, D::NotSent, C::DeclineUnrepresentable) => true,
            (P::Decline, D::NotSent, C::ZeroByteWriteFailure)
            | (P::Decline, D::Unknown, C::DeliveryUncertain) => {
                matches!(recovery, R::Reaping | R::AlreadyGone)
            }
            _ => false,
        };
        ok.then_some(Self {
            plan,
            approval_delivery,
            cause,
            recovery,
        })
    }
}

// ---- 保留束縛と消費済み印 ---------------------------------------------------------------

/// 承認要求の種類（Codex の別々の server 要求）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalMethod {
    CommandExecution,
    FileChange,
}

/// JSON-RPC の要求 ID。数値と文字列の型を保持する（`1` と `"1"` は別物）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RpcId {
    Number(i64),
    Text(String),
}

impl RpcId {
    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Number(n) => n.as_i64().map(Self::Number),
            Value::String(s) => Some(Self::Text(s.clone())),
            _ => None,
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Number(n) => Value::from(*n),
            Self::Text(s) => Value::from(s.clone()),
        }
    }
}

/// 保留中の承認。RPC ID と provider ID は ExecutorSession 内部だけで持つ（UI へは渡さない）。
#[derive(Debug, Clone)]
pub(crate) struct PendingBinding {
    pub rpc_id: RpcId,
    pub turn: Option<ProviderTurnId>,
    pub fingerprint: String,
    /// 許可してよい範囲内か（表示でき、許可境界内の単発操作）。範囲外・不明なら許可を返さない。
    pub allow_in_scope: bool,
    /// 取消を表せる要求か（要求の対応値に cancel があるとき）。
    pub cancel_representable: bool,
    /// 拒否を表せる要求か。
    pub decline_representable: bool,
    /// パッチ承認：更新通知（`item/fileChange/patchUpdated`）で旧承認を失効し、最新の内容で出し直すための記録。
    pub reopen: Option<Reopen>,
}

/// パッチ承認の出し直しに必要な、元の要求の情報。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reopen {
    pub item_id: String,
    pub grant_root: Option<String>,
    /// 元の要求の対応値に `accept` があった。
    pub accept_available: bool,
    /// 元の要求が添えた理由。
    pub reason: Option<Value>,
}

/// 消費済み印。セッション・世代・Deck 要求 ID・指紋と元 RPC 束縛の識別だけを持ち、返信本文は持たない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConsumedStamp {
    pub session: SessionId,
    pub generation: LaunchGeneration,
    pub request_id: String,
    pub fingerprint: String,
    pub rpc_id: RpcId,
    /// 消費したあとに、提供元が要求を取り下げた。
    pub withdrawn: bool,
}

/// 印の目安の大きさ（索引込み約256バイト）。件数の警告のしきい値の計算に使う。
pub const STAMP_APPROX_BYTES: usize = 256;
/// 件数がこの値を超えたら警告し、新世代への明示再開を案内する（約2.5 MiB）。
pub const STAMP_WARN_COUNT: usize = 10_000;

/// 照合の結果（人回答・期限で共通）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admit {
    WrongRoute,
    StaleGeneration,
    FingerprintMismatch,
    AlreadyConsumed,
    RpcBindingMissing,
}

/// 1セッション・1世代の保留束縛と消費済み印。人回答と期限処理で同じ表を使う。
///
/// 排他は呼び出し側（セッションの `Mutex`）が与える。`consume` は束縛を取り出して印に置き換える一回の
/// 操作で、読取りから消費までの間に別の経路が割り込めない。
#[derive(Debug)]
pub(crate) struct ApprovalBindings {
    session: SessionId,
    generation: LaunchGeneration,
    pending: HashMap<String, PendingBinding>,
    consumed: HashMap<String, ConsumedStamp>,
    warned: bool,
}

impl ApprovalBindings {
    pub fn new(session: SessionId, generation: LaunchGeneration) -> Self {
        Self {
            session,
            generation,
            pending: HashMap::new(),
            consumed: HashMap::new(),
            warned: false,
        }
    }

    pub fn generation(&self) -> LaunchGeneration {
        self.generation
    }

    /// 保留束縛か消費済み印の操作指紋。deck-service が判断待ちを開いた時点で保存し、回答・期限処理に添える。
    pub fn fingerprint_of(&self, request_id: &str) -> Option<String> {
        self.pending
            .get(request_id)
            .map(|b| b.fingerprint.clone())
            .or_else(|| self.consumed.get(request_id).map(|s| s.fingerprint.clone()))
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn consumed_len(&self) -> usize {
        self.consumed.len()
    }

    /// 同じ Deck 要求 ID の束縛が既にあれば `false`（カードを増やさない）。
    pub fn insert(&mut self, request_id: String, binding: PendingBinding) -> bool {
        if self.pending.contains_key(&request_id) || self.consumed.contains_key(&request_id) {
            return false;
        }
        self.pending.insert(request_id, binding);
        true
    }

    /// 検査順：経路 → セッション／世代 → 要求 ID（保留束縛か消費済み印）→ 指紋 → 既消費。
    /// 成功すると保留束縛を返す。副作用なし。
    pub fn admit(
        &self,
        route_ok: bool,
        session: &SessionId,
        generation: LaunchGeneration,
        request_id: &str,
        fingerprint: &str,
    ) -> Result<&PendingBinding, Admit> {
        if !route_ok {
            return Err(Admit::WrongRoute);
        }
        if session != &self.session || generation != self.generation {
            return Err(Admit::StaleGeneration);
        }
        match (self.pending.get(request_id), self.consumed.get(request_id)) {
            (None, None) => Err(Admit::RpcBindingMissing),
            (Some(binding), _) => {
                if binding.fingerprint != fingerprint {
                    Err(Admit::FingerprintMismatch)
                } else {
                    Ok(binding)
                }
            }
            (None, Some(stamp)) => {
                if stamp.fingerprint != fingerprint {
                    Err(Admit::FingerprintMismatch)
                } else {
                    Err(Admit::AlreadyConsumed)
                }
            }
        }
    }

    /// 保留束縛を取り出し、同じ操作で消費済み印に置き換える。
    pub fn consume(&mut self, request_id: &str) -> Option<PendingBinding> {
        let binding = self.pending.remove(request_id)?;
        self.consumed.insert(
            request_id.to_string(),
            ConsumedStamp {
                session: self.session.clone(),
                generation: self.generation,
                request_id: request_id.to_string(),
                fingerprint: binding.fingerprint.clone(),
                rpc_id: binding.rpc_id.clone(),
                withdrawn: false,
            },
        );
        if self.consumed.len() > STAMP_WARN_COUNT && !self.warned {
            self.warned = true;
            eprintln!(
                "deck-agent: 消費済み印が {} 件を超えた（約{} MiB）。新しい世代への明示再開を検討してほしい",
                STAMP_WARN_COUNT,
                STAMP_WARN_COUNT * STAMP_APPROX_BYTES / (1024 * 1024)
            );
        }
        Some(binding)
    }

    /// 消費した要求を、提供元が取り下げた。
    pub fn withdraw(&mut self, request_id: &str) {
        if let Some(stamp) = self.consumed.get_mut(request_id) {
            stamp.withdrawn = true;
        }
    }

    pub fn is_withdrawn(&self, request_id: &str) -> bool {
        let stamp = self.consumed.get(request_id);
        stamp.is_some_and(|stamp| stamp.withdrawn)
    }

    pub fn pending(&self, request_id: &str) -> Option<&PendingBinding> {
        self.pending.get(request_id)
    }

    /// 世代の失効（EOF・クラッシュ・切断）。保留束縛を全て捨てる。印は世代が生きている間は残す。
    pub fn fail_all_pending(&mut self) -> Vec<String> {
        self.pending.drain().map(|(id, _)| id).collect()
    }

    /// 指定の item に束縛された保留中の承認の Deck 要求 ID。
    pub fn pending_for_item(&self, item_id: &str) -> Vec<String> {
        self.pending
            .iter()
            .filter(|(_, b)| b.reopen.as_ref().is_some_and(|r| r.item_id == item_id))
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn reopen_of(&self, request_id: &str) -> Option<Reopen> {
        self.pending.get(request_id).and_then(|b| b.reopen.clone())
    }

    /// 保留束縛を、消費済み印を残さずに取り除く（旧承認の失効）。以後その ID への回答は束縛なしで拒否される。
    pub fn revoke_pending(&mut self, request_id: &str) -> Option<PendingBinding> {
        self.pending.remove(request_id)
    }

    pub fn pending_ids(&self) -> Vec<String> {
        self.pending.keys().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sid() -> SessionId {
        SessionId("s1".into())
    }

    fn binding(fp: &str) -> PendingBinding {
        PendingBinding {
            rpc_id: RpcId::Number(7),
            turn: None,
            fingerprint: fp.into(),
            allow_in_scope: true,
            cancel_representable: true,
            decline_representable: true,
            reopen: None,
        }
    }

    /// 人の側の表にある組だけを作れる。後始末が要らない（`NotNeeded`）のは、出さなかったと確定した行だけで、書き込みの
    /// 障害と「届いたか不明」では、必ず回収する。
    #[test]
    fn answer_outcome_accepts_only_table_rows() {
        use AnswerDelivery as D;
        use ApprovalRecovery as R;
        let recoveries = [
            R::NotNeeded,
            R::InterruptRequested,
            R::Reaping,
            R::AlreadyGone,
        ];
        let allowed = |make: &dyn Fn(R) -> bool| recoveries.map(make);
        let (none, any) = ([false; 4], [true; 4]);
        let written = [true, false, false, false];
        let collected = [false, false, true, true];
        for delivery in [D::Written, D::NotSent, D::Unknown] {
            for (cause, by_delivery) in [
                (AnswerCause::None, [written, none, none]),
                (AnswerCause::DeadlineAtAssembly, [none, any, none]),
                (AnswerCause::DeadlineAtWriter, [none, any, none]),
                (AnswerCause::WriterRejected, [none, any, none]),
                (AnswerCause::CancelUnrepresentable, [none, any, none]),
                (AnswerCause::ScopeRevokedAtAssembly, [none, any, none]),
                (AnswerCause::DeliveryUncertain, [none, none, collected]),
            ] {
                let made = |r| ApprovalAnswerOutcome::new(delivery, cause, r).is_some();
                assert_eq!(allowed(&made), by_delivery[delivery as usize], "{cause:?}");
            }
        }
    }

    #[test]
    fn a_generation_is_exactly_one_lower_case_uuid() {
        let text = "0b1e4f7a-0000-4c3d-8e9f-00000000002a";
        let read = LaunchGeneration::parse(text).unwrap();
        assert_eq!(read.to_string(), text);
        for bad in [
            "",
            "42",
            "0b1e4f7a00004c3d8e9f00000000002a",
            "0B1E4F7A-0000-4C3D-8E9F-00000000002A",
            "0b1e4f7a-0000-4c3d-8e9f-00000000002a-",
            "+b1e4f7a-0000-4c3d-8e9f-00000000002a",
        ] {
            assert_eq!(LaunchGeneration::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn expiry_outcome_accepts_only_the_five_rows() {
        use AnswerDelivery as D;
        use ApprovalRecovery as R;
        use ExpiryDeliveryCause as C;
        use ExpiryPlanKind as P;
        let all_rec = [
            R::NotNeeded,
            R::InterruptRequested,
            R::Reaping,
            R::AlreadyGone,
        ];
        let rows = [
            (P::Decline, D::Written, C::None, vec![R::NotNeeded]),
            (P::Decline, D::NotSent, C::WriterRejected, all_rec.to_vec()),
            (
                P::Decline,
                D::NotSent,
                C::ZeroByteWriteFailure,
                vec![R::Reaping, R::AlreadyGone],
            ),
            (
                P::Decline,
                D::Unknown,
                C::DeliveryUncertain,
                vec![R::Reaping, R::AlreadyGone],
            ),
            (
                P::InterruptUnrepresentable,
                D::NotSent,
                C::DeclineUnrepresentable,
                all_rec.to_vec(),
            ),
        ];
        let all_cause = [
            C::None,
            C::WriterRejected,
            C::ZeroByteWriteFailure,
            C::DeliveryUncertain,
            C::DeclineUnrepresentable,
        ];
        let all_del = [D::Written, D::NotSent, D::Unknown];
        let all_plan = [P::Decline, P::InterruptUnrepresentable];
        let mut allowed = 0;
        for plan in all_plan {
            for del in all_del {
                for cause in all_cause {
                    for rec in all_rec {
                        let got = ApprovalExpiryOutcome::new(plan, del, cause, rec).is_some();
                        let want = rows.iter().any(|(p, d, c, rs)| {
                            *p == plan && *d == del && *c == cause && rs.contains(&rec)
                        });
                        assert_eq!(got, want, "{plan:?} {del:?} {cause:?} {rec:?}");
                        allowed += usize::from(got);
                    }
                }
            }
        }
        assert_eq!(allowed, 1 + 4 + 2 + 2 + 4);
    }

    #[test]
    fn admit_order_and_single_consume() {
        let mut table = ApprovalBindings::new(sid(), LaunchGeneration(1));
        assert!(table.insert("r1".into(), binding("fp")));
        assert!(
            !table.insert("r1".into(), binding("fp")),
            "再送でカードを増やさない"
        );
        // 経路 → 世代 → 要求 ID → 指紋 の順
        assert_eq!(
            table
                .admit(false, &sid(), LaunchGeneration(9), "r1", "x")
                .unwrap_err(),
            Admit::WrongRoute
        );
        assert_eq!(
            table
                .admit(true, &sid(), LaunchGeneration(2), "r1", "x")
                .unwrap_err(),
            Admit::StaleGeneration
        );
        assert_eq!(
            table
                .admit(
                    true,
                    &SessionId("other".into()),
                    LaunchGeneration(1),
                    "r1",
                    "fp"
                )
                .unwrap_err(),
            Admit::StaleGeneration
        );
        assert_eq!(
            table
                .admit(true, &sid(), LaunchGeneration(1), "nope", "fp")
                .unwrap_err(),
            Admit::RpcBindingMissing
        );
        assert_eq!(
            table
                .admit(true, &sid(), LaunchGeneration(1), "r1", "bad")
                .unwrap_err(),
            Admit::FingerprintMismatch
        );
        assert!(
            table
                .admit(true, &sid(), LaunchGeneration(1), "r1", "fp")
                .is_ok()
        );
        assert_eq!(table.pending_len(), 1, "admit は副作用なし");
        assert!(table.consume("r1").is_some());
        assert!(table.consume("r1").is_none(), "二度目は消費できない");
        assert_eq!((table.pending_len(), table.consumed_len()), (0, 1));
        assert_eq!(
            table
                .admit(true, &sid(), LaunchGeneration(1), "r1", "fp")
                .unwrap_err(),
            Admit::AlreadyConsumed
        );
        // 印があっても指紋不一致は既消費より先
        assert_eq!(
            table
                .admit(true, &sid(), LaunchGeneration(1), "r1", "bad")
                .unwrap_err(),
            Admit::FingerprintMismatch
        );
        // 印のないIDは束縛喪失
        assert_eq!(
            table
                .admit(true, &sid(), LaunchGeneration(1), "r2", "fp")
                .unwrap_err(),
            Admit::RpcBindingMissing
        );
    }

    #[test]
    fn rpc_id_keeps_number_and_string_distinct() {
        assert_ne!(RpcId::Number(1), RpcId::Text("1".into()));
        assert_eq!(
            RpcId::from_value(&Value::from(1)).unwrap().to_value(),
            Value::from(1)
        );
        assert_eq!(
            RpcId::from_value(&Value::from("1")).unwrap().to_value(),
            Value::from("1")
        );
        assert!(RpcId::from_value(&Value::Null).is_none());
    }

    #[test]
    fn stamps_survive_failing_pending_and_have_no_early_deletion() {
        let mut table = ApprovalBindings::new(sid(), LaunchGeneration(1));
        table.insert("a".into(), binding("fp"));
        table.insert("b".into(), binding("fp"));
        table.consume("a");
        let mut dropped = table.fail_all_pending();
        dropped.sort();
        assert_eq!(dropped, vec!["b".to_string()]);
        assert_eq!(table.consumed_len(), 1);
    }
}
