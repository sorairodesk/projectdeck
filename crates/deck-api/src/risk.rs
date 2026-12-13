//! 判断待ちのリスクの段階と、判断待ちの答え方の集計（`GET /v2/attention-stats`）。
//!
//! 操作を「読み取り」「元に戻せる書き込み」「元に戻せない・外へ出る」の3段に分ける。段階ごとに
//! 自動で許可するか、利用者に聞くか、断るかを設定で決める（deck-service の `risk_policy`）。分け方は
//! 慎重にし、分からない操作は `irreversible` とみなす。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{AttentionKind, Timestamp};

/// `GET /v2/attention-stats` のパス。画面は使わないので [`crate::Route`] には入れない
/// （`GET /v2/mcp-usage` と同じ扱い）。応答は [`AttentionStats`]。
pub const ATTENTION_STATS_PATH: &str = "/v2/attention-stats";

/// 操作のリスクの段階。
///
/// 欄がない前の版の判断待ちと、権限の確認でない判断待ちは段階を持たない（`None`）。ただし、dot と
/// クラウドのエージェントの質問は、頼んだ側の「やり直せる」の印を段階として持つことがある。
#[typeshare]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    /// 読むだけ（作業フォルダの中のファイルを読む、検索する、`git status` など）。
    Read,
    /// 元に戻せる書き込み（作業フォルダの中のファイルの編集、Deck の中の Track の変更など）。
    ReversibleWrite,
    /// 元に戻せない、または外へ出る操作（push、GitHub への書き込み、外への送信、作業フォルダの外の
    /// 削除、作業を始める・指示を送るなど）。分からない操作もここに入れる。
    Irreversible,
}

impl RiskTier {
    pub const ALL: [RiskTier; 3] = [
        RiskTier::Read,
        RiskTier::ReversibleWrite,
        RiskTier::Irreversible,
    ];

    /// 画面とログに出す名前。
    pub fn label(self) -> &'static str {
        match self {
            RiskTier::Read => "読み取り",
            RiskTier::ReversibleWrite => "元に戻せる書き込み",
            RiskTier::Irreversible => "元に戻せない・外へ出る操作",
        }
    }
}

/// 判断待ちの答え方の件数と、利用者が判断するまでの時間。
///
/// 「判断」（`decisions`）は利用者が答えたもの（`approved` + `denied`）だけで、期限切れ・失効・
/// Deck が閉じたもの・自動で答えたものは入れない。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionCounts {
    /// 数えた判断待ちの数（開いているものと、数えた範囲の閉じたもの）。
    pub opened: u32,
    /// まだ開いているもの。
    pub open: u32,
    /// 利用者が許可したか、選んだか、答えたもの（allow・choice・text）。
    pub approved: u32,
    /// 利用者が断ったか、取り下げたもの（deny・dismiss）。
    pub denied: u32,
    /// 期限が来て Deck が閉じたもの（`resolution` が `expired`）。
    pub expired: u32,
    /// 前提が変わって失効させたもの（`resolution` が `superseded`）。
    pub superseded: u32,
    /// セッションが終わったなどで、答えずに Deck が閉じたもの。
    pub withdrawn: u32,
    /// リスクの段階の設定で、Deck が聞かずに許可したもの。
    pub auto_approved: u32,
    /// リスクの段階の設定で、Deck が聞かずに断ったもの。
    pub auto_denied: u32,
    /// 利用者の判断の数（`approved` + `denied`）。
    pub decisions: u32,
    /// 判断のうち許可した割合（%、切り捨て）。判断がなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_percent: Option<u32>,
    /// 開いてから利用者が判断するまでの秒数の中央値。判断がなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_secs: Option<u32>,
    /// 開いてから利用者が判断するまでの秒数の90パーセンタイル。判断がなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p90_secs: Option<u32>,
}

/// リスクの段階ごとの集計。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RiskTierStats {
    pub tier: RiskTier,
    pub counts: AttentionCounts,
    /// 形骸化した承認の合図。判断が [`SUGGEST_AUTO_MIN_DECISIONS`] 件以上で、許可が
    /// [`SUGGEST_AUTO_PERCENT`]% 以上のとき `true`。`irreversible` はいつも `false`。設定は変えない
    /// （変えるかは利用者が決める）。
    pub suggest_auto: bool,
}

/// 判断待ちの種類ごとの集計。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionKindStats {
    pub kind: AttentionKind,
    pub counts: AttentionCounts,
}

/// `GET /v2/attention-stats` の応答。保存した判断待ちから、そのたびに数える。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionStats {
    pub generated_at: Timestamp,
    /// 数えた閉じた判断待ちの数。閉じたのが新しいものから、Deck が設定で聞かずに答えたものと、
    /// それ以外（利用者の判断など）を、それぞれ `closed_limit` 件までを数える（自動の答えが多くても、
    /// 利用者の判断が数える範囲から押し出されない）。
    pub closed_counted: u32,
    pub closed_limit: u32,
    /// [`RiskTier::ALL`] の順。`risk_policy` が効く判断待ち（作業用のセッションの権限の確認）だけを
    /// 数える。段階を持たない判断待ちと、bot の書き込みの承認は入らない（`kinds` にだけ入る）。
    pub tiers: Vec<RiskTierStats>,
    /// すべての判断待ちを種類ごとに。
    pub kinds: Vec<AttentionKindStats>,
    /// 判断パケットの機械チェックの集計（#226）。欄がない前の版は空として読む。
    #[serde(default)]
    pub packets: PacketStats,
    /// 注意の予算（#272）：いま開いている数、いちばん古い待ち、今日答えた数。欄がない前の版は省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<AttentionBudget>,
}

/// 判断パケットの機械チェックの集計（#226）。数えた範囲（開いているものと、数えた閉じたもの）のうち、
/// エージェントが `ask_user` で出した判断待ちだけを数える。
///
/// 今はまだ頼んだ側へ差し戻さず、印を付けて利用者に出す。`incomplete_percent` は「差し戻すべきだった
/// 割合」として読む。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PacketStats {
    /// 調べた判断待ちの数。
    pub checked: u32,
    /// どれか1つでも欠けていたもの。
    pub incomplete: u32,
    /// 欠けていた割合（%、切り捨て）。調べたものがなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete_percent: Option<u32>,
    /// 欠けていたものごとの数（[`crate::PacketGap::ALL`] の順）。1件で2つ欠けていれば両方に数える。
    pub gaps: Vec<PacketGapCount>,
}

/// 欠けていたもの1つの数。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PacketGapCount {
    pub gap: crate::PacketGap,
    pub count: u32,
}

/// 注意の予算（#272）。判断待ちがどれだけ溜まり、どれだけ捌いているか。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionBudget {
    /// いま開いている判断待ちの数（すべての種類）。
    pub open: u32,
    /// 開いているうち、いちばん古いものを開いた時刻。開いているものがなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_open_at: Option<Timestamp>,
    /// いちばん古いものを待っている秒数（`generated_at` まで）。開いているものがなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_wait_secs: Option<u32>,
    /// `day_start` 以降に利用者が答えた数（許可・選択・回答・断り・取り下げ）。期限切れ・自動の答え・
    /// Deck が閉じたものは入れない。
    pub answered_today: u32,
    /// 「今日」の始まり。`?utc_offset_secs=` の時間帯の0時（省けば UTC の0時）。
    pub day_start: Timestamp,
}

/// `GET /v2/attention-stats` の問い合わせ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttentionStatsQuery {
    /// 「今日」を決める時間帯の、UTC との差（秒、東が正。日本なら 32400）。省けば 0（UTC）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_offset_secs: Option<i32>,
}

/// `suggest_auto` を立てる最少の判断の数。
pub const SUGGEST_AUTO_MIN_DECISIONS: u32 = 20;
/// `suggest_auto` を立てる許可の割合（%）。
pub const SUGGEST_AUTO_PERCENT: u32 = 95;

impl RiskTierStats {
    /// `counts` から `suggest_auto` を決める。
    pub fn new(tier: RiskTier, counts: AttentionCounts) -> Self {
        let suggest_auto = tier != RiskTier::Irreversible
            && counts.decisions >= SUGGEST_AUTO_MIN_DECISIONS
            && u64::from(counts.approved) * 100
                >= u64::from(SUGGEST_AUTO_PERCENT) * u64::from(counts.decisions);
        Self {
            tier,
            counts,
            suggest_auto,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(approved: u32, denied: u32) -> AttentionCounts {
        AttentionCounts {
            approved,
            denied,
            decisions: approved + denied,
            ..AttentionCounts::default()
        }
    }

    #[test]
    fn suggest_auto_needs_enough_decisions_and_a_high_rate() {
        assert!(RiskTierStats::new(RiskTier::Read, counts(19, 1)).suggest_auto);
        assert!(!RiskTierStats::new(RiskTier::Read, counts(18, 1)).suggest_auto);
        assert!(!RiskTierStats::new(RiskTier::Read, counts(18, 2)).suggest_auto);
        assert!(RiskTierStats::new(RiskTier::ReversibleWrite, counts(95, 5)).suggest_auto);
        assert!(!RiskTierStats::new(RiskTier::ReversibleWrite, counts(94, 6)).suggest_auto);
        // 元に戻せない操作は、どれだけ許可していても自動を勧めない。
        assert!(!RiskTierStats::new(RiskTier::Irreversible, counts(1000, 0)).suggest_auto);
    }

    #[test]
    fn tiers_are_snake_case() {
        assert_eq!(
            serde_json::to_string(&RiskTier::ReversibleWrite).unwrap(),
            "\"reversible_write\""
        );
    }
}
