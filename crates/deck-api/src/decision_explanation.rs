//! 判断の説明可能性パック（#246、設計書 v2.9）。
//!
//! 判断を閉じた時点の「提示した内容」と「確定した操作」を、1つの固定したパックとして残す型。
//! パックの正本は deck-store が同じ SQLite のトランザクションで作る。ここは deck-service・deck-store・
//! deck-web・deck-cli が共有する契約の型だけを持つ。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{AnswerRequest, AttentionId, ProjectId, Timestamp};

/// 判断の説明パックの HTTP のパス（[`crate::Route`] には入れず、`deck-service` の `http/decision_explanation.rs` で足す）。
pub mod decision_explanation_paths {
    /// 企画の区分の設定（`GET` → [`crate::DecisionScopeList`]、`PUT` [`crate::SetDecisionScopeRequest`] → 同じ）。
    pub const SCOPES: &str = "/v2/projects/{project}/decision-explanation";
    /// 提示版を保存して返す（`POST`、本文なし → [`crate::DecisionPresentation`]）。
    pub const PRESENTATION: &str = "/v2/attention/{attention}/presentation";
    /// 提示版つきで答える（`POST` [`crate::ExplainedAnswerRequest`] → [`crate::AttentionItem`]）。対象でない
    /// 判断待ちは 409（[`crate::DECISION_NOT_ENROLLED`]）で断る。
    pub const EXPLAINED_ANSWER: &str = "/v2/attention/{attention}/explained-answer";
    /// 判断の説明の照会（`GET` → [`crate::DecisionExplanation`]）。
    pub const EXPLANATION: &str = "/v2/attention/{attention}/explanation";
}

/// 判断待ちが正式パックの対象でないときの 409 の印。提示版を求められたときと、提示版つきの回答が来たとき
/// （提示のあとに区分が OFF になったときを含む）に返す。メッセージの先頭に付く。画面はこれを見て、従来の
/// 回答欄を出す。
pub const DECISION_NOT_ENROLLED: &str = "decision_not_enrolled";
/// 提示版IDのない（旧クライアントの）回答を断る 409 の印。画面は再提示へ誘導する。
pub const DECISION_PRESENTATION_REQUIRED: &str = "decision_presentation_required";
/// 見せた提示版が現行でない（古い版・未知の版・版IDなし）ときの 409 の印。画面は提示し直す。
pub const DECISION_PRESENTATION_STALE: &str = "decision_presentation_stale";

/// 正式パックの本文の版（`schema_version`）。DB の `user_version` とは別。
pub const PACK_SCHEMA_VERSION: u32 = 2;
/// 正式パックの種別（`record_kind`）。
pub const PACK_RECORD_KIND: &str = "decision_explanation";
/// 正規化 JSON の規則の版。規則を変えるときは版を上げ、旧版の検証規則を残す。
pub const CANONICAL_VERSION: u32 = 1;
/// ハッシュ方式。
pub const HASH_ALGORITHM: &str = "sha256";
/// 提示版（表示モデル）の版。
pub const PRESENTATION_MODEL_VERSION: u32 = 1;
/// 初版の有効化許可リストにある、唯一の区分。
pub const SCOPE_ORDINARY_ANSWER: &str = "ordinary_answer_attention";

/// 設定で有効化できる判断の区分（初版は 1 つだけ）。未許可・未知の値は [`DecisionScope::parse`] が断る。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionScope {
    OrdinaryAnswerAttention,
}

impl DecisionScope {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            SCOPE_ORDINARY_ANSWER => Some(Self::OrdinaryAnswerAttention),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OrdinaryAnswerAttention => SCOPE_ORDINARY_ANSWER,
        }
    }
}

/// 区分が今どういう状態か（画面に理由を見せる）。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionScopeState {
    /// 明示有効化され、このビルドも対応している。
    Enabled,
    /// 利用者がまだ有効化していない（または OFF にした）。
    NotEnabled,
    /// 設定は ON だが、このビルドが対応しない（有効化ビルド機能なし）。厳格な強制はしない。
    BuildUnavailable,
}

/// 企画×区分の設定1件（`GET /v2/projects/{project}/decision-explanation`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionScopeSetting {
    pub project: ProjectId,
    pub scope: DecisionScope,
    /// 保存してある設定（ビルドが対応しなくても保存値は見せる）。
    pub enabled: bool,
    /// 同時更新の検査用。有効化世代（`generation`）とは別。
    #[typeshare(serialized_as = "I54")]
    pub revision: i64,
    /// 有効化するたびに進む世代。新規 Open はこの世代で登録され、世代が違う Open は強制しない。
    #[typeshare(serialized_as = "I54")]
    pub generation: i64,
    pub state: DecisionScopeState,
}

/// 区分の有効化・無効化の変更1件。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionScopeChange {
    /// 区分名。許可リストにない値は、変更全体を `422 decision_scope_not_supported` で断る。
    pub scope: String,
    pub enabled: bool,
    /// 読んだときの `revision`。食い違えば `409`。未設定の区分には `0`。
    #[typeshare(serialized_as = "I54")]
    pub expected_revision: i64,
}

/// 有効化・無効化の要求（`PUT /v2/projects/{project}/decision-explanation`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetDecisionScopeRequest {
    pub changes: Vec<DecisionScopeChange>,
}

/// 設定の一覧の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionScopeList {
    pub items: Vec<DecisionScopeSetting>,
}

/// 提示版の選択肢1つ。`key` は表示順と独立した安定キー。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresentedOption {
    pub key: String,
    pub label: String,
}

/// 提示版が見せた判断材料1つ。出所のスタンプを必ず持つ（設計書 §2）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionMaterial {
    pub material_id: String,
    /// 発生元（例：`attention`）。
    pub origin: String,
    /// 種類（例：`premise`、`session`）。
    pub kind: String,
    /// 安定識別子（判断 ID、セッション ID など）。
    pub stable_id: String,
    /// 版／rev。取れないときは `None` にして `version_absent_reason` を書く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_absent_reason: Option<String>,
    /// 取得時刻。取れていない資料に時刻を作らない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<Timestamp>,
    /// 取得・公開の状態（`fetched`／`not_fetched` など）。
    pub status: String,
    /// 提示に使った、伏字済みの要約・抜粋。
    pub excerpt: String,
    /// 抜粋（UTF-8、伏字済み）の SHA-256（16 進）。サービスは渡さず、deck-store が算出する。
    #[serde(default)]
    pub excerpt_hash: String,
}

/// 関係セッションの固定位置。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionRef {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u32>,
}

/// 伏字の置換箇所1つ。元の値や元の位置・長さは持たない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Replacement {
    /// 置換したフィールドのパス（例：`ask`、`options[1]`）。
    pub path: String,
    /// 置換の種類（秘密の名前など）。
    pub kind: String,
    pub marker: String,
}

/// 伏字の記録（設計書 §2 `redaction`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RedactionRecord {
    pub ruleset_id: String,
    pub ruleset_version: u32,
    #[serde(default)]
    pub replacements: Vec<Replacement>,
    /// 欠損として扱った欄。
    #[serde(default)]
    pub missing: Vec<String>,
    /// 切り詰めた欄。
    #[serde(default)]
    pub truncated: Vec<String>,
}

/// サービスが組み立てて deck-store に渡す、提示版の中身。ハッシュは入れない（store が算出する）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionSnapshot {
    pub model_version: u32,
    /// 提示した問い（伏字済み）。
    pub ask: String,
    #[serde(default)]
    pub options: Vec<PresentedOption>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation_basis: Option<String>,
    /// リスク階層（`risk` の文字列）、可逆性、期限、前提の表示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reversibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premise: Option<String>,
    /// 提示できなかった・材料が足りなかった項目の印。
    #[serde(default)]
    pub missing: Vec<String>,
}

/// 保存した提示版（`POST /v2/attention/{id}/presentation` の応答と、パックの元）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionPresentation {
    /// 提示版 ID。確定のときにクライアントが返す。
    pub presentation_id: String,
    pub judgment_id: AttentionId,
    pub project_id: ProjectId,
    pub scope: DecisionScope,
    pub presented_at: Timestamp,
    pub snapshot: DecisionSnapshot,
    #[serde(default)]
    pub materials: Vec<DecisionMaterial>,
    #[serde(default)]
    pub session_refs: Vec<SessionRef>,
    pub redaction: RedactionRecord,
    /// 版付き正規化 JSON の SHA-256。クライアントの値は採用しない（store が算出する）。
    #[serde(default)]
    pub presentation_hash: String,
}

/// 却下・見送りの理由コード。`Other` だけでは足りない（説明が要る）。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionReasonCode {
    InsufficientEvidence,
    RiskTooHigh,
    LowPriority,
    Other,
    /// 機微な事情のため理由は非開示（本人の理由を創作しない）。
    Undisclosed,
}

/// 人が却下・見送りするときの理由。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionReason {
    pub code: DecisionReasonCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl DecisionReason {
    /// 閉じる出来事（`DismissAnswer::reason`）に入れる、伏字済みの1行の理由。コードの名前と説明を並べる。
    pub fn summary(&self) -> String {
        let code = match self.code {
            DecisionReasonCode::InsufficientEvidence => "根拠不足",
            DecisionReasonCode::RiskTooHigh => "リスク過大",
            DecisionReasonCode::LowPriority => "優先度不足",
            DecisionReasonCode::Other => "その他",
            DecisionReasonCode::Undisclosed => "理由は非開示",
        };
        match self
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            Some(text) => format!("{code}: {text}"),
            None => code.to_string(),
        }
    }

    /// 意味のある理由か（`Other` だけは不可）。
    pub fn is_meaningful(&self) -> bool {
        match self.code {
            DecisionReasonCode::Other => self.text.as_deref().is_some_and(|t| !t.trim().is_empty()),
            _ => true,
        }
    }
}

/// 正式パックの対象の判断への答え（`POST /v2/attention/{id}/explained-answer`）。
/// 既存の [`AnswerRequest`] は変えず、見せた提示版と理由を足して送る。旧クライアントが従来の回答の
/// 道で対象の判断に答えると、確定せずに再表示を求める。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExplainedAnswerRequest {
    pub answer: AnswerRequest,
    /// 見せた提示版の ID（`DecisionPresentation::presentation_id`）。
    pub presentation_id: String,
    /// 却下・見送りの理由。人の却下・見送りでは必須。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<DecisionReason>,
}

/// パックの確定の部分（設計書 §2 `resolution`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PackResolution {
    pub resolved_at: Timestamp,
    /// 閉鎖イベント固有の rev。バッチ末尾の rev ではない。
    #[typeshare(serialized_as = "I54")]
    pub event_rev: i64,
    /// 操作者の種別（初版は `user` のみ）。
    pub actor_kind: String,
    /// 認証由来の主体参照。個人を識別できなければ `None`（本人名は推測しない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal_ref: Option<String>,
    /// 選んだ案のキー。
    #[serde(default)]
    pub chosen_keys: Vec<String>,
    /// 操作：`approve`（選択）／`approve_with_edits`（修正して承認＝条件付き承認）／`text`（自由記述）／
    /// `dismiss`（見送り・却下）。
    pub operation: String,
    /// 条件付き承認で添えた修正指示（伏字済み）。`approve_with_edits` のときだけ入る。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<String>,
    /// 自由記述の答え（伏字済み）。`text` のときだけ入る。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<DecisionReason>,
}

/// パックの整合性。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PackIntegrity {
    pub canonical_version: u32,
    pub hash_algorithm: String,
    /// `integrity.content_hash` 自身を除く全欄の正規化 JSON の SHA-256。保存・内部照合用の原本の値で、
    /// 追加伏字をかけた読み出しと、書き出しでは返さない（空で、JSON には出ない）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_hash: String,
    /// 読み出し専用。読み出しで返す本文（現在の伏字方針の追加伏字を当てたあと）の SHA-256 で、書き出し
    /// （export）の返却 JSON には出ない（export の検証は `export_hash` を使う）。`content_hash` は保存した
    /// 原本の値のままで、追加伏字があると返した本文とは一致しない。読み出した本文の検証にはこちらを使う。
    /// 保存した本文には入らない（`integrity.projection_hash` を除いた全欄の正規化 JSON から算出する）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection_hash: Option<String>,
}

/// 確定した正式パック。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionExplanationPack {
    pub schema_version: u32,
    pub record_kind: String,
    pub pack_id: String,
    pub judgment_id: AttentionId,
    pub project_id: ProjectId,
    pub scope: DecisionScope,
    pub presentation_id: String,
    /// 保存した提示版のハッシュ（原本の値）。追加伏字をかけた読み出しでは返さない（空で、JSON には出ない）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub presentation_hash: String,
    pub snapshot: DecisionSnapshot,
    pub resolution: PackResolution,
    pub materials: Vec<DecisionMaterial>,
    pub session_refs: Vec<SessionRef>,
    pub redaction: RedactionRecord,
    pub integrity: PackIntegrity,
}

/// 読み出し時の表示区分（設計書 §6）。初版で③になるのは、既存フィールド（`by_policy`、`Superseded`
/// など）から確認できる場合だけ。セッション終了による閉鎖など、保存済みの原因がないものは④になる。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionRecordClass {
    /// ① 正式パック。
    FormalPack,
    /// ② 旧控え（#655 の JSONL）あり。
    LegacyReceipt,
    /// ③ 旧控え対象外（既存フィールドから確認できた場合だけ）。
    NotEligibleForLegacy,
    /// ④ 旧記録・スナップショットなし（記録なし・対象性未確認）。
    NoRecord,
}

/// 判断の説明の照会結果（`GET /v2/attention/{id}/explanation`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionExplanation {
    pub judgment_id: AttentionId,
    pub class: DecisionRecordClass,
    /// ① のときだけ。照合に成功した本文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<DecisionExplanationPack>,
    /// 照合に失敗した（未知版・ハッシュ不一致）。本文は返さず、再現不能として隔離する。
    #[serde(default)]
    pub unreproducible: bool,
    /// 厳格範囲の閉鎖に保存した原因（`stale_premise`＝前提の期限切れ、`superseded`＝置換 など）。
    /// 閉鎖の原因を保存していない判断では入らない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closure_cause: Option<String>,
    /// 表示に添える注意（旧控えの「提示内容の整合性は未検証」など）。
    #[serde(default)]
    pub notes: Vec<String>,
}

/// 判断の説明パックの書き出し1件（`GET /v2/export` の `decision_explanation_packs`、#207）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExportedDecisionPack {
    pub kind: String,
    pub schema_version: u32,
    pub judgment_id: AttentionId,
    pub pack_id: String,
    pub snapshot: DecisionSnapshot,
    pub resolution: PackResolution,
    pub materials: Vec<DecisionMaterial>,
    pub session_refs: Vec<SessionRef>,
    pub redaction: RedactionRecord,
    pub integrity: PackIntegrity,
    /// この書き出し1件（`export_hash` 自身を除く全欄）の正規化 JSON の SHA-256。返した JSON から再計算できる。
    /// 保存した原本の `integrity.content_hash` は返さない（この値で検証する）。
    #[serde(default)]
    pub export_hash: String,
}

impl From<DecisionExplanationPack> for ExportedDecisionPack {
    fn from(pack: DecisionExplanationPack) -> Self {
        Self {
            kind: pack.record_kind,
            schema_version: pack.schema_version,
            judgment_id: pack.judgment_id,
            pack_id: pack.pack_id,
            snapshot: pack.snapshot,
            resolution: pack.resolution,
            materials: pack.materials,
            session_refs: pack.session_refs,
            redaction: pack.redaction,
            integrity: pack.integrity,
            export_hash: String::new(),
        }
    }
}

impl DecisionPresentation {
    /// 提示版の選択肢のキーの添字（回答の `indexes` に使う）。提示版にないキーは `None`。
    pub fn option_index(&self, key: &str) -> Option<u32> {
        self.snapshot
            .options
            .iter()
            .position(|option| option.key == key)
            .and_then(|index| u32::try_from(index).ok())
    }
}

impl ExplainedAnswerRequest {
    /// 画面が描いた提示版から、選んだ案のキーで答える要求を作る。提示版の ID をそのまま渡す。
    pub fn choose(
        presentation: &DecisionPresentation,
        keys: &[&str],
        edits: Option<String>,
        idempotency_key: crate::IdempotencyKey,
    ) -> Option<Self> {
        let indexes = keys
            .iter()
            .map(|key| presentation.option_index(key))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            answer: AnswerRequest {
                answer: crate::AttentionAnswer::Choice(crate::ChoiceAnswer {
                    indexes,
                    edits,
                    reason: None,
                }),
                idempotency_key,
                approval: None,
            },
            presentation_id: presentation.presentation_id.clone(),
            reason: None,
        })
    }

    /// 画面が描いた提示版に、文章で答える要求。
    pub fn text(
        presentation: &DecisionPresentation,
        text: String,
        idempotency_key: crate::IdempotencyKey,
    ) -> Self {
        Self {
            answer: AnswerRequest {
                answer: crate::AttentionAnswer::Text(crate::TextAnswer { text }),
                idempotency_key,
                approval: None,
            },
            presentation_id: presentation.presentation_id.clone(),
            reason: None,
        }
    }

    /// 画面が描いた提示版を、理由つきで却下・見送りする要求。
    pub fn dismiss(
        presentation: &DecisionPresentation,
        reason: DecisionReason,
        idempotency_key: crate::IdempotencyKey,
    ) -> Self {
        Self {
            answer: AnswerRequest {
                answer: crate::AttentionAnswer::Dismiss(crate::DismissAnswer { reason: None }),
                idempotency_key,
                approval: None,
            },
            presentation_id: presentation.presentation_id.clone(),
            reason: Some(reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_ordinary_scope_is_allowed() {
        assert_eq!(
            DecisionScope::parse("ordinary_answer_attention"),
            Some(DecisionScope::OrdinaryAnswerAttention)
        );
        for other in [
            "permission",
            "promote",
            "dot_write",
            "overnight",
            "timeout",
            "",
        ] {
            assert_eq!(DecisionScope::parse(other), None, "{other}");
        }
    }

    #[test]
    fn other_alone_is_not_a_meaningful_reason() {
        let other = |text: Option<&str>| DecisionReason {
            code: DecisionReasonCode::Other,
            text: text.map(str::to_string),
        };
        assert!(!other(None).is_meaningful());
        assert!(!other(Some("  ")).is_meaningful());
        assert!(other(Some("費用が合わない")).is_meaningful());
        let undisclosed = DecisionReason {
            code: DecisionReasonCode::Undisclosed,
            text: None,
        };
        assert!(undisclosed.is_meaningful());
    }
}
