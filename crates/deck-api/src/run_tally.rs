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
