//! 実行が「遅い」と警告するしきい値と、遅かった実行の記録（#1769）。
//!
//! 数えるのは、作業セッションが「作業中」になってから、そのまま続いている時間。許可待ち・回答待ち・
//! 中断を挟むと数え直す。カードの欄は [`crate::TrackCard::running_since`] と
//! [`crate::TrackCard::slow_at`]。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{IdempotencyKey, ProjectId, SessionId, Timestamp, TrackId};

/// しきい値を保存していない企画の、「遅い」にするまでの分。
pub const DEFAULT_SLOW_RUN_MINUTES: u32 = 30;

/// 企画で選ぶ、「遅い」の警告のしかた。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum SlowRunThreshold {
    /// この分数を超えて続いた実行を「遅い」にする。1 以上で、0 は `Invalid`。
    Minutes(u32),
    /// 警告しない。カードの `slow_at` を省き、記録もしない。
    Off,
}
crate::adjacent::adjacent_deserialize!(SlowRunThreshold, content = "data", {
    "minutes" => Minutes(u32),
    "off" => Off,
});

/// 企画の「遅い」のしきい値。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlowRunSetting {
    pub project: ProjectId,
    /// 省くと保存していない（[`DEFAULT_SLOW_RUN_MINUTES`] 分で警告する）。警告しない企画は
    /// [`SlowRunThreshold::Off`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<SlowRunThreshold>,
}

/// `GET /v2/slow-run-settings` の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlowRunSettingList {
    /// 保存していない企画の分（[`DEFAULT_SLOW_RUN_MINUTES`]）。画面はこの値を既定として出す。
    pub default_minutes: u32,
    /// 保存してある企画の設定。ここにない企画は、`default_minutes` で警告する。
    pub settings: Vec<SlowRunSetting>,
}

/// `POST /v2/slow-run-settings`。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetSlowRunSettingRequest {
    pub project: ProjectId,
    /// 省くと、保存を消して既定に戻す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<SlowRunThreshold>,
    pub idempotency_key: IdempotencyKey,
}

/// 「遅い」の警告が出た実行1回の記録。同じ Track・セッション・始まりの記録は1つだけ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlowRun {
    pub track: TrackId,
    pub session: SessionId,
    /// 作業中が続き始めた時刻。
    pub running_since: Timestamp,
    /// 警告した時点のしきい値（分）。あとで設定を変えても変わらない。
    pub threshold_minutes: u32,
    /// 警告を記録した時刻。
    pub noticed_at: Timestamp,
    /// 作業中でなくなった時刻。まだ続いていれば省く。遅れた長さは、この時刻と `running_since` の差から
    /// `threshold_minutes` を引いたもの。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
}

/// `GET /v2/slow-runs` の問い合わせ。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlowRunQuery {
    /// この Track の記録だけ。省くと全部の Track。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackId>,
}

/// `GET /v2/slow-runs` の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlowRunList {
    /// 始まりの新しい順。
    pub runs: Vec<SlowRun>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// 保存していない（欄がない）ことと「警告しない」は、別の値として読み書きする。
    #[test]
    fn unsaved_and_off_are_different_settings() {
        let unsaved: SlowRunSetting = serde_json::from_value(json!({"project": "p"})).unwrap();
        assert_eq!(unsaved.threshold, None);
        assert_eq!(
            serde_json::to_value(&unsaved).unwrap(),
            json!({"project": "p"})
        );

        let off = json!({"project": "p", "threshold": {"kind": "off"}});
        let setting: SlowRunSetting = serde_json::from_value(off.clone()).unwrap();
        assert_eq!(setting.threshold, Some(SlowRunThreshold::Off));
        assert_eq!(serde_json::to_value(&setting).unwrap(), off);
    }
}
