//! Deck と bot が作業を始めるのを待たせているわけと、始めた・待った数の集計（`GET /v2/start-stats`、#484）。
//!
//! 今は利用者と CLI の読み取りだけに使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`]
//! に入れない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ProjectId, Timestamp, TrackId};

/// 集計のパス。読み取りだけ。
pub const START_STATS_PATH: &str = "/v2/start-stats";
/// 日数を省いたときの値。
pub const START_STATS_DEFAULT_DAYS: u32 = 7;
/// 日数の上限。
pub const START_STATS_MAX_DAYS: u32 = 90;

/// 集計の絞り込み（`GET /v2/start-stats` のクエリ）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartStatsQuery {
    /// さかのぼる日数（1〜[`START_STATS_MAX_DAYS`]）。省けば [`START_STATS_DEFAULT_DAYS`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
}

/// 作業を始めずに待たせているわけ。**並びが、見る順**（いくつも当たるときは、上のものを出す）。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum StartWait {
    /// 採用（Todo・作業中・Preview）されていない。
    NotAdopted,
    /// 待つ間に始めてよい許しがなくなり、利用者の答えを待っている（#236）。
    Approval,
    /// 前の Track が終わっていない。
    Before,
    /// 区画がふさがっている。
    Lane,
    /// bot の一時停止中（#773）。
    Paused,
    /// リポジトリの保護中（#773）。
    Protected,
    /// 版の切り替えの準備中か、切り替えで止めた作業に続きを頼むのが先（#1237）。
    Update,
    /// 作業の失敗が続いて止めた（#1052）。
    Failures,
    /// 企画の判断待ちが多い（#272）。
    Attention,
    /// 同じ Track の会話の手が空くか、止まった会話に頼んだ続きの結果が出るのを待っている（#683）。
    SessionBusy,
    /// 企画ごとの上限。
    ProjectCap,
    /// 企画が選んだハーネスを読めない（#296）。
    Harness,
    /// 端末の枠が埋まっているか、機械が重い（#807）。
    Host,
    /// 端末につながらない。
    Unreachable,
    /// 端末に作業フォルダを用意できず、やり直しを待っているか、画面から足した企画の clone を用意している途中（#419）。
    Folder,
    /// 企画の Claude のアカウントを使えない（#646）。
    Account,
    /// Claude の利用枠が切れている（#683）。
    Usage,
    /// 予算の決まりに届いた（#223）。
    Budget,
}

impl StartWait {
    /// 見る順。
    pub const ALL: [Self; 18] = [
        Self::NotAdopted,
        Self::Approval,
        Self::Before,
        Self::Lane,
        Self::Paused,
        Self::Protected,
        Self::Update,
        Self::Failures,
        Self::Attention,
        Self::SessionBusy,
        Self::ProjectCap,
        Self::Harness,
        Self::Host,
        Self::Unreachable,
        Self::Folder,
        Self::Account,
        Self::Usage,
        Self::Budget,
    ];

    /// まだ始める番でないか。`false` は、始めてよいのに待たせているもの。長く Idea に置いた時間を、待たせた時間に
    /// 混ぜないように分ける。
    pub fn preparing(self) -> bool {
        matches!(
            self,
            Self::NotAdopted | Self::Approval | Self::Before | Self::Lane
        )
    }
}

/// 待っていた作業を、始めずに待つのをやめたわけ。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum StartDrop {
    /// Track がなくなったか、しまわれた。
    Gone,
    /// Track が Done に入った。
    Done,
    /// 待つ間に、採用の列から外れた。
    Unadopted,
    /// 別に作業が始まっていた。
    AlreadyStarted,
    /// 自動で始める設定か、頼みが取り消された。
    Cancelled,
    /// 待っても始められないわけで断られた。
    Refused,
}

/// 集計（`GET /v2/start-stats` の応答）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartStats {
    pub days: u32,
    /// 数えた期間の始まり（含む）。
    pub since: Timestamp,
    pub until: Timestamp,
    /// 記録に残っている、いちばん古い時刻。`since` より新しければ、その前は記録がなくて数えていない。1件もなければ
    /// 省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest: Option<Timestamp>,
    /// 今待っている作業。始める番のものを始める順に並べ、準備中のものを後ろに置く。
    pub waiting: Vec<StartWaiting>,
    /// 企画ごと（ID の順）。上限を書いてあるか、動いているか、期間の中に始めたかやめたもののある企画だけ。
    pub projects: Vec<StartProject>,
    /// 上限の設定（`start-policy.json`）のうち、使わなかった所とわけ。なければ空。
    pub policy_problems: Vec<String>,
}

/// 今待っている作業1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartWaiting {
    pub track: TrackId,
    pub title: String,
    pub project: ProjectId,
    pub reason: StartWait,
    /// 待ち始めた時刻。わけが変わっても、始めるかやめるまでは変わらない。
    pub since: Timestamp,
    /// 始める順の何番目か（1から）。準備中のものには付けない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<u32>,
}

/// 1つの企画の集計。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartProject {
    pub project: ProjectId,
    /// 同時に動かす作業の上限（0 なら自動では始めない）。なければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_running: Option<u32>,
    /// 今動いている作業の数（待機中は数えない。利用者が始めたものも入る）。
    pub running: u32,
    /// Deck と bot が始めた数。
    pub started: u32,
    /// `started` のうち、始めてよいのに待たせてから始めた数。
    pub waited: u32,
    /// 始めずにやめた数。
    pub dropped: u32,
    /// わけごとの、待った数と時間（見る順）。期間の中に始めたか、やめたものの分だけ。
    pub reasons: Vec<StartReasonTally>,
}

/// 待ったわけ1つの集計。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartReasonTally {
    pub reason: StartWait,
    /// このわけで待ったことのある作業の数。
    pub count: u32,
    /// 待った時間の合計（秒）。
    pub secs: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一覧と、比べたときの順がずれると、出すわけが変わる。
    #[test]
    fn the_list_is_in_the_order_they_are_looked_at() {
        assert!(StartWait::ALL.is_sorted());
        let names: std::collections::BTreeSet<String> = StartWait::ALL
            .iter()
            .map(|wait| serde_json::to_string(wait).unwrap())
            .collect();
        assert_eq!(names.len(), StartWait::ALL.len());
        // 準備のものは、待たせているものより先に見る。
        assert!(StartWait::ALL.is_sorted_by_key(|wait| !wait.preparing()));
    }
}
