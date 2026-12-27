//! 注意予算と生成側の背圧（#272、設計 v2.7）の型。
//!
//! - 新規制御の既定は observe（計測と警告のみ）。`enforce` は、企画ごとに、今の上限を確かめて選ぶ（#783）。
//! - 合成の点数は持たない。段は実測の `admission_count`（未解決から始まらない Todo の知らせを除いた数。予約は未接続）と、利用者が決めた発火値・解除値で決まる。
//! - 設定の企画キーは `project: ProjectId`（JSON 文字列）に統一する。`project_id` という別名は受けない。
//! - このファイルの型は `#[typeshare]` を付けない（Web・MCP・CLI・Swift は本 Issue の対象外で、共通の接続契約
//!   だけを JSON Schema と見本で定める）。

use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{ApiErrorKind, IdempotencyKey, ProjectId, Timestamp};

/// 3状態の入力（省略／明示 null／値）。JSON では、欠けた欄が `Absent`、`null` が `Null`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Patch<T> {
    /// 欄がない。既存の値・由来を保つのが原則。
    #[default]
    Absent,
    /// 明示の null。
    Null,
    Value(T),
}

impl<T> Patch<T> {
    pub fn is_absent(&self) -> bool {
        matches!(self, Patch::Absent)
    }

    pub fn is_present(&self) -> bool {
        !self.is_absent()
    }
}

impl<T: Serialize> Serialize for Patch<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            // 欄ごと `skip_serializing_if` で省く。ここに来たら null として書く。
            Patch::Absent | Patch::Null => serializer.serialize_none(),
            Patch::Value(value) => value.serialize(serializer),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Patch<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Option::<T>::deserialize(deserializer)? {
            Some(value) => Patch::Value(value),
            None => Patch::Null,
        })
    }
}

impl<T: JsonSchema> JsonSchema for Patch<T> {
    fn schema_name() -> Cow<'static, str> {
        Option::<T>::schema_name()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        Option::<T>::json_schema(generator)
    }
}

/// 制御の方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// 計測と警告だけ（既定）。
    #[default]
    Observe,
    /// 利用者が企画ごとに選んだときだけ、該当する任意生成を保留する。
    Enforce,
}

/// 段。`L3` が最も強い。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub enum Stage {
    L0,
    L1,
    L2,
    L3,
}

/// 解除値の由来。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseSource {
    /// Deck が `max(0, trigger - 2)` を選んだ。
    Default,
    /// 利用者が数値で指定した。
    Explicit,
}

/// 保存する1段（L1・L2）の設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageConfig {
    pub trigger: u32,
    pub release: Option<u32>,
    pub source: Option<ReleaseSource>,
}

/// 企画ごとの新ポリシーの保存状態（`attention_pressure_policy` の1行）。行がない企画は
/// [`PressureRecord::default`]（世代0の未設定 observe）として読む。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PressureRecord {
    /// 設定世代。新設定・旧設定の行の有無・旧 `hold_limit/daily_target` のどれかが変わったときだけ進む。
    pub generation: u64,
    pub mode: Mode,
    pub l1: Option<StageConfig>,
    pub l2: Option<StageConfig>,
    /// L3 の解除値。再確認待ちや未設定は `None`（L3 の発火値は常に実効旧上限）。
    pub l3_release: Option<u32>,
    pub l3_source: Option<ReleaseSource>,
    pub max_concurrent_auto_generations: Option<u32>,
    /// 旧上限の変更で L3 の解除値を破棄し、明示の再確認を待っている。
    pub needs_hold_limit_confirmation: bool,
    /// この設定を最後に検査した（または互換処理を掛けた）ときの実効旧上限（#272）。確認値の有無によらず、
    /// 成功した PUT と互換処理が書く。前の版が旧上限だけを変えても、今の実効旧上限と食い違えば、新しい版が
    /// 気づいて互換処理を掛けられる。未設定の企画は `None`。設定世代の算定（[`PressureRecord::config`]）と
    /// [`PressureRecord::is_unconfigured`] には含めない。
    pub checked_hold_limit: Option<u32>,
    /// L1 の永続無効印。
    pub blocked_l1: bool,
    /// L2 の永続無効印。
    pub blocked_l2: bool,
    /// 段に入った時刻（ランタイム欄。設定世代を進めない）。L1・L2・L3 の順。
    pub since: [Option<Timestamp>; 3],
}

impl PressureRecord {
    /// 設定として保存している部分（世代とランタイム欄を除く）が未設定の状態と同じか。
    pub fn is_unconfigured(&self) -> bool {
        self.config() == PressureRecord::default().config()
    }

    /// 世代の算定に使う設定部分。ランタイムの `since` と世代自体を含めない。
    pub fn config(&self) -> PressureConfig {
        PressureConfig {
            mode: self.mode,
            l1: self.l1,
            l2: self.l2,
            l3_release: self.l3_release,
            l3_source: self.l3_source,
            max_concurrent_auto_generations: self.max_concurrent_auto_generations,
            needs_hold_limit_confirmation: self.needs_hold_limit_confirmation,
            blocked: [self.blocked_l1, self.blocked_l2],
        }
    }

    /// 無効印のあるL1・L2（L1→L2 の順）。
    pub fn blocked_stages(&self) -> Vec<Stage> {
        let mut blocked = Vec::new();
        if self.blocked_l1 {
            blocked.push(Stage::L1);
        }
        if self.blocked_l2 {
            blocked.push(Stage::L2);
        }
        blocked
    }
}

/// [`PressureRecord::config`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PressureConfig {
    pub mode: Mode,
    pub l1: Option<StageConfig>,
    pub l2: Option<StageConfig>,
    pub l3_release: Option<u32>,
    pub l3_source: Option<ReleaseSource>,
    pub max_concurrent_auto_generations: Option<u32>,
    pub needs_hold_limit_confirmation: bool,
    pub blocked: [bool; 2],
}

/// 設定 API の応答の1段。`trigger` は1以上。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StagePolicy {
    pub trigger: u32,
    pub release_below_or_at: Option<u32>,
    pub release_source: Option<ReleaseSource>,
}

/// 企画の新ポリシー（応答）。L2 の低優先度の境界は固定規則（P3／P4）で、設定欄を持たない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PressurePolicy {
    pub mode: Mode,
    pub l1: Option<StagePolicy>,
    pub l2: Option<StagePolicy>,
    /// `trigger` は常に実効旧上限。設定前・再確認待ちは解除値が null。
    pub l3: StagePolicy,
    pub effective_hold_limit: u32,
    pub daily_target: Option<u32>,
    pub max_concurrent_auto_generations: Option<u32>,
}

/// `GET /v2/attention-pressure/{project}/policy` の応答。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionPressurePolicySnapshot {
    pub project: ProjectId,
    pub config_generation: u64,
    pub policy: PressurePolicy,
    pub needs_hold_limit_confirmation: bool,
    pub blocked_stages: Vec<Stage>,
}

/// `PUT /v2/attention-pressure/{project}/policy` の本文。企画は URI のみ。
///
/// 数値欄は省略／null／値の3状態を区別する。`accept_adjacent_threshold` は省略で false、null は受けない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetPressurePolicyRequest {
    pub mode: Mode,
    pub idempotency_key: IdempotencyKey,
    #[serde(default, skip_serializing_if = "Patch::is_absent")]
    pub l1_trigger: Patch<u32>,
    #[serde(default, skip_serializing_if = "Patch::is_absent")]
    pub l2_trigger: Patch<u32>,
    #[serde(default, skip_serializing_if = "Patch::is_absent")]
    pub l1_release_below_or_at: Patch<u32>,
    #[serde(default, skip_serializing_if = "Patch::is_absent")]
    pub l2_release_below_or_at: Patch<u32>,
    #[serde(default, skip_serializing_if = "Patch::is_absent")]
    pub l3_release_below_or_at: Patch<u32>,
    /// 現在の実効旧上限との照合値。保存値の更新ではない。
    #[serde(default, skip_serializing_if = "Patch::is_absent")]
    pub confirmed_hold_limit: Patch<u32>,
    #[serde(default, skip_serializing_if = "Patch::is_absent")]
    pub max_concurrent_auto_generations: Patch<u32>,
    /// 発火値1の段を enforce にする今回の承認。保存しない。
    #[serde(default)]
    pub accept_adjacent_threshold: bool,
}

impl SetPressurePolicyRequest {
    /// 何も変えない最小の本文。
    pub fn new(mode: Mode, key: &str) -> Self {
        Self {
            mode,
            idempotency_key: IdempotencyKey(key.into()),
            l1_trigger: Patch::Absent,
            l2_trigger: Patch::Absent,
            l1_release_below_or_at: Patch::Absent,
            l2_release_below_or_at: Patch::Absent,
            l3_release_below_or_at: Patch::Absent,
            confirmed_hold_limit: Patch::Absent,
            max_concurrent_auto_generations: Patch::Absent,
            accept_adjacent_threshold: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MetricUnit {
    Count,
    Seconds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MetricQuality {
    Complete,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MetricDataIssue {
    FutureCreatedAt,
}

/// 実測の1つ。欠測は `value = null, quality = unavailable`（0 に丸めない）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MetricReading {
    pub value: Option<u64>,
    pub unit: MetricUnit,
    pub quality: MetricQuality,
    pub data_issue: Option<MetricDataIssue>,
    pub as_of: Option<Timestamp>,
    pub coverage_start: Option<Timestamp>,
    pub coverage_end: Option<Timestamp>,
}

impl MetricReading {
    pub fn complete(value: u64, unit: MetricUnit, as_of: Timestamp) -> Self {
        Self {
            value: Some(value),
            unit,
            quality: MetricQuality::Complete,
            data_issue: None,
            as_of: Some(as_of),
            coverage_start: None,
            coverage_end: None,
        }
    }

    pub fn unavailable(unit: MetricUnit) -> Self {
        Self {
            value: None,
            unit,
            quality: MetricQuality::Unavailable,
            data_issue: None,
            as_of: None,
            coverage_start: None,
            coverage_end: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PressureMetrics {
    pub open_count: MetricReading,
    pub reserved_count: MetricReading,
    pub admission_count: MetricReading,
    pub oldest_open_age_s: MetricReading,
    pub generated_today: MetricReading,
    pub resolved_by_user_today: MetricReading,
    pub active_auto_generations: MetricReading,
    pub day_start: Timestamp,
    pub day_end: Timestamp,
    pub offset_secs: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MetricName {
    OpenCount,
    ReservedCount,
    AdmissionCount,
    OldestOpenAgeS,
    GeneratedToday,
    ResolvedByUserToday,
    ActiveAutoGenerations,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompareOp {
    Gte,
    Lt,
    Lte,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MetricThreshold {
    pub op: CompareOp,
    pub value: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReasonCode {
    QueuePressure,
    LegacyStartHold,
    DailyGuideReached,
    ConcurrencySaturated,
    ResearchManualOff,
    GeneratorNotSupported,
    MeasurementUnavailable,
    HoldLimitChangedReconfirm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReasonScope {
    NewPolicy,
    Legacy,
    Manual,
    Capability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReasonEffect {
    Warn,
    Hold,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseKind {
    Metric,
    Config,
    Recovery,
    Capability,
    Expiry,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseAction {
    DailyResetOrEdit,
    ResearchEnable,
    RevalidateMeasurement,
    VerifyGenerator,
    ReconfirmPolicy,
}

/// 解除条件。プログラムが使うのは構造化欄で、`text` は表示用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseCondition {
    pub kind: ReleaseKind,
    pub metric: Option<MetricName>,
    pub threshold: Option<MetricThreshold>,
    pub action: Option<ReleaseAction>,
    pub expires_at: Option<Timestamp>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PressureReason {
    pub reason_code: ReasonCode,
    pub scope: ReasonScope,
    pub effect: ReasonEffect,
    pub stage: Option<Stage>,
    pub metric: Option<MetricName>,
    pub observed: Option<u64>,
    pub threshold: Option<MetricThreshold>,
    pub since: Option<Timestamp>,
    pub release: ReleaseCondition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GeneratorKind {
    Survey,
    LowPriority,
    NewWork,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GeneratorEffect {
    Allow,
    Held,
    Warn,
    NotSupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GeneratorStatus {
    pub kind: GeneratorKind,
    pub effect: GeneratorEffect,
    pub would_hold: Option<bool>,
    pub reasons: Vec<PressureReason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LegacyHoldStatus {
    pub active: Option<bool>,
    pub reasons: Vec<PressureReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResearchEffect {
    Off,
    Allowed,
    Held,
    NotSupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResearchStatus {
    pub requested: Option<bool>,
    pub effective: ResearchEffect,
}

/// `GET /v2/attention-pressure?project=…` と成功した PUT の応答（v1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionPressureResponse {
    pub schema_version: u16,
    pub project: ProjectId,
    pub config_generation: u64,
    pub observed_at: Timestamp,
    /// 次の復帰巡回の予定時刻。登録がない・不明なら null。
    pub next_check_at: Option<Timestamp>,
    pub policy: PressurePolicy,
    pub active_stage: Stage,
    /// 欠測なら null。
    pub would_stage: Option<Stage>,
    pub metrics: PressureMetrics,
    pub generators: Vec<GeneratorStatus>,
    pub legacy_start_hold: LegacyHoldStatus,
    pub blocked_stages: Vec<Stage>,
    pub research: ResearchStatus,
    pub reasons: Vec<PressureReason>,
}

/// `GET /v2/attention-pressure` の問い合わせ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionPressureQuery {
    pub project: ProjectId,
}

/// 新設定 API の機械判定用の識別子（HTTP 状態と対）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PressureErrorCode {
    InvalidRequest,
    Forbidden,
    ProjectNotFound,
    IdempotencyConflict,
    ConfigGenerationConflict,
    InvalidPressurePolicy,
    IfMatchRequired,
    PressureStoreUnavailable,
}

impl PressureErrorCode {
    pub fn http_status(self) -> u16 {
        match self {
            PressureErrorCode::InvalidRequest => 400,
            PressureErrorCode::Forbidden => 403,
            PressureErrorCode::ProjectNotFound => 404,
            PressureErrorCode::IdempotencyConflict => 409,
            PressureErrorCode::ConfigGenerationConflict => 412,
            PressureErrorCode::InvalidPressurePolicy => 422,
            PressureErrorCode::IfMatchRequired => 428,
            PressureErrorCode::PressureStoreUnavailable => 503,
        }
    }

    /// 既存の失敗の包絡（[`ApiError`](crate::ApiError)）の `kind`。状態と識別子が契約の本体。
    pub fn kind(self) -> ApiErrorKind {
        match self {
            PressureErrorCode::InvalidRequest
            | PressureErrorCode::InvalidPressurePolicy
            | PressureErrorCode::IfMatchRequired => ApiErrorKind::Invalid,
            PressureErrorCode::Forbidden => ApiErrorKind::Forbidden,
            PressureErrorCode::ProjectNotFound => ApiErrorKind::NotFound,
            PressureErrorCode::IdempotencyConflict
            | PressureErrorCode::ConfigGenerationConflict => ApiErrorKind::Conflict,
            PressureErrorCode::PressureStoreUnavailable => ApiErrorKind::Internal,
        }
    }
}

/// 新設定 API の失敗の本文。既存の包絡（`kind`・`message`）に `code` を足す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PressureErrorBody {
    pub kind: ApiErrorKind,
    pub message: String,
    pub code: PressureErrorCode,
}

/// 新設定 API の失敗（service が返す）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PressureFailure {
    pub code: PressureErrorCode,
    pub message: String,
}

impl PressureFailure {
    pub fn new(code: PressureErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn body(&self) -> PressureErrorBody {
        PressureErrorBody {
            kind: self.code.kind(),
            message: self.message.clone(),
            code: self.code,
        }
    }
}

impl std::fmt::Display for PressureFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for PressureFailure {}
