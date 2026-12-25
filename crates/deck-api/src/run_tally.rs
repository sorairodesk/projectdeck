//! 実績表（`GET /v2/run-tally`、#247 の③）。
//!
//! Track の決着ごとに残した作業セッションの実績（`run-outcomes.jsonl`）を、仕事の種類 × 実行役
//! （実行役の名前・モデル・推論の強さ）ごとに数えた表。利用者が実行役の向き不向きを見るのと、MCP から
//! 振り分けの根拠を読むのに使う。
//!
//! - 件数の少ない行も省かずに返す。[`RUN_TALLY_THIN_RUNS`] 件より少ない行は `thin` にして、画面は薄く
//!   出し、振り分けの根拠にはしない。
//! - 割合は返さず件数だけ返す（割合は受け取った側で件数から出す）。
//! - 金額は 100万分の1ドル、所要時間はミリ秒で、どちらも `i64` を 54 ビットの範囲（`I54`）として
//!   書き出す（[`crate::CostTally`] と同じ）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{Effort, ProjectId, Timestamp};

/// 実績表のパス。読み取りだけ。
pub const RUN_TALLY_PATH: &str = "/v2/run-tally";

/// 実績表で「件数が少ない」とみなす件数。これより少ない行は [`RunTallyRow::thin`] になる。
pub const RUN_TALLY_THIN_RUNS: u32 = 5;

/// 実績表の絞り込み（`GET /v2/run-tally` のクエリ）。どれも省けば台帳のすべて。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunTallyQuery {
    /// この企画の Track だけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 最後の決着がこの時刻以後（含む）のものだけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
    /// 最後の決着がこの時刻より前（含まない）のものだけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
}

/// 実績表（`GET /v2/run-tally` の応答）。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunTallyTable {
    /// 台帳に記録しているか。読めないファイルがあって記録を止めているときは `false`（行が空でも、
    /// 「まだ実績がない」とは限らない）。
    pub recording: bool,
    /// 種類 × 実行役ごとの行。件数の少ない行も入る。
    pub rows: Vec<RunTallyRow>,
}

/// 実績表の1行（仕事の種類 × 実行役）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunTallyRow {
    /// 仕事の種類（`implement`・`research`・`review`・`optimize`・`docs` か `unknown`）。
    pub kind: String,
    /// 実行役の名前。起動の記録がない古いセッションは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// 数えた（Track, セッション）の数。
    pub runs: u32,
    /// 採用（一度も差し戻されずに採用のまま）。
    pub adopted: u32,
    /// 差し戻し（採用で決着したあとに Done から戻された）。
    pub reverted: u32,
    /// 取りやめ。
    pub abandoned: u32,
    /// 失敗（セッションがエラーで終わった）。
    pub failed: u32,
    /// 費用（100万分の1ドル）の中央値。
    #[typeshare(serialized_as = "I54")]
    pub median_cost_micro_usd: i64,
    /// 人を待った長さを除いた所要時間（ミリ秒）の中央値。
    #[typeshare(serialized_as = "I54")]
    pub median_active_ms: i64,
    /// 件数が [`RUN_TALLY_THIN_RUNS`] より少ない。
    pub thin: bool,
}

/// 費用と所要時間をまだ測れない実行役の名前（Codex、#90）。
const UNMEASURED_EXECUTOR: &str = "codex_app_server";

impl RunTallyRow {
    /// 費用と所要時間の中央値が、測ったものか。測れない実行役の 0 を、ただで一瞬と読ませないため。
    pub fn measured(&self) -> bool {
        self.executor.as_deref() != Some(UNMEASURED_EXECUTOR)
    }
}

/// 振り分けの提案のパス（#247 の④）。読み取りだけ。
pub const MODEL_SUGGESTION_PATH: &str = "/v2/model-suggestion";

/// 振り分けの提案の問い合わせ（`GET /v2/model-suggestion` のクエリ）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelSuggestionQuery {
    /// 仕事の種類（`implement`・`research`・`review`・`optimize`・`docs` のどれか）。
    pub kind: String,
    /// この企画の Track の実績だけで決める。省けば全部の企画。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
}

/// 振り分けの提案（`GET /v2/model-suggestion` の応答）。実績表（[`RunTallyRow`]）から決める根拠つきの
/// 目安で、Track・企画の設定のモデルが優先する。Deck はこの提案でモデルを変えない。
///
/// - [`RUN_TALLY_THIN_RUNS`] 件より少ない実行役と、モデルの分からない行は候補にしない。
/// - 順位は採用の Beta 分布（採用 + 1、それ以外 + 1）の平均。上の2つの差が 0.05 以内のときだけ、費用の
///   中央値の安い方を上にする。
/// - 2番手の 90% 信用区間の上端が1番手の平均を超えるときだけ、2番手を試す候補として添える。乱数は使わず、
///   同じ実績からはいつも同じ答えになる。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelSuggestion {
    /// 仕事の種類。
    pub kind: String,
    /// 絞った企画。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 台帳に記録しているか（[`RunTallyTable::recording`] と同じ）。
    pub recording: bool,
    /// 提案する実行役。件数が足りないときは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pick: Option<SuggestedExecutor>,
    /// 試す候補（2番手が1番手を上回るかもしれないとき）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explore: Option<SuggestedExecutor>,
    /// 提案の根拠か、提案がない理由の文。
    pub note: String,
}

/// 提案の中の実行役1つと、その根拠の数。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestedExecutor {
    /// 実行役の名前（分からなければ省く）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    /// モデル。
    pub model: String,
    /// 推論の強さ（省けば既定）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// 数えた件数。
    pub runs: u32,
    /// 採用の件数。
    pub adopted: u32,
    /// 採用の割合の見込み（Beta 分布の平均）。千分率。
    pub adoption_permille: u32,
    /// 採用の割合の 90% 信用区間の下端（千分率）。
    pub low_permille: u32,
    /// 採用の割合の 90% 信用区間の上端（千分率）。
    pub high_permille: u32,
    /// 費用（100万分の1ドル）の中央値。
    #[typeshare(serialized_as = "I54")]
    pub median_cost_micro_usd: i64,
    /// 根拠の文（「この種類では sonnet（claude_code・high）が 12 件中 9 件採用」）。
    pub evidence: String,
}
