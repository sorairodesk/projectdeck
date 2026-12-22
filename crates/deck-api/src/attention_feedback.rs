//! 答えたあとの判断待ちに付ける「材料が足りなかった」の印と、出し手ごとの材料の質（#226）。
//!
//! 印は `GET`・`PUT` [`ATTENTION_FEEDBACK_PATH`] で読み書きする。付け外しできるのは利用者だけで、bot・
//! クラウドのエージェント・窓口の道具には出さない。付けられるのは、bot とクラウドのエージェントが
//! `ask_user` で出し、利用者が答えたか取り下げた判断待ちだけ（[`takes_material_mark`]）。
//!
//! 数えたもの（[`MaterialStats`]）は `GET /v2/attention-stats` の `material` に出す。
//!
//! 今は Web 版と CLI だけが使うので、Swift には書き出さず、[`crate::Route`] にも入れない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{AttentionId, AttentionItem, AttentionKind, AttentionStatus, Timestamp};

/// 印の読み書きのパス。`GET` は [`MaterialMarks`]、`PUT` は [`SetMaterialMarkRequest`]（応答の本文はない）。
pub const ATTENTION_FEEDBACK_PATH: &str = "/v2/attention-feedback";

/// 割合を出す最少の件数。これより少なければ、1件で大きく動くので件数だけを出す。
pub const MATERIAL_PERCENT_MIN: u32 = 5;

/// 「材料が足りなかった」の印1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MaterialMark {
    pub attention: AttentionId,
    /// 付けた時刻。二重に付けても最初の時刻のまま。
    pub at: Timestamp,
}

/// 付いている印と、付けられる判断待ち。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MaterialMarks {
    /// 付いている印（付けたのが古い順）。
    pub items: Vec<MaterialMark>,
    /// 閉じた判断待ちの一覧（`GET /v2/attention/resolved`）のうち、印を付けられるもの。画面はこれだけに
    /// ボタンを出す（夜に Deck が答えたものは、判断待ちだけを見ても人の答えと見分けられない）。
    pub markable: Vec<AttentionId>,
}

/// 印を付ける（`short: true`）・外す（`false`）。同じ内容を何度送っても結果は同じ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetMaterialMarkRequest {
    pub attention: AttentionId,
    pub short: bool,
}

/// 「材料が足りなかった」を付けられる判断待ちか。bot（`dot-ask:`）とクラウドのエージェント
/// （`cloud-ask:`）が `ask_user` で出し、人が答えたか取り下げたもの。開いているもの・期限で閉じたもの・
/// 失効したもの・Deck が閉じたものには付けられない。
///
/// おやすみモードの夜に Deck が答えたものは、ここでは見分けられない。サービスが控えで見分けて断る
/// （[`MaterialMarks::markable`]）。
pub fn takes_material_mark(item: &AttentionItem) -> bool {
    matches!(item.kind, AttentionKind::Decision | AttentionKind::Question)
        && (item.id.0.starts_with("dot-ask:") || item.id.0.starts_with("cloud-ask:"))
        && item.status != AttentionStatus::Open
        && item.answer.is_some()
        && item.resolution.is_none()
        && !item.is_by_policy()
}

/// 判断待ちの出し手の種類。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AskSenderKind {
    /// 企画の bot。
    Bot,
    /// Track のクラウドのエージェント。
    CloudTrack,
}

/// 判断待ちの出し手。
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct AskSender {
    pub kind: AskSenderKind,
    /// bot の ID か Track の ID。
    pub id: String,
}

/// 判断の材料の質を数えたもの。割合（%、切り捨て）は、もとの件数が [`MATERIAL_PERCENT_MIN`] 件に
/// 届かなければ省く。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MaterialCounts {
    /// 人に出した判断待ち。
    pub asked: u32,
    /// そのうち、材料がどれか欠けていたもの（[`crate::PacketGap`]）。
    pub incomplete: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete_percent: Option<u32>,
    /// 出したもののうち、人が答えたか取り下げたもの（[`MaterialStats::decided_since`] から。夜に Deck が答えた
    /// ものは入らない）。
    pub decided: u32,
    /// そのうち、あとで「材料が足りなかった」と付いたもの。
    pub short: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_percent: Option<u32>,
    /// 人に出す前に、材料の欠けで差し戻した数（[`MaterialStats::sent_back_since`] から）。
    pub sent_back: u32,
    /// 同じ期間に出そうとした数（出したもの ＋ 差し戻したもの）のうち、差し戻した割合。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_back_percent: Option<u32>,
}

/// `part` の `whole` に対する割合（%、切り捨て）。`whole` が少なければ `None`。
pub fn material_percent(part: u32, whole: u32) -> Option<u32> {
    (whole >= MATERIAL_PERCENT_MIN)
        .then(|| u32::try_from(u64::from(part) * 100 / u64::from(whole)).unwrap_or(100))
}

impl MaterialCounts {
    /// 画面と CLI に出す1行。「判断 10 件のうち、あとで不足 1（10%）・出した 12 件のうち、欠け 3（25%）・
    /// 差し戻し 2（14%）」。
    pub fn text(&self) -> String {
        let share = |count: u32, percent: Option<u32>| match percent {
            Some(percent) => format!("{count}（{percent}%）"),
            None => count.to_string(),
        };
        format!(
            "判断 {} 件のうち、あとで不足 {}・出した {} 件のうち、欠け {}・差し戻し {}",
            self.decided,
            share(self.short, self.short_percent),
            self.asked,
            share(self.incomplete, self.incomplete_percent),
            share(self.sent_back, self.sent_back_percent),
        )
    }
}

/// 出し手1つの材料の質。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SenderMaterial {
    pub sender: AskSender,
    /// 企画か Track の名前。もうなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub counts: MaterialCounts,
}

impl SenderMaterial {
    /// 出し手の呼び名（「bot（Deck）」「クラウド（入口を直す）」）。
    pub fn label(&self) -> String {
        let kind = match self.sender.kind {
            AskSenderKind::Bot => "bot",
            AskSenderKind::CloudTrack => "クラウド",
        };
        format!(
            "{kind}（{}）",
            self.name.as_ref().unwrap_or(&self.sender.id)
        )
    }
}

/// 判断の材料の質（`GET /v2/attention-stats` の `material`、#226）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MaterialStats {
    pub total: MaterialCounts,
    /// 出し手ごと。出そうとした数の多い順。
    pub senders: Vec<SenderMaterial>,
    /// `decided` を数え始めた時刻（印を付けられるようになった時刻）。前の判断は、印を付けたものだけ数える。
    pub decided_since: Timestamp,
    /// 差し戻しを数え始めた時刻。
    pub sent_back_since: Timestamp,
}

impl MaterialStats {
    /// 出し手ごとの行を `max` 件まで。残りがあれば、最後に数だけを足す（Web と CLI で同じ文にする）。
    pub fn sender_lines(&self, max: usize) -> Vec<String> {
        let mut lines: Vec<String> = self
            .senders
            .iter()
            .take(max)
            .map(|row| format!("{}：{}", row.label(), row.counts.text()))
            .collect();
        let rest = self.senders.len().saturating_sub(max);
        if rest > 0 {
            lines.push(format!("ほかの出し手 {rest} 件"));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_counts_have_no_percent() {
        assert_eq!(material_percent(0, 0), None);
        assert_eq!(material_percent(4, 4), None);
        assert_eq!(material_percent(1, 5), Some(20));
        assert_eq!(material_percent(2, 7), Some(28));
        assert_eq!(material_percent(u32::MAX, u32::MAX), Some(100));
    }

    #[test]
    fn text_leaves_out_missing_percents() {
        let counts = MaterialCounts {
            asked: 12,
            incomplete: 3,
            incomplete_percent: Some(25),
            decided: 4,
            short: 1,
            short_percent: None,
            sent_back: 2,
            sent_back_percent: Some(14),
        };
        assert_eq!(
            counts.text(),
            "判断 4 件のうち、あとで不足 1・出した 12 件のうち、欠け 3（25%）・差し戻し 2（14%）"
        );
    }

    #[test]
    fn labels_fall_back_to_the_id() {
        let mut sender = SenderMaterial {
            sender: AskSender {
                kind: AskSenderKind::CloudTrack,
                id: "t1".into(),
            },
            name: None,
            counts: MaterialCounts::default(),
        };
        assert_eq!(sender.label(), "クラウド（t1）");
        sender.sender.kind = AskSenderKind::Bot;
        sender.name = Some("Deck".into());
        assert_eq!(sender.label(), "bot（Deck）");
    }
}
