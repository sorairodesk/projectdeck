//! 看板のカードに出す、Track の実行の費用と使ったモデル（#2832）。
//!
//! Track の始めから今までの累計で、作業セッション（差し戻しの直しを含む）と独立レビューを足す。相談の
//! 会話と統括の bot は足さない。金額は API の単価に直した目安で、定額の契約の請求とは一致しない。
//! 文言は deck-service が組み立て、画面はそのまま描く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

/// 費用がどこまで取れたか。まだ実行がない Track は [`CardRun`] そのものを省く。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardCostState {
    /// 全部の実行の費用が取れた。
    Complete,
    /// 一部の実行の費用が取れない。[`CardRun::cost_micro_usd`] は取れた分で、実際はそれ以上。
    Partial,
    /// どの実行の費用も取れない。[`CardRun::cost_micro_usd`] は省く（0 ドルとは別）。
    Unknown,
}

/// 1本の Track の実行の記録（[`crate::CardDisplay::run`]）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardRun {
    pub cost_state: CardCostState,
    /// カードに出す費用の文言（`API換算 $1.23`、`API換算 $1.23以上`、`費用不明`）。
    pub cost_label: String,
    /// 取れた費用の合計（100万分の1ドル）。[`CardCostState::Unknown`] では省く。
    #[typeshare(serialized_as = "Option<I54>")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micro_usd: Option<i64>,
    /// 費用が取れなかった理由。1件が1行の文。[`CardCostState::Complete`] では空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
    /// カードに出すモデルの文言（`Opus 5.6`、`Opus 5.6 ほか1`）。モデルが分からなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_label: Option<String>,
    /// 使ったモデルの名前すべて。先頭が代表。詳細に全部出す。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CardDisplay, TurnFinished};

    #[test]
    fn a_card_without_a_run_reads_and_writes_no_field() {
        let json = serde_json::to_value(CardDisplay::default()).unwrap();
        assert!(json.get("run").is_none());
        let read: CardDisplay = serde_json::from_value(json).unwrap();
        assert_eq!(read.run, None);
    }

    #[test]
    fn an_unknown_cost_has_no_amount() {
        let json = serde_json::json!({ "cost_state": "unknown", "cost_label": "費用不明" });
        let run: CardRun = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(run.cost_micro_usd, None);
        assert_eq!(serde_json::to_value(run).unwrap(), json);
    }

    #[test]
    fn a_turn_recorded_without_models_reads() {
        let json = serde_json::json!({
            "session": "s",
            "is_error": false,
            "duration_ms": 1,
            "usage": {
                "input_tokens": 1, "output_tokens": 1, "cache_read_tokens": 0, "cost_usd": 0.5,
            },
        });
        let turn: TurnFinished = serde_json::from_value(json.clone()).unwrap();
        assert!(turn.models.is_empty());
        assert_eq!(serde_json::to_value(turn).unwrap(), json);
    }
}
