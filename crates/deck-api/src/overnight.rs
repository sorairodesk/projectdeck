//! おやすみモード（#412）。利用者が寝ている間、やり直せる判断待ちは Deck が推す案で決めて進め、
//! やり直せない判断待ちは朝まで待たせる。種類ごとの扱いは `docs/overnight-mode.md`。
//!
//! 利用者が画面で ON にし、終わる時刻が来るか OFF にすると終わる。終わる時刻は画面が端末の時間帯で
//! 計算して渡す（サービスは時間帯を持たない）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{AttentionId, AttentionItem, Timestamp};

/// 終わる時刻の上限（時間）。終わる時刻は、ON にする（または送り直す）その時から、この長さまで。
/// 送り直して延ばすのは利用者の操作なので、延ばした分の長さは問わない。
pub const MAX_OVERNIGHT_HOURS: i64 = 24;

/// おやすみモードの今の状態（`GET /v2/overnight`、`POST /v2/overnight` の応答）。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OvernightMode {
    /// ON の間の夜。`until` は終わる予定の時刻。OFF なら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<OvernightSpan>,
    /// 最後に終わった夜。`until` は実際に終わった時刻（予定より早く OFF にしたらその時刻）。朝のまとめは
    /// この範囲の判断待ちから作る。まだ一度も終わっていなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<OvernightSpan>,
}

/// おやすみモードの1晩の範囲。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OvernightSpan {
    /// ON にした時刻。
    pub since: Timestamp,
    /// 終わる時刻（ON の間は予定、終わった夜は実際の時刻）。
    pub until: Timestamp,
}

impl OvernightSpan {
    /// `at` がこの夜の中か（`since` を含み、`until` は含まない）。
    pub fn contains(&self, at: Timestamp) -> bool {
        self.since <= at && at < self.until
    }
}

/// おやすみモードを ON・OFF にする（`POST /v2/overnight`）。利用者の操作だけで、bot の道具には出さない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetOvernightRequest {
    /// ON にするか。`false` は OFF にする（OFF の間に送っても何も変えない）。
    pub on: bool,
    /// ON にするときに要る、終わる時刻。今より後で、今から [`MAX_OVERNIGHT_HOURS`] 時間まで。ON の間に
    /// 送ると、始めた時刻はそのままで終わる時刻だけを変える。OFF にするときは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
}

/// おやすみモードで Deck が決めた判断1件の戻し方。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OvernightUndo {
    /// 戻し方を書いた判断待ち（[`OvernightSummary::decided`] の ID）。
    pub attention: AttentionId,
    /// 戻し方（利用者が読む1〜2文）。
    pub how: String,
}

/// 最後に終わった夜のまとめ（`GET /v2/overnight/summary`）。夜が終わると、件数だけを携帯の通知でも1通
/// 送る。中身は、その夜のあいだに開いたか閉じた判断待ちと、期限が来ても進めずに待たせた質問で、古い順。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OvernightSummary {
    /// まとめた夜。
    pub night: OvernightSpan,
    /// 夜のあいだに開き、今も利用者の答えを待っている判断待ちと、前から開いていて、期限が
    /// 来ても推す案で進めずに待たせている質問。止まりとぶつかりの知らせは
    /// `notices` に分ける。
    pub waiting: Vec<AttentionItem>,
    /// 夜のあいだに、おやすみモードで Deck が答えた判断待ち（`docs/overnight-mode.md` の表で「決める」
    /// もの）。`answer` が何を選んだか。
    #[serde(default)]
    pub decided: Vec<AttentionItem>,
    /// `decided` の判断ごとの戻し方（`attention` が `decided` の ID）。戻し方を書けないものは載せない。
    #[serde(default)]
    pub undo: Vec<OvernightUndo>,
    /// 夜のあいだに、答えがないまま期限が来て断った権限の確認。
    pub declined: Vec<AttentionItem>,
    /// 夜のあいだに、答えがないまま期限が来て、決めておいた扱い（`on_timeout`）どおりに Deck が閉じた
    /// 判断待ち（推す案で進めたものと、取り消したもの）。権限の確認は `declined` に分ける。
    pub timed_out: Vec<AttentionItem>,
    /// 夜のあいだに出た、開発の止まりと作業のぶつかりの知らせ（今も開いているものも閉じたものも）。
    pub notices: Vec<AttentionItem>,
}
