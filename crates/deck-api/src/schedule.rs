//! 決めた時刻や出来事で、Idea の Track を1つ作る「予定」（#843）。
//!
//! - 予定を書けるのは、Deck の画面を開いている人だけ。書き込みと「試す」には [`SCREEN_HEADER`] が要り、
//!   API のトークン（`Authorization: Bearer`）では断る。
//! - 確かめのコマンドは秘密を含みうるので、人の画面でない読み取りには返さない（[`Schedule::check`]）。
//!
//! 今は Web 版だけが使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に
//! 入れない。パスは [`schedule_paths`] に置く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ProjectId, RepoRef, Timestamp, TrackId};

/// パス。書き込みの応答は、どれも書いたあとの [`ScheduleList`]。
pub mod schedule_paths {
    /// 企画の予定の一覧（`GET`、`?project=…`）と、作る・直す（`POST`、本文は
    /// [`super::SetScheduleRequest`]）。
    pub const SCHEDULES: &str = "/v2/schedules";
    /// 消す（`POST`、本文は [`super::ScheduleRef`]）。作った Track は残る。
    pub const REMOVE: &str = "/v2/schedules/remove";
    /// 企画の予定を全部止める・解く（`POST`、本文は [`super::StopSchedulesRequest`]）。
    pub const STOP: &str = "/v2/schedules/stop";
    /// 別の場所から写した予定を、この Deck で動かす（`POST`、本文は [`super::ScheduleQuery`]）。
    pub const ACCEPT: &str = "/v2/schedules/accept";
    /// 確かめのコマンドをその場で1回動かす（`POST`、本文は [`super::ScheduleRef`]。応答は
    /// [`super::ScheduleTest`]）。Track も記録も作らない。
    pub const CHECK: &str = "/v2/schedules/check";
}

/// Deck の画面だけが付ける見出し。値は使う口ごとに違う。
pub const SCREEN_HEADER: &str = "x-deck-screen";
/// 予定の口での [`SCREEN_HEADER`] の値。
pub const SCHEDULES_SCREEN: &str = "schedules";
/// 作業を始める口と、会話・スレッドへの発言の口での [`SCREEN_HEADER`] の値（#1455）。なくても受けるが、bot の停止中に
/// 起こすのは、これの付いた画面の人の要求だけ。
pub const SESSIONS_SCREEN: &str = "sessions";

/// 企画ごとの予定の数の上限と、全部の上限。
pub const SCHEDULES_PER_PROJECT: usize = 20;
pub const SCHEDULES_MAX: usize = 100;
/// 名前・題・頼みの文・コマンドの長さの上限（文字）。
pub const SCHEDULE_NAME_CHARS: usize = 40;
pub const SCHEDULE_TITLE_CHARS: usize = 100;
pub const SCHEDULE_BODY_CHARS: usize = 4000;
pub const SCHEDULE_COMMAND_CHARS: usize = 2000;
/// 確かめのコマンドにかけてよい秒数の範囲と、画面の最初の値。
pub const SCHEDULE_CHECK_SECS: std::ops::RangeInclusive<u32> = 5..=300;
pub const SCHEDULE_CHECK_SECS_DEFAULT: u32 = 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleQuery {
    pub project: ProjectId,
}

/// 曜日。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleDay {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

/// いつ動かすか。時刻は `HH:MM` で、サービスの PC の時間帯。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTrigger {
    Daily {
        time: String,
    },
    Weekly {
        days: Vec<ScheduleDay>,
        time: String,
    },
    /// `day` は 1〜31。その月にない日は月末にする。
    Monthly {
        day: u8,
        time: String,
    },
    /// Issue につないだ PR が開いた。予定のリポジトリを見る。
    PrOpened,
    /// ブランチの CI が緑から赤に変わった。`ignore` は、落ちても赤と数えない job の名前。
    BranchRed {
        branch: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ignore: Vec<String>,
    },
}

/// 動かす前の確かめ。標準出力に何か出れば続け、何も出なければその回は終わる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleCheck {
    /// `sh -c` に渡す。サービスの PC で、サービスと同じ利用者の権限で動く。
    pub command: String,
    pub timeout_secs: u32,
}

/// 予定を作る・直す。直すときは全部の欄を送る。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetScheduleRequest {
    pub project: ProjectId,
    /// 直す予定。省けば新しく作る。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// 直すときに要る、画面が読んだ [`Schedule::generation`]。今の値と違えば `Conflict`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// 企画の中で重ならない名前。Track のタグにも使う。
    pub name: String,
    pub enabled: bool,
    pub trigger: ScheduleTrigger,
    /// 作る Track の題。日付を後ろに足す。
    pub title: String,
    /// 頼みの文。Track のスレッドに書く。
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<ScheduleCheck>,
    /// Track を作ったあと、bot に下調べを頼むか。
    #[serde(default)]
    pub wake_bot: bool,
}

/// 予定1つを指す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleRef {
    pub project: ProjectId,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StopSchedulesRequest {
    pub project: ProjectId,
    pub stopped: bool,
}

/// 企画の予定の一覧。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleList {
    pub project: ProjectId,
    pub schedules: Vec<Schedule>,
    /// この版では動かせない予定（新しい版で作ったものなど）。消すことだけできる。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown: Vec<UnknownSchedule>,
    /// この企画の予定を全部止めてある。
    pub stopped: bool,
    /// 別の場所の Deck から写したファイルなので、全部の企画で止めてある。
    pub moved: bool,
    /// サービスの PC の今の時刻（`YYYY-MM-DDTHH:MM`）と時間帯（`+09:00`）。
    pub now: String,
    pub zone: String,
    /// マージキューが merge する先のブランチ。CI を見る予定の、ブランチの最初の値にする。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// この要求の相手が予定を書けない理由。書けるなら `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<String>,
    /// 予定のファイルを読めない・書けない理由。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnknownSchedule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// 予定1つと、その様子。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Schedule {
    pub id: String,
    /// 利用者が決める欄を変えるたびに進む番号。
    pub generation: u64,
    pub name: String,
    pub enabled: bool,
    pub trigger: ScheduleTrigger,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoRef>,
    /// 人の画面でない読み取りには入れない（あるかは [`Schedule::has_check`] で分かる）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<ScheduleCheck>,
    pub has_check: bool,
    /// 確かめのコマンドを最後に変えた時刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_changed_at: Option<Timestamp>,
    pub wake_bot: bool,
    /// 次の回（場所の時刻、`YYYY-MM-DDTHH:MM`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// 今、動かさずに待っている（止めてある）理由。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
    /// 回が動いている途中。
    pub running: bool,
    /// 最後に作った Track。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_track: Option<TrackId>,
    /// 新しい順の記録。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<ScheduleRun>,
}

/// 1回の終わり方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleOutcome {
    /// 確かめのコマンドが何も出さなかった。AI は動いていない。
    Nothing,
    /// Track を作った。
    Made,
    /// 前の回の Track が終わっていないので、作らなかった。
    Skipped,
    /// コマンドが失敗したか、Track を作れなかった。
    Failed,
    /// 動いている間に、利用者が予定を変えた。
    Cancelled,
}

/// 1回の記録。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleRun {
    /// 終わった時刻。
    pub at: Timestamp,
    /// どの回か（場所の時刻）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    /// まとめた回の数。止まっていた間の回をまとめたときは2以上。
    pub merged: u32,
    pub outcome: ScheduleOutcome,
    /// 理由や、コマンドの標準エラーの終わり。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackId>,
    /// 確かめのコマンドにかかった秒数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_secs: Option<u32>,
    /// bot に下調べを頼んだか。
    #[serde(default)]
    pub asked_bot: bool,
}

/// 確かめのコマンドを試した結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleTest {
    pub result: ScheduleTestResult,
    /// 失敗したわけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// 秘密の形は伏せてある。
    pub stdout: String,
    pub stderr: String,
    pub secs: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleTestResult {
    /// 何か出た。本番の回なら Track を作る。
    Found,
    /// 何も出なかった。
    Nothing,
    Failed,
}
