//! 判断の答え合わせの集計（`GET /v2/calibration-stats`、#216 の②）。
//!
//! サービスは週に1回、採用して終えた Track と見送った Idea が当たりだったかを1つの判断待ちで聞く
//! （#216 の①、`calibration:<時刻>`）。ここでは、その答えを期間と企画ごとに数える。
//!
//! - 当たり：その選択肢が選ばれた（採用は「やってよかった」、見送りは「見送ってよかった」）。
//! - 外れ：答えたが、その選択肢は選ばれなかった（「どれも当たりではなかった」を選んだときは全部が外れ）。
//! - 答えなし：答えずに閉じた（期限で取り下げた、など）。
//! - 待ち：答え合わせがまだ開いている。
//! - 期間：答え合わせを開いた時刻で分ける。週は今から7日ずつさかのぼった区切り（暦の週ではない）。
//! - 率は答えたもの（当たり＋外れ）だけで出し、%（切り捨て）で返す。答えたものがなければ省く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{ProjectId, Timestamp};

/// 答え合わせの集計のパス。読み取りだけ。
pub const CALIBRATION_STATS_PATH: &str = "/v2/calibration-stats";

/// 週の数を省いたときの値（直近4週）。
pub const CALIBRATION_STATS_DEFAULT_WEEKS: u32 = 4;

/// 週の数の上限（サービスが覚えている答え合わせは2年分まで）。
pub const CALIBRATION_STATS_MAX_WEEKS: u32 = 104;

/// 答え合わせの集計の絞り込み（`GET /v2/calibration-stats` のクエリ）。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CalibrationStatsQuery {
    /// 数える週の数（1〜[`CALIBRATION_STATS_MAX_WEEKS`]）。省けば [`CALIBRATION_STATS_DEFAULT_WEEKS`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weeks: Option<u32>,
    /// この企画の判断だけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
}

/// 答え合わせの集計（`GET /v2/calibration-stats` の応答）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CalibrationStats {
    /// 数えた週の数。
    pub weeks: u32,
    /// 数えた期間の始まり（含む）。
    pub since: Timestamp,
    /// 数えた期間の終わり（数えた時刻。ちょうどこの時刻に開いた回は含む）。
    pub until: Timestamp,
    /// 絞り込んだ企画。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 期間の全部。
    pub total: CalibrationTally,
    /// 週ごと（古い順、`weeks` 件）。聞いたものがない週も入る。
    pub by_week: Vec<CalibrationWeek>,
    /// 企画ごと（企画の名前の順）。聞いたもののある企画だけ。
    pub by_project: Vec<CalibrationProject>,
}

/// 1週の集計。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CalibrationWeek {
    /// 週の始まり（含む）。
    pub since: Timestamp,
    /// 週の終わり（含まない。最後の週だけは `until` ちょうどを含む）。
    pub until: Timestamp,
    pub tally: CalibrationTally,
}

/// 1つの企画の集計。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CalibrationProject {
    pub project: ProjectId,
    pub tally: CalibrationTally,
}

/// 採用と見送りの集計と、その率。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CalibrationTally {
    /// 採用して終えた Track。
    pub adopted: CalibrationCounts,
    /// 見送った Idea。
    pub declined: CalibrationCounts,
    /// 的中率：採用して良かった割合（%、切り捨て）。採用で答えたものがなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopted_hit_percent: Option<u32>,
    /// 取りこぼし率：見送って良くなかった割合（%、切り捨て）。見送りで答えたものがなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declined_miss_percent: Option<u32>,
}

/// 件数。`asked` は `hits`・`misses`・`unanswered`・`open` の合計。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CalibrationCounts {
    /// 聞いた数。
    pub asked: u32,
    /// 当たり。
    pub hits: u32,
    /// 外れ（「どれも当たりではなかった」を含む）。
    pub misses: u32,
    /// 答えなし（期限で取り下げた、など）。
    pub unanswered: u32,
    /// まだ答えを待っている。
    pub open: u32,
}

impl CalibrationCounts {
    /// 答えたもの（当たり＋外れ）。
    pub fn answered(&self) -> u32 {
        self.hits + self.misses
    }
}

/// `part` / `whole` の %（切り捨て）。`whole` が 0 なら `None`。
fn percent(part: u32, whole: u32) -> Option<u32> {
    (whole > 0).then(|| (u64::from(part) * 100 / u64::from(whole)) as u32)
}

impl CalibrationTally {
    /// 件数から率を入れ直す。
    pub fn with_percents(mut self) -> Self {
        self.adopted_hit_percent = percent(self.adopted.hits, self.adopted.answered());
        self.declined_miss_percent = percent(self.declined.misses, self.declined.answered());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percents_count_only_answered_ones_and_round_down() {
        let tally = CalibrationTally {
            adopted: CalibrationCounts {
                asked: 5,
                hits: 2,
                misses: 1,
                unanswered: 1,
                open: 1,
            },
            declined: CalibrationCounts {
                asked: 2,
                unanswered: 2,
                ..CalibrationCounts::default()
            },
            ..CalibrationTally::default()
        }
        .with_percents();
        assert_eq!(tally.adopted_hit_percent, Some(66));
        assert_eq!(tally.declined_miss_percent, None);
    }
}
