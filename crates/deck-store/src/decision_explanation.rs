//! 判断の説明パック（#246、設計書 v2.9）の、保存の窓口に出す型と純粋な計算。
//!
//! 正本は deck-store が同じ SQLite のトランザクションで作る（`sqlite/decision_explanation.rs`）。
//! ここには、書込み口（[`crate::DeckStore::write_with_records`]）に添える型、正規化 JSON とハッシュ、
//! 読み出しの窓口（[`DecisionExplanationStore`]）を置く。

use deck_api::{
    AttentionAnswer, AttentionId, AttentionResolution, AttentionResolved, AttentionStatus,
    DecisionExplanationPack, DecisionPresentation, DecisionReason, DecisionScope, IdempotencyKey,
    ProjectId, Rev, Timestamp,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::StoreError;

/// このビルドが「通常の判断待ち」の区分を有効化できるか（Cargo の `decision_explanation_ordinary_enrollment`）。
/// featureなしでは、設定のONも新規登録も厳格な閉鎖も始めない。既存DBにON行があっても強制しない。
pub const ENROLLMENT_BUILD: bool = cfg!(feature = "decision_explanation_ordinary_enrollment");

/// 閉鎖の原因（`decision_closure_causes.cause` と [`AttentionClosureTag::cause`] の共通の語彙）。
///
/// 初版で保存できるのは、厳格範囲（登録済みの通常 Open）を閉じる、この7つだけ。区分外の原因
/// （`session_ended` など）は後続版の補助記録の候補名で、初版には入れない。`out_of_scope_unclassified`
/// は診断用で、永続化しない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClosureCause {
    UserAnswer,
    UserDismiss,
    Overnight,
    JudgmentTimeout,
    StalePremise,
    Superseded,
    /// 整合性の監査の修復（`repair_integrity`）が閉じたもの。答えの文では見分けず、呼ぶ側が付ける。
    Repair,
}

impl ClosureCause {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserAnswer => "user_answer",
            Self::UserDismiss => "user_dismiss",
            Self::Overnight => "overnight",
            Self::JudgmentTimeout => "judgment_timeout",
            Self::StalePremise => "stale_premise",
            Self::Superseded => "superseded",
            Self::Repair => "repair",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "user_answer" => Self::UserAnswer,
            "user_dismiss" => Self::UserDismiss,
            "overnight" => Self::Overnight,
            "judgment_timeout" => Self::JudgmentTimeout,
            "stale_premise" => Self::StalePremise,
            "superseded" => Self::Superseded,
            "repair" => Self::Repair,
            _ => return None,
        })
    }

    /// 正式パックを作る原因（人の回答と見送りだけ）。
    pub fn needs_pack(self) -> bool {
        matches!(self, Self::UserAnswer | Self::UserDismiss)
    }

    /// 閉じる出来事の形と矛盾しないか。夜間と人の回答は出来事の形が同じなので、区別はパックの有無
    /// （人の回答だけが `Some`）と、サーバー側の発行元が付けた原因で行う。
    pub(crate) fn fits(self, resolved: &AttentionResolved) -> bool {
        match self {
            Self::UserAnswer => {
                resolved.status == AttentionStatus::Answered
                    && resolved.resolution.is_none()
                    && matches!(
                        resolved.answer,
                        Some(AttentionAnswer::Choice(_) | AttentionAnswer::Text(_))
                    )
            }
            Self::UserDismiss => {
                resolved.status == AttentionStatus::Dismissed
                    && resolved.resolution.is_none()
                    && matches!(resolved.answer, Some(AttentionAnswer::Dismiss(_)))
            }
            Self::Overnight | Self::Repair => {
                resolved.resolution.is_none() && resolved.status != AttentionStatus::Open
            }
            Self::JudgmentTimeout => {
                resolved.resolution == Some(AttentionResolution::Expired)
                    && resolved.status != AttentionStatus::Open
            }
            Self::StalePremise | Self::Superseded => {
                resolved.resolution == Some(AttentionResolution::Superseded)
            }
        }
    }
}

/// 閉鎖のタグ。サーバー側の発行元だけが付ける（HTTP／MCP／CLI の入力からは受け付けない）。
/// 厳格範囲の閉鎖だけが対象で、区分外の補助原因は載せない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionClosureTag {
    /// 最終バッチ内の、閉じる出来事の0始まりの添字。
    pub event_index: usize,
    pub judgment_id: AttentionId,
    pub cause: ClosureCause,
}

/// 登録の発行元。初版は `dot_ask` による新規質問だけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnrollmentIssuer {
    DotAsk,
}

impl EnrollmentIssuer {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::DotAsk => "dot_ask",
        }
    }
}

/// 新規 Open の登録。Open を追加するのと同じバッチで渡し、store が同じトランザクションで
/// `decision_scope_enrollments` に入れる（これが唯一の挿入箇所）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionEnrollment {
    /// 最終バッチ内の `AttentionOpened` の添字。
    pub event_index: usize,
    pub judgment_id: AttentionId,
    pub issuer: EnrollmentIssuer,
    pub project: ProjectId,
    pub scope: DecisionScope,
    /// 登録の時点の有効化世代。
    pub generation: i64,
}

/// 正式対象の人の回答・見送りに付ける、パックの材料。原因タグ・rev・ハッシュを代用しない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionPackCommit {
    pub judgment_id: AttentionId,
    pub pack_id: String,
    pub presentation_id: String,
    /// 読んだときの設定の revision。食い違いは保存条件の競合として失敗する。
    pub expected_scope_revision: i64,
    pub project: ProjectId,
    pub scope: DecisionScope,
    /// 認証由来の主体の不透明な参照。個人を識別できなければ `None`。
    pub principal_ref: Option<String>,
    /// `approve`／`approve_with_edits`／`text`／`dismiss`。
    pub operation: String,
    /// 条件付き承認の修正指示（伏字済み）。`approve_with_edits` のときだけ `Some`。
    pub edits: Option<String>,
    /// 自由記述の答え（伏字済み）。`text` のときだけ `Some`。
    pub answer_text: Option<String>,
    /// 伏字済みの理由。却下・見送りでは必須。
    pub reason: Option<DecisionReason>,
    /// 応答の鍵。`StoreWrite.response` の鍵と同じでなければ拒否する。
    pub response_key: IdempotencyKey,
}

/// 企画×区分の設定の保存値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionScopeRow {
    pub project: ProjectId,
    pub scope: DecisionScope,
    pub enabled: bool,
    pub revision: i64,
    pub generation: i64,
    pub updated_at: Timestamp,
}

/// 設定の変更1件（区分、ON/OFF、読んだ revision）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecisionScopeUpdate {
    pub scope: DecisionScope,
    pub enabled: bool,
    pub expected_revision: i64,
}

/// 判断に固定した登録。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionEnrollment {
    pub judgment_id: AttentionId,
    pub project: ProjectId,
    pub scope: DecisionScope,
    pub generation: i64,
    /// 今の設定（ON・同じ世代）とこのビルドで、厳格に強制する範囲か。Open かどうかは見ない。
    pub strict: bool,
}

/// パックの読み出し結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackLookup {
    /// この判断の正式パックはない。
    Missing,
    /// 保存版別の検証器で照合できた本文。
    Verified(Box<DecisionExplanationPack>),
    /// 未知版・ハッシュ不一致。本文はサービスへ渡さない（理由だけ）。
    Unreproducible(String),
}

/// 後日の訂正1件。基底のパックは更新せず、別レコードで足す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionCorrection {
    pub correction_id: String,
    pub pack_id: String,
    /// 訂正の対象にしたパックの `content_hash`。保存済みと違えば断る。
    pub original_hash: String,
    pub corrected_by: String,
    pub reason: String,
    /// 伏字済みの訂正の内容。
    pub content: String,
}

/// 判断の説明の保存。SQLite 以外の保存（`MemoryStore`）は、書込みを断り、読み出しは空を返す。
pub trait DecisionExplanationStore {
    /// 企画の区分の設定（行がなければ空）。
    fn decision_scopes(&self, _project: &ProjectId) -> Result<Vec<DecisionScopeRow>, StoreError> {
        Ok(Vec::new())
    }

    /// 設定を変える。1つのトランザクションで、どれかが食い違えば何も変えない。ONにするときは、
    /// このビルドが対応している（[`ENROLLMENT_BUILD`]）ことを確かめる。
    ///
    /// 実際に変わった区分が1つでもあれば、同じ取引で、その企画の今の値の `ProjectUpdated` を1件記録して
    /// 状態の版を進め、その版を返す（印が変わるので、画面に状態を取り直させる元になる）。変化がなければ
    /// `None`。
    fn set_decision_scopes(
        &mut self,
        _project: &ProjectId,
        _updates: &[DecisionScopeUpdate],
        _at: Timestamp,
    ) -> Result<Option<Rev>, StoreError> {
        Err(StoreError::Conflict(
            "この保存先は判断の説明パックに対応していない".into(),
        ))
    }

    /// 全部の企画・区分のうち、区分を最後に実際に変えた取引の版（`ProjectUpdated` の rev）。一度も変えて
    /// いない保存先・表のない旧い版の保存先・対応していない保存先は `None`。これより古い版の画面には、
    /// 続きの出来事では直せない印（`explained`）が残りうる。
    fn decision_scopes_changed_rev(&self) -> Result<Option<Rev>, StoreError> {
        Ok(None)
    }

    /// 判断に固定した登録。登録がなければ `None`（区分外）。
    fn decision_enrollment(
        &self,
        _judgment: &AttentionId,
    ) -> Result<Option<DecisionEnrollment>, StoreError> {
        Ok(None)
    }

    /// 提示版を保存する。同じ内容が現行の提示版なら新しく作らず、それを返す。内容が変われば別の提示版
    /// を作る。`presentation_id` と各ハッシュは store が決める（渡された値は採用しない）。
    fn save_presentation(
        &mut self,
        _presentation: DecisionPresentation,
        _at: Timestamp,
    ) -> Result<DecisionPresentation, StoreError> {
        Err(StoreError::Conflict(
            "この保存先は判断の説明パックに対応していない".into(),
        ))
    }

    /// 提示版1件。ハッシュを照合し、食い違えば `Conflict`。
    fn presentation(&self, _id: &str) -> Result<Option<DecisionPresentation>, StoreError> {
        Ok(None)
    }

    /// 判断の正式パック（照合つき）。
    fn decision_pack(&self, _judgment: &AttentionId) -> Result<PackLookup, StoreError> {
        Ok(PackLookup::Missing)
    }

    /// 企画の正式パックを、確定の新しいものから `limit` 件まで（書き出し用）。
    fn decision_packs(
        &self,
        _project: Option<&ProjectId>,
        _limit: u32,
    ) -> Result<Vec<PackLookup>, StoreError> {
        Ok(Vec::new())
    }

    /// 閉鎖イベントの rev に保存した原因。厳格範囲の閉鎖だけにある。
    fn decision_closure_cause(
        &self,
        _rev: i64,
    ) -> Result<Option<(AttentionId, ClosureCause)>, StoreError> {
        Ok(None)
    }

    /// 判断の閉鎖に保存した原因（rev を知らなくても引ける）。厳格範囲の閉鎖だけにある。
    fn decision_closure_cause_of(
        &self,
        _judgment: &AttentionId,
    ) -> Result<Option<ClosureCause>, StoreError> {
        Ok(None)
    }

    /// 画面に出す判断待ちのうち、正式パックの対象のものの ID（まとめて1回の問い合わせ）。
    /// 開いているものは、今も有効な登録（区分が ON で世代が同じ、対応ビルド）があるもの。閉じたものは、
    /// 閉じたときに対象だったもの（パックがあるか、閉鎖の原因の行がある）。
    fn decision_explained(
        &self,
        _ids: &[AttentionId],
    ) -> Result<std::collections::HashSet<AttentionId>, StoreError> {
        Ok(std::collections::HashSet::new())
    }

    /// 確定と同じトランザクションで記録した、まだ配信していない答えの知らせ（古い順）。
    fn pending_answer_deliveries(&self) -> Result<Vec<AttentionId>, StoreError> {
        Ok(Vec::new())
    }

    /// 答えの知らせを、宛先（統括 dot）の永続の順番待ちに受け付けさせ、同じトランザクションで配信済みにする。
    /// 順番待ちの ID は判断ID・閉鎖 rev から決まるので、何度呼んでも1件しか入らない。すでに配信済みなら
    /// 何もせず `false`。受け付けて印を付けたら `true`（受付と印は分かれない＝欠落も重複もない）。
    fn accept_answer_delivery(
        &mut self,
        _judgment: &AttentionId,
        _coordinator: &deck_api::CoordinatorId,
        _text: &str,
        _at: Timestamp,
    ) -> Result<bool, StoreError> {
        Ok(false)
    }

    /// 答えの知らせを配信できたと記録する（もう再送しない）。
    fn mark_answer_delivered(
        &mut self,
        _judgment: &AttentionId,
        _at: Timestamp,
    ) -> Result<(), StoreError> {
        Ok(())
    }

    /// 同じ判断ID・閉鎖 rev の正式パックがあるか（#655 の控えを抑止してよいかの確認）。
    fn decision_pack_matches(
        &self,
        _judgment: &AttentionId,
        _rev: i64,
    ) -> Result<bool, StoreError> {
        Ok(false)
    }

    /// 訂正を足す。基底のパックは更新しない。
    fn append_decision_correction(
        &mut self,
        _correction: &DecisionCorrection,
        _at: Timestamp,
    ) -> Result<(), StoreError> {
        Err(StoreError::Conflict(
            "この保存先は判断の説明パックに対応していない".into(),
        ))
    }
}

// ---- 正規化 JSON とハッシュ ----

/// 正規化 JSON（規則の版 1）：オブジェクトのキーを辞書順に並べ、空白なし、配列の順は保つ。
/// 文字列は `serde_json` の標準のエスケープ。浮動小数は使わない（整数だけ）。
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&serde_json::to_string(scalar).unwrap_or_default()),
    }
}

/// SHA-256（16 進の小文字）。
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// パックの `content_hash`：`integrity.content_hash` 自身を除いた全欄の正規化 JSON の SHA-256。
pub fn pack_content_hash(pack: &DecisionExplanationPack) -> Result<String, StoreError> {
    let mut value = serde_json::to_value(pack).map_err(|e| StoreError::Io(e.to_string()))?;
    if let Some(integrity) = value.get_mut("integrity").and_then(Value::as_object_mut) {
        integrity.remove("content_hash");
        // 返す本文にだけ付く値（保存した本文には入らない）。あっても原本のハッシュには含めない。
        integrity.remove("projection_hash");
    } else {
        return Err(StoreError::Io("パックに integrity がない".into()));
    }
    Ok(sha256_hex(canonical_json(&value).as_bytes()))
}

/// 提示版の `presentation_hash`：ハッシュ自身を除いた全欄（提示版の ID・判断 ID・順序を持つ内容・
/// 材料ハッシュを含む）の、版付き正規化 JSON の SHA-256。
pub fn presentation_content_hash(
    presentation: &DecisionPresentation,
) -> Result<String, StoreError> {
    let mut value =
        serde_json::to_value(presentation).map_err(|e| StoreError::Io(e.to_string()))?;
    let Some(object) = value.as_object_mut() else {
        return Err(StoreError::Io("提示版が JSON のオブジェクトでない".into()));
    };
    object.remove("presentation_hash");
    object.insert(
        "canonical_version".into(),
        Value::from(deck_api::CANONICAL_VERSION),
    );
    Ok(sha256_hex(canonical_json(&value).as_bytes()))
}

/// 読み出し・書き出しで返す本文（追加伏字を当てたあと）のハッシュ（`integrity.projection_hash`）。
/// `projection_hash` 自身を除く全欄の正規化 JSON の SHA-256。保存した `content_hash` は含めたまま。
pub fn pack_projection_hash(pack: &DecisionExplanationPack) -> Result<String, StoreError> {
    let mut value = serde_json::to_value(pack).map_err(|e| StoreError::Io(e.to_string()))?;
    let Some(integrity) = value.get_mut("integrity").and_then(Value::as_object_mut) else {
        return Err(StoreError::Io("パックに integrity がない".into()));
    };
    integrity.remove("projection_hash");
    Ok(sha256_hex(canonical_json(&value).as_bytes()))
}

/// 書き出し1件のハッシュ（`export_hash`）。`export_hash` 自身を除く、返す JSON そのものの全欄の
/// 正規化 JSON の SHA-256。返した JSON から同じ手順で再計算できる。
pub fn export_pack_hash(pack: &deck_api::ExportedDecisionPack) -> Result<String, StoreError> {
    let mut value = serde_json::to_value(pack).map_err(|e| StoreError::Io(e.to_string()))?;
    let Some(object) = value.as_object_mut() else {
        return Err(StoreError::Io(
            "書き出しが JSON のオブジェクトでない".into(),
        ));
    };
    object.remove("export_hash");
    Ok(sha256_hex(canonical_json(&value).as_bytes()))
}

/// 材料の抜粋（伏字済みの UTF-8）のハッシュ。
pub fn excerpt_hash(excerpt: &str) -> String {
    sha256_hex(excerpt.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_json_sorts_keys_and_keeps_array_order() {
        let a = json!({"b": [3, 1, 2], "a": {"y": 1, "x": "é\n"}});
        let b = json!({"a": {"x": "é\n", "y": 1}, "b": [3, 1, 2]});
        assert_eq!(canonical_json(&a), canonical_json(&b));
        assert_eq!(canonical_json(&a), r#"{"a":{"x":"é\n","y":1},"b":[3,1,2]}"#);
        // 配列の順が違えば別の値。
        assert_ne!(
            canonical_json(&json!({"b": [1, 2]})),
            canonical_json(&json!({"b": [2, 1]}))
        );
    }

    #[test]
    fn sha256_matches_the_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn causes_round_trip_and_only_human_causes_need_a_pack() {
        for cause in [
            ClosureCause::UserAnswer,
            ClosureCause::UserDismiss,
            ClosureCause::Overnight,
            ClosureCause::JudgmentTimeout,
            ClosureCause::StalePremise,
            ClosureCause::Superseded,
            ClosureCause::Repair,
        ] {
            assert_eq!(ClosureCause::parse(cause.as_str()), Some(cause));
            assert_eq!(
                cause.needs_pack(),
                matches!(cause, ClosureCause::UserAnswer | ClosureCause::UserDismiss)
            );
        }
        // 区分外の候補名と診断用の語は、初版では保存できない。
        for other in [
            "session_ended",
            "by_policy",
            "permission_user_answer",
            "out_of_scope_unclassified",
        ] {
            assert_eq!(ClosureCause::parse(other), None, "{other}");
        }
    }
}
