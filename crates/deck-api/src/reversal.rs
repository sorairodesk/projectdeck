//! 判断の戻しやすさ（可逆性の契約、#268）。
//!
//! 判断待ちを出す側が「この判断を通したあと、元に戻せるか」「どう戻すか」「いつまで戻せるか」を
//! 添えるための型。可逆な判断は軽く通し、戻せない判断だけ確かめを重くする（Amazon の言う
//! 「片道のドア・両開きのドア」の考え方）。
//!
//! 権限の確認の段階（[`RiskTier`]）とは別の欄にする。`RiskTier` は1つの**操作**（ツールの呼び出し）が
//! 読むだけか・書くか・外へ出るかで、サービスが入力から決める。こちらは**判断**を通したあとの
//! 戻しやすさで、判断を出す側（エージェント）が書く。
//!
//! この段（①）は型と検査だけ。判断待ち（`AttentionItem`）と `ask_user` の引数につなぎ、保存し、
//! 戻し方のない戻せない判断を通さないようにするのは次の段で行う。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{RiskTier, Timestamp};

/// 戻し方（[`ReversalPlan::how`]）の長さの上限（文字数）。
pub const REVERSAL_HOW_MAX_CHARS: usize = 1000;

/// 判断を通したあと、元に戻せるか。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Reversibility {
    /// いつでもすぐ戻せる（develop の revert、Track を元の列に戻す、設定を前の値に戻す）。
    Instant,
    /// 期限までなら戻せる（本番の切り替えの古い版を残している間、取り消しのきく予約など）。
    Windowed,
    /// 戻せない（外への送信・公開、消すこと、支払い、main への merge のあとの配布など）。
    Irreversible,
}

impl Reversibility {
    pub const ALL: [Reversibility; 3] = [
        Reversibility::Instant,
        Reversibility::Windowed,
        Reversibility::Irreversible,
    ];

    /// 画面とログに出す名前。
    pub fn label(self) -> &'static str {
        match self {
            Reversibility::Instant => "すぐ戻せる",
            Reversibility::Windowed => "期限つきで戻せる",
            Reversibility::Irreversible => "戻せない",
        }
    }

    /// 戻し方（または、戻せないときの埋め合わせ方）を添えなければならないか。
    pub fn needs_how(self) -> bool {
        self != Reversibility::Instant
    }

    /// 戻せる期限を添えなければならないか（期限つきで戻せるときだけ）。
    pub fn needs_until(self) -> bool {
        self == Reversibility::Windowed
    }

    /// `ask_user` の今の `reversible` の印からの読み替え。`true` は「どれを選んでもあとで元に戻せる」
    /// なので `instant`、`false` は `irreversible`。
    pub fn from_reversible_flag(reversible: bool) -> Self {
        if reversible {
            Reversibility::Instant
        } else {
            Reversibility::Irreversible
        }
    }

    /// 判断待ちの `risk` に入れる段階。戻せるもの（期限つきを含む）は `reversible_write`、戻せない
    /// ものは `irreversible`。今の `reversible` の印の読み替え（true → `reversible_write`）と同じ。
    pub fn risk_tier(self) -> RiskTier {
        match self {
            Reversibility::Instant | Reversibility::Windowed => RiskTier::ReversibleWrite,
            Reversibility::Irreversible => RiskTier::Irreversible,
        }
    }
}

/// 判断の戻しやすさと、戻し方・戻せる期限。どの欄も判断を出す側が書く。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReversalPlan {
    pub reversibility: Reversibility,
    /// 戻し方の手順（1〜2文か、短い箇条書き）。戻せない判断では、通したあとに傷を小さくする手
    /// （知らせる先、止め方）を書く。`instant` では省いてよい。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub how: Option<String>,
    /// 戻せる期限。`windowed` だけに付ける。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
}

/// 戻し方の添え物で欠けている・おかしいもの。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReversalGap {
    /// 期限つき・戻せない判断なのに、戻し方がない（空白だけのものを含む）。
    How,
    /// 期限つきで戻せる判断なのに、戻せる期限がない。
    Until,
    /// 戻せる期限が、判断待ちを出した時刻より前（もう戻せない）。
    UntilPassed,
    /// 期限つきでない判断に、戻せる期限が付いている。
    UntilNotWindowed,
    /// 戻し方が [`REVERSAL_HOW_MAX_CHARS`] 文字を超える。
    HowTooLong,
}

impl ReversalGap {
    /// 画面とログに出す名前。
    pub fn label(self) -> &'static str {
        match self {
            ReversalGap::How => "戻し方なし",
            ReversalGap::Until => "戻せる期限なし",
            ReversalGap::UntilPassed => "戻せる期限を過ぎている",
            ReversalGap::UntilNotWindowed => "期限つきでないのに期限がある",
            ReversalGap::HowTooLong => "戻し方が長すぎる",
        }
    }
}

impl ReversalPlan {
    /// 欠けている・おかしいもの。揃っていれば空。`now` は判断待ちを出す時刻。
    pub fn gaps(&self, now: Timestamp) -> Vec<ReversalGap> {
        let mut gaps = Vec::new();
        let how = self.how.as_deref().map(str::trim).unwrap_or_default();
        if self.reversibility.needs_how() && how.is_empty() {
            gaps.push(ReversalGap::How);
        }
        if how.chars().count() > REVERSAL_HOW_MAX_CHARS {
            gaps.push(ReversalGap::HowTooLong);
        }
        match (self.reversibility.needs_until(), self.until) {
            (true, None) => gaps.push(ReversalGap::Until),
            (true, Some(until)) if until <= now => gaps.push(ReversalGap::UntilPassed),
            (false, Some(_)) => gaps.push(ReversalGap::UntilNotWindowed),
            _ => {}
        }
        gaps
    }

    /// 戻せない判断として、確かめを重くするか。
    pub fn is_irreversible(&self) -> bool {
        self.reversibility == Reversibility::Irreversible
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(unix_secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(unix_secs).unwrap()
    }

    fn plan(reversibility: Reversibility, how: Option<&str>, until: Option<i64>) -> ReversalPlan {
        ReversalPlan {
            reversibility,
            how: how.map(str::to_string),
            until: until.map(at),
        }
    }

    #[test]
    fn instant_needs_nothing() {
        assert!(
            plan(Reversibility::Instant, None, None)
                .gaps(at(100))
                .is_empty()
        );
        assert!(
            plan(Reversibility::Instant, Some("revert する"), None)
                .gaps(at(100))
                .is_empty()
        );
    }

    #[test]
    fn windowed_needs_how_and_a_future_until() {
        assert_eq!(
            plan(Reversibility::Windowed, None, None).gaps(at(100)),
            vec![ReversalGap::How, ReversalGap::Until]
        );
        assert_eq!(
            plan(Reversibility::Windowed, Some("古い版に戻す"), Some(100)).gaps(at(100)),
            vec![ReversalGap::UntilPassed]
        );
        assert!(
            plan(Reversibility::Windowed, Some("古い版に戻す"), Some(101))
                .gaps(at(100))
                .is_empty()
        );
    }

    #[test]
    fn irreversible_needs_how_and_no_until() {
        assert_eq!(
            plan(Reversibility::Irreversible, Some("  "), Some(200)).gaps(at(100)),
            vec![ReversalGap::How, ReversalGap::UntilNotWindowed]
        );
        let long = "あ".repeat(REVERSAL_HOW_MAX_CHARS + 1);
        assert_eq!(
            plan(Reversibility::Irreversible, Some(&long), None).gaps(at(100)),
            vec![ReversalGap::HowTooLong]
        );
        assert!(
            plan(Reversibility::Irreversible, Some("相手に訂正を送る"), None).is_irreversible()
        );
    }

    #[test]
    fn matches_the_reversible_flag_and_risk_tier() {
        assert_eq!(
            Reversibility::from_reversible_flag(true).risk_tier(),
            RiskTier::ReversibleWrite
        );
        assert_eq!(
            Reversibility::from_reversible_flag(false).risk_tier(),
            RiskTier::Irreversible
        );
        assert_eq!(
            Reversibility::Windowed.risk_tier(),
            RiskTier::ReversibleWrite
        );
    }

    #[test]
    fn serializes_in_snake_case_and_omits_empty_fields() {
        let json = serde_json::to_value(plan(Reversibility::Instant, None, None)).unwrap();
        assert_eq!(json, serde_json::json!({ "reversibility": "instant" }));
        let keys: Vec<_> = Reversibility::ALL
            .iter()
            .map(|r| serde_json::to_value(r).unwrap())
            .collect();
        assert_eq!(
            keys,
            vec!["instant", "windowed", "irreversible"]
                .into_iter()
                .map(serde_json::Value::from)
                .collect::<Vec<_>>()
        );
    }
}
