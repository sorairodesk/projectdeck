//! 観測の新しさ。観測がない、または古い状態は「未確認」として出し、最後の状態を事実として扱わない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::Timestamp;

/// この秒数以上たった観測は古い（[`Freshness::Stale`]）。300 秒ちょうども古いに入る。
pub const STALE_AFTER_SECS: i64 = 300;

/// 観測の新しさ。判定は [`Freshness::classify`] だけで行う。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Freshness {
    /// 観測から [`STALE_AFTER_SECS`] 秒未満。
    Fresh,
    /// 観測から [`STALE_AFTER_SECS`] 秒以上たった。画面では未確認として出す。
    Stale,
    /// 観測がない、または観測の時刻が `now` より未来（時計のずれか壊れた記録）。
    Unobserved,
}

impl Freshness {
    /// 観測の時刻と現在の時刻から新しさを決める。
    pub fn classify(observed_at: Option<Timestamp>, now: Timestamp) -> Self {
        let Some(observed_at) = observed_at else {
            return Freshness::Unobserved;
        };
        let age = observed_at.secs_until(now);
        if age < 0 {
            Freshness::Unobserved
        } else if age >= STALE_AFTER_SECS {
            Freshness::Stale
        } else {
            Freshness::Fresh
        }
    }

    /// 手元に残っている応答を表示するときの新しさ。
    ///
    /// サービスは `generated_at`（応答を作った時刻）で判定した値を返す。応答を表示し続けるうちに
    /// `generated_at` から [`STALE_AFTER_SECS`] 秒以上たったら、`fresh` を `stale`（未確認）に下げる。
    /// `stale` と `unobserved` はそのまま返す。Swift のアプリも同じ決まりで表示する。
    pub fn for_display(self, generated_at: Timestamp, now: Timestamp) -> Self {
        if self == Freshness::Fresh && generated_at.secs_until(now) >= STALE_AFTER_SECS {
            Freshness::Stale
        } else {
            self
        }
    }

    /// 画面で状態を事実として出してよいか。
    pub fn is_fresh(self) -> bool {
        self == Freshness::Fresh
    }
}

/// どこから観測したか。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ObservationSource {
    /// Deck が持つ `claude -p` の stream-json。
    StreamJson,
    /// `claude agents --json` の一覧。
    AgentsCli,
    /// Claude Code の hooks から届いた通知。
    Hook,
    /// 会話の記録（JSONL）の取り込み。
    Transcript,
    /// GitHub（`gh`）からの取得。
    #[serde(rename = "github")]
    GitHub,
}

/// セッションの1回の観測。名前を `Observation` にしないのは、Swift の Observation フレームワーク
/// （`@Observable`）と型の名前がぶつかるため。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionObservation {
    pub at: Timestamp,
    pub source: ObservationSource,
}
