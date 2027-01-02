//! 判断待ちの「あとで見る」（スヌーズ）の、純粋な決め事。
//!
//! 今は答えられない判断待ちを、決めた時刻まで一覧から外しておく。外したことは端末の中
//! （localStorage、[`STORAGE_KEY`]）にだけ持ち、サービスには送らない。なので iPhone と Mac では
//! 分かれ、判断待ちそのもの（相手のエージェントが待っていること）は何も変わらない。
//!
//! 時刻が来たかは、画面が1分ごとに進める時計（と、描くとき）で決める。判断待ちごとのタイマーは持たない。
//! 時刻が来た判断待ちは、そのまま普通の判断待ちとして一覧に戻る。
//!
//! 件数の決まり：判断待ちの数として出すのは「開いている判断待ちのうち、この端末でスヌーズしていないもの」
//! （[`shown`]・[`shown_count`]）。この端末で数えるもの（判断待ちの画面、Deck の一番上の帯、右の欄、
//! 左の欄とタブの札、企画のプレートと企画の画面の判断待ちの数、bot の欄を取り直すきっかけ）は、どれも
//! この決まりで数える。看板の Track カードの「判断待ち」（`waiting`）と bot の報告の中身は、サービスが
//! 返す開いている判断待ち（`open_attention`）をそのまま使い、スヌーズを引かない（端末ごとに違う
//! 見せ方を、サービスの数には混ぜない）。
//!
//! 保存は、ほかのタブと同時に書いても消し合わないよう、書くたびに保存先を読み直し、その操作だけを
//! 当てて書く（`crate::view` の側）。ほかのタブが書いたものは `storage` の出来事で読み直す。
//! 各スヌーズには、スヌーズしたときの状態の版（`rev`）を持たせ、「もう開いていない」で捨てるのは、
//! それより新しい版の状態に判断待ちが無いときだけにする（裏から戻ったばかりのタブの古い状態で、
//! ほかのタブが今スヌーズしたものを捨てない）。

use crate::sort::SmallSort;
use std::collections::{BTreeMap, HashSet};

use deck_api::{
    AttentionId, AttentionItem, AttentionKind, PERMISSION_WAIT_SECS, Rev, TimeoutDefault,
    Timestamp, is_held_permission,
};
use serde::{Deserialize, Serialize};

/// 保存先（localStorage）の名前。1つの名前に、スヌーズ中の判断待ちをまとめて書く。
pub const STORAGE_KEY: &str = "deck-web.attention-snooze";

/// 覚えておくスヌーズの数の上限。超えたら、スヌーズしたのが古いものから捨てる。
pub const MAX_ENTRIES: usize = 100;

/// スヌーズしてからこれだけたったもの、戻す時刻がこれより先のものは捨てる（7日、秒）。
pub const MAX_AGE_SECS: i64 = 7 * 86_400;

/// 覚えておく判断待ちの ID の長さの上限（バイト）。これより長い ID はスヌーズしない。
/// 上限の数と合わせて、保存する大きさを数十 KB に抑える。
pub const MAX_ID_BYTES: usize = 200;

/// 一覧で期限の近い順に先に出す、期限までの間（秒）。期限を過ぎて待っているものも先に出す。
pub const URGENT_SECS: i64 = DAY;

/// 「期限の前」に戻すとき、期限よりどれだけ前に戻すか（秒）。
pub const DEADLINE_LEAD_SECS: i64 = 5 * 60;

/// 「期限の前」に戻す時刻が、今からこれより近ければ出さない（秒）。
const MIN_SNOOZE_SECS: i64 = 60;

/// 保存の形の版。変えたら、前の版のものは読まずに捨てる。
const VERSION: u32 = 1;

/// 1件のスヌーズ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snooze {
    /// 一覧に戻す時刻（UNIX 秒）。
    pub until: i64,
    /// スヌーズした時刻（UNIX 秒）。古いものから捨てるのに使う。
    pub at: i64,
    /// スヌーズしたときに画面が持っていた状態の版（[`deck_api::StateSnapshot::rev`]）。この版より新しい
    /// 状態に判断待ちが無いときだけ、「もう開いていない」として捨てる。欄がない前のものは 0。
    #[serde(default)]
    pub rev: i64,
}

impl Snooze {
    /// 読んだ値を、ありうる範囲に収める。収まらないもの（時刻として読めない、戻す時刻がスヌーズした
    /// 時刻より前）は `None`。戻す時刻は、スヌーズしてから [`MAX_AGE_SECS`] までに詰める。
    fn sane(self) -> Option<Self> {
        Timestamp::from_unix_secs(self.at)?;
        Timestamp::from_unix_secs(self.until)?;
        (self.at >= 0 && self.until > self.at).then_some(Self {
            until: self.until.min(self.at.saturating_add(MAX_AGE_SECS)),
            at: self.at,
            rev: self.rev.max(0),
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    v: u32,
    items: BTreeMap<String, Snooze>,
}

/// この端末でスヌーズしている判断待ち（ID → スヌーズ）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snoozes {
    items: BTreeMap<String, Snooze>,
}

impl Snoozes {
    /// 保存した文字列から読む。読めないもの、版の違うものは空にする。1件ごとの値は、ありうる範囲に
    /// 収め（[`Snooze::sane`]）、収まらないものと長すぎる ID は捨てる。数は上限までにする。
    pub fn decode(raw: &str) -> Self {
        let mut snoozes = match serde_json::from_str::<Stored>(raw) {
            Ok(stored) if stored.v == VERSION => Self {
                items: stored
                    .items
                    .into_iter()
                    .filter(|(id, _)| !id.is_empty() && id.len() <= MAX_ID_BYTES)
                    .filter_map(|(id, snooze)| Some((id, snooze.sane()?)))
                    .collect(),
            },
            _ => Self::default(),
        };
        snoozes.cap(None);
        snoozes
    }

    /// 保存する文字列。空なら `None`（保存先から消す）。
    pub fn encode(&self) -> Option<String> {
        if self.items.is_empty() {
            return None;
        }
        serde_json::to_string(&Stored {
            v: VERSION,
            items: self.items.clone(),
        })
        .ok()
    }

    /// 覚えているスヌーズの数（時刻が来たものも、片付けるまでは数える）。
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// スヌーズ中なら、一覧に戻す時刻。時刻が来たもの、スヌーズしていないものは `None`。
    pub fn until(&self, id: &AttentionId, now: Timestamp) -> Option<Timestamp> {
        let snooze = self.items.get(&id.0)?;
        (snooze.until > now.unix_secs())
            .then(|| Timestamp::from_unix_secs(snooze.until))
            .flatten()
    }

    /// スヌーズ中か（時刻がまだ来ていないか）。
    pub fn is_snoozed(&self, id: &AttentionId, now: Timestamp) -> bool {
        self.until(id, now).is_some()
    }

    /// `until` まで一覧から外す。`rev` はいま画面が持っている状態の版。同じ判断待ちのスヌーズは
    /// 置き換える。過去の時刻、遠すぎる時刻、長すぎる ID は覚えない（`false`）。数が上限を超えたら、
    /// 古いものから捨てる。
    pub fn snooze(&mut self, id: &AttentionId, until: Timestamp, now: Timestamp, rev: Rev) -> bool {
        let (until, now) = (until.unix_secs(), now.unix_secs());
        if id.0.is_empty()
            || id.0.len() > MAX_ID_BYTES
            || until <= now
            || until.saturating_sub(now) > MAX_AGE_SECS
        {
            return false;
        }
        self.items.insert(
            id.0.clone(),
            Snooze {
                until,
                at: now,
                rev: rev.0.max(0),
            },
        );
        self.cap(Some(&id.0));
        true
    }

    /// いますぐ一覧に戻す。スヌーズしていたら `true`。
    pub fn wake(&mut self, id: &AttentionId) -> bool {
        self.items.remove(&id.0).is_some()
    }

    /// 要らなくなったスヌーズを捨てる。何か捨てたら `true`。
    ///
    /// - 時刻が来たもの（もう一覧に戻っている）
    /// - スヌーズしてから [`MAX_AGE_SECS`] より古いもの、戻す時刻がそれより先のもの（時計のずれなど）
    /// - `open`（開いている判断待ちと、その状態の版）にもう無いもの。ただし、スヌーズしたときの版より
    ///   新しい状態のときだけ（ほかのタブが、この画面より新しい状態でスヌーズしたものは捨てない）。
    ///   `open` は、サービスから取った今の状態で、前面に戻ったばかりでないときだけ渡す（前回保存した
    ///   状態や、戻ったばかりの古い状態には、あとで開いた判断待ちが無いことがある）
    /// - 数が [`MAX_ENTRIES`] を超えた分（スヌーズしたのが古いものから）
    pub fn prune(&mut self, open: Option<(&[AttentionItem], Rev)>, now: Timestamp) -> bool {
        let now = now.unix_secs();
        let open: Option<(HashSet<&str>, i64)> =
            open.map(|(items, rev)| (items.iter().map(|item| item.id.0.as_str()).collect(), rev.0));
        let before = self.items.len();
        self.items.retain(|id, snooze| {
            let closed = open
                .as_ref()
                .is_some_and(|(open, rev)| *rev > snooze.rev && !open.contains(id.as_str()));
            snooze.until > now
                && now.saturating_sub(snooze.at) <= MAX_AGE_SECS
                && snooze.until.saturating_sub(now) <= MAX_AGE_SECS
                && !closed
        });
        let capped = self.cap(None);
        capped || self.items.len() != before
    }

    /// `unsaved`（この画面で覚えたが保存できなかったもの）を足したもの。同じ判断待ちは、スヌーズしたのが
    /// 新しいほうを使う。
    pub fn merged(&self, unsaved: &Snoozes) -> Snoozes {
        let mut out = self.clone();
        for (id, snooze) in &unsaved.items {
            let newer = out.items.get(id).is_none_or(|have| snooze.at > have.at);
            if newer {
                out.items.insert(id.clone(), *snooze);
            }
        }
        out.cap(None);
        out
    }

    /// `stored`（保存先にあるもの）に無いか、違うもの。保存できなかったときに、画面の中だけで続けるのに使う。
    pub fn unsaved_against(&self, stored: &Snoozes) -> Snoozes {
        Snoozes {
            items: self
                .items
                .iter()
                .filter(|(id, snooze)| stored.items.get(id.as_str()) != Some(snooze))
                .map(|(id, snooze)| (id.clone(), *snooze))
                .collect(),
        }
    }

    /// 数が上限を超えたら、スヌーズしたのが古いものから捨てる。`keep` は捨てない。
    fn cap(&mut self, keep: Option<&str>) -> bool {
        if self.items.len() <= MAX_ENTRIES {
            return false;
        }
        let mut order: Vec<(i64, String)> = self
            .items
            .iter()
            .filter(|(id, _)| Some(id.as_str()) != keep)
            .map(|(id, snooze)| (snooze.at, id.clone()))
            .collect();
        order.small_sort();
        let over = self.items.len() - MAX_ENTRIES;
        for (_, id) in order.into_iter().take(over) {
            self.items.remove(&id);
        }
        true
    }
}

/// 答えの期限と、期限が来たらサービスがすること（deck-service の決まりに合わせる）。期限のないものは `None`。
///
/// 作業セッションの権限の確認は、入っている期限と既定にかかわらず、開いてから
/// [`PERMISSION_WAIT_SECS`]（それより早い期限があればその期限）でいつも断る（`Cancel`）。
pub fn timeout(item: &AttentionItem) -> Option<(Timestamp, TimeoutDefault)> {
    if item.kind == AttentionKind::Permission
        && item.session.is_some()
        && !is_held_permission(&item.id)
    {
        let cap = Timestamp::from_unix_secs(
            item.created_at
                .unix_secs()
                .saturating_add(PERMISSION_WAIT_SECS),
        );
        let deadline = match (item.deadline, cap) {
            (Some(deadline), Some(cap)) => Some(deadline.min(cap)),
            (deadline, cap) => deadline.or(cap),
        };
        return Some((deadline?, TimeoutDefault::Cancel));
    }
    Some((item.deadline?, item.timeout_action()))
}

/// 期限までの近さ。並び（[`sort`]）と同じ区切りで、一覧の札の色を決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    /// 期限を過ぎてまだ開いている（期限で閉じない判断待ち）。
    Overdue,
    /// 期限まで [`URGENT_SECS`] 以内。
    Soon,
    /// それより先。
    Later,
}

/// 一覧の行に出す期限の札。期限が無ければ `None`。
///
/// 「期限切れ（今日 12:10）」「あと 40分（今日 12:50 まで）」「明日 9:00 まで」のように、残りの時間を
/// 近さ（[`Urgency`]）と一緒に返す（#322）。
pub fn deadline_badge(
    item: &AttentionItem,
    now: Timestamp,
    offset_secs: i64,
) -> Option<(String, Urgency)> {
    let (deadline, _) = timeout(item)?;
    let when = when_label(deadline, now, offset_secs);
    let left = deadline.unix_secs() - now.unix_secs();
    Some(if left <= 0 {
        (format!("期限切れ（{when}）"), Urgency::Overdue)
    } else if left <= URGENT_SECS {
        let minutes = (left + 59) / 60;
        let rest = if minutes < 60 {
            format!("{minutes}分")
        } else {
            format!("{}時間", (minutes + 30) / 60)
        };
        (format!("あと {rest}（{when} まで）"), Urgency::Soon)
    } else {
        (format!("{when} まで"), Urgency::Later)
    })
}

/// 一覧の並び。期限が [`URGENT_SECS`] 以内のもの（期限を過ぎて待っているものも）を期限の近い順に先に
/// 出し、残りは新しい順。判断待ちの画面、Deck の一番上の帯、右の欄で同じ並びにする。
pub fn sort(items: &mut [&AttentionItem], now: Timestamp) {
    let now = now.unix_secs();
    items.small_sort_by_key(|item| {
        match timeout(item)
            .map(|(deadline, _)| deadline.unix_secs())
            .filter(|deadline| deadline.saturating_sub(now) <= URGENT_SECS)
        {
            Some(deadline) => (0, deadline, 0),
            None => (1, 0, -item.created_at.unix_secs()),
        }
    });
}
/// 一覧に出す判断待ち（スヌーズ中のものを除く）。並びは [`sort`]。
pub fn shown<'a>(
    items: &'a [AttentionItem],
    snoozes: &Snoozes,
    now: Timestamp,
) -> Vec<&'a AttentionItem> {
    let mut shown: Vec<&AttentionItem> = items
        .iter()
        .filter(|item| !snoozes.is_snoozed(&item.id, now))
        .collect();
    sort(&mut shown, now);
    shown
}

/// 判断待ちの数として出す数（スヌーズ中のものを除く）。
pub fn shown_count(items: &[AttentionItem], snoozes: &Snoozes, now: Timestamp) -> usize {
    items
        .iter()
        .filter(|item| !snoozes.is_snoozed(&item.id, now))
        .count()
}

/// スヌーズ中の判断待ちと、一覧に戻す時刻。戻すのが近い順。
pub fn snoozed<'a>(
    items: &'a [AttentionItem],
    snoozes: &Snoozes,
    now: Timestamp,
) -> Vec<(&'a AttentionItem, Timestamp)> {
    let mut snoozed: Vec<(&AttentionItem, Timestamp)> = items
        .iter()
        .filter_map(|item| Some((item, snoozes.until(&item.id, now)?)))
        .collect();
    snoozed.small_sort_by_key(|(item, until)| (*until, item.id.0.clone()));
    snoozed
}

/// スヌーズしても相手が止まったままの判断待ちか。権限の確認と「止まっている」、作業セッションが
/// 聞いているもの（答えるまで先へ進まない）。保留の確認（#841）は、相手がほかの手順を進めているので違う。
pub fn holds_agent(item: &AttentionItem) -> bool {
    if is_held_permission(&item.id) {
        return false;
    }
    matches!(
        item.kind,
        AttentionKind::Permission | AttentionKind::Blocked
    ) || item.session.is_some()
}

/// いつまで外すかの選び方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Later {
    /// 1時間あと。
    Hour,
    /// 今日の夕方（18時）。
    Evening,
    /// 次の朝（9時）。
    Morning,
    /// 答えの期限の少し前（[`DEADLINE_LEAD_SECS`]）。ほかの選び方が期限のあとになるときだけ出す。
    BeforeDeadline,
}

/// 押せる選び方1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaterChoice {
    pub later: Later,
    pub label: String,
    pub until: Timestamp,
}

/// 夕方として戻す時刻（端末の時間帯の時）。
const EVENING_HOUR: i64 = 18;
/// 朝として戻す時刻（端末の時間帯の時）。
const MORNING_HOUR: i64 = 9;

const DAY: i64 = 86_400;
const HOUR: i64 = 3_600;

/// 押せる選び方。`offset_secs` は端末の時間帯の UTC からの差（秒）。
///
/// 差は今の時刻のものだけを使う（夏時間の切り替わりをまたぐ「明日の朝」は、1時間ずれることがある）。
///
/// 「今日の夕方」は、夕方まで1時間より余裕があるときだけ出す（1時間と変わらないため）。
/// 朝の1時間前（8時）より前なら、「朝」は明日ではなくその日の朝（9時）にする。
pub fn choices(now: Timestamp, offset_secs: i64) -> Vec<LaterChoice> {
    let secs = now.unix_secs();
    let local = secs + offset_secs;
    let midnight = local.div_euclid(DAY) * DAY - offset_secs;
    let hour = local.rem_euclid(DAY) / HOUR;
    let at = |secs: i64| Timestamp::from_unix_secs(secs);
    let mut out = Vec::new();
    if let Some(until) = at(secs + HOUR) {
        out.push(LaterChoice {
            later: Later::Hour,
            label: "1時間".to_owned(),
            until,
        });
    }
    let evening = midnight + EVENING_HOUR * HOUR;
    if evening - secs > HOUR
        && let Some(until) = at(evening)
    {
        out.push(LaterChoice {
            later: Later::Evening,
            label: format!("今日の夕方（{EVENING_HOUR}:00）"),
            until,
        });
    }
    let (morning, label) = if hour < MORNING_HOUR - 1 {
        (midnight + MORNING_HOUR * HOUR, "今日の朝")
    } else {
        (midnight + DAY + MORNING_HOUR * HOUR, "明日の朝")
    };
    if let Some(until) = at(morning) {
        out.push(LaterChoice {
            later: Later::Morning,
            label: format!("{label}（{MORNING_HOUR}:00）"),
            until,
        });
    }
    out
}

/// 判断待ち1件に押せる選び方。答えの期限で閉じる（待ち続けない）判断待ちなら、期限のあと
/// （期限の [`DEADLINE_LEAD_SECS`] 前より遅く）に戻る選び方は出さず、代わりに「期限の前」を出す
/// （期限の少し前、分に切り捨て）。期限まで間がなければ、何も出さない（空）。
pub fn choices_for(item: &AttentionItem, now: Timestamp, offset_secs: i64) -> Vec<LaterChoice> {
    let all = choices(now, offset_secs);
    let Some((deadline, _)) = timeout(item)
        .filter(|(deadline, action)| *action != TimeoutDefault::Hold && *deadline > now)
    else {
        return all;
    };
    let limit = deadline
        .unix_secs()
        .saturating_sub(DEADLINE_LEAD_SECS)
        .div_euclid(60)
        * 60;
    let count = all.len();
    let mut out: Vec<LaterChoice> = all
        .into_iter()
        .filter(|choice| choice.until.unix_secs() <= limit)
        .collect();
    if out.len() < count
        && limit.saturating_sub(now.unix_secs()) >= MIN_SNOOZE_SECS
        && out.iter().all(|choice| choice.until.unix_secs() != limit)
        && let Some(until) = Timestamp::from_unix_secs(limit)
    {
        out.push(LaterChoice {
            later: Later::BeforeDeadline,
            label: format!("期限の前（{}）", when_label(until, now, offset_secs)),
            until,
        });
    }
    out
}

/// 時刻を「今日 18:00」「明日 9:00」「3日後 9:00」の形で書く。`offset_secs` は端末の時間帯の差。
pub fn when_label(at: Timestamp, now: Timestamp, offset_secs: i64) -> String {
    let local = at.unix_secs() + offset_secs;
    let days = local.div_euclid(DAY) - (now.unix_secs() + offset_secs).div_euclid(DAY);
    let minutes = local.rem_euclid(DAY) / 60;
    let clock = format!("{}:{:02}", minutes / 60, minutes % 60);
    match days {
        ..=0 => format!("今日 {clock}"),
        1 => format!("明日 {clock}"),
        n => format!("{n}日後 {clock}"),
    }
}

/// 期限が来たら起きること。
fn after_deadline(item: &AttentionItem, action: TimeoutDefault) -> &'static str {
    match action {
        TimeoutDefault::Cancel if item.kind == AttentionKind::Permission => {
            "期限を過ぎると、断ったことになります。"
        }
        TimeoutDefault::Cancel => "期限を過ぎると、答えないまま閉じます。",
        TimeoutDefault::Proceed => "期限を過ぎると、すすめる案で進みます。",
        TimeoutDefault::Hold => "期限を過ぎても待ち続けます。",
    }
}

/// 「あとで見る」の時刻を選ぶときに添える注意。無ければ `None`。
///
/// - 相手が止まったままの判断待ち（[`holds_agent`]）：期限で閉じるなら「期限（今日 12:10）までは相手は
///   止まったままです。期限を過ぎると〜」、期限で閉じない（待ち続ける）なら「答えるまで先へ進みません」。
/// - ほかは、戻す時刻のうち一番遅いもの（[`choices`]）より前に期限が来るときだけ、期限とそのあと起きること。
pub fn picker_note(item: &AttentionItem, now: Timestamp, offset_secs: i64) -> Option<String> {
    let timeout = timeout(item).filter(|(deadline, _)| *deadline > now);
    if holds_agent(item) {
        return Some(match timeout {
            Some((deadline, action)) if action != TimeoutDefault::Hold => format!(
                "期限（{}）までは相手は止まったままです。{}",
                when_label(deadline, now, offset_secs),
                after_deadline(item, action)
            ),
            _ => {
                "あとで見るにしても、相手は止まったままです。答えるまで先へ進みません。".to_owned()
            }
        });
    }
    let latest = choices(now, offset_secs)
        .into_iter()
        .map(|choice| choice.until)
        .max()?;
    let (deadline, action) = timeout.filter(|(deadline, _)| *deadline < latest)?;
    Some(format!(
        "答えの期限は{} です。{}",
        when_label(deadline, now, offset_secs),
        after_deadline(item, action)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    use deck_api::{AttentionStatus, SessionId};

    /// 2027-01-15 03:00:00 UTC（日本では 12:00）。
    const NOON_JST: i64 = 1_800_000_000 - 1_800_000_000 % DAY + 3 * HOUR;
    const JST: i64 = 9 * HOUR;
    const REV: Rev = Rev(10);

    fn ts(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn item(id: &str, created: i64) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: "どちら？".into(),
            options: vec![],
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: ts(created),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        }
    }

    fn id(text: &str) -> AttentionId {
        AttentionId(text.into())
    }

    fn ids(list: Vec<&AttentionItem>) -> Vec<String> {
        list.iter().map(|item| item.id.0.clone()).collect()
    }

    #[test]
    fn snoozed_items_leave_the_list_until_their_time_comes() {
        let now = ts(NOON_JST);
        let items = vec![item("a", NOON_JST - 60), item("b", NOON_JST - 30)];
        let mut snoozes = Snoozes::default();
        assert!(snoozes.snooze(&id("a"), ts(NOON_JST + HOUR), now, REV));

        assert_eq!(ids(shown(&items, &snoozes, now)), ["b"]);
        assert_eq!(shown_count(&items, &snoozes, now), 1);
        assert_eq!(
            snoozed(&items, &snoozes, now),
            vec![(&items[0], ts(NOON_JST + HOUR))]
        );

        // 時刻が来たら、普通の判断待ちとして戻る。
        let later = ts(NOON_JST + HOUR);
        assert_eq!(ids(shown(&items, &snoozes, later)), ["b", "a"]);
        assert_eq!(shown_count(&items, &snoozes, later), 2);
        assert!(snoozed(&items, &snoozes, later).is_empty());
    }

    #[test]
    fn waking_returns_the_item_at_once() {
        let now = ts(NOON_JST);
        let mut snoozes = Snoozes::default();
        snoozes.snooze(&id("a"), ts(NOON_JST + HOUR), now, REV);
        assert!(snoozes.wake(&id("a")));
        assert!(!snoozes.is_snoozed(&id("a"), now));
        assert!(!snoozes.wake(&id("a")));
    }

    #[test]
    fn refuses_past_far_and_oversized_snoozes() {
        let now = ts(NOON_JST);
        let mut snoozes = Snoozes::default();
        assert!(!snoozes.snooze(&id("a"), now, now, REV));
        assert!(!snoozes.snooze(&id("a"), ts(NOON_JST + MAX_AGE_SECS + 1), now, REV));
        assert!(!snoozes.snooze(
            &id(&"x".repeat(MAX_ID_BYTES + 1)),
            ts(NOON_JST + 60),
            now,
            REV
        ));
        assert!(!snoozes.snooze(&id(""), ts(NOON_JST + 60), now, REV));
        assert!(snoozes.is_empty());
    }

    #[test]
    fn round_trips_and_drops_unreadable_or_old_versions() {
        let now = ts(NOON_JST);
        let mut snoozes = Snoozes::default();
        assert_eq!(snoozes.encode(), None);
        snoozes.snooze(&id("a"), ts(NOON_JST + HOUR), now, REV);
        let raw = snoozes.encode().unwrap();
        assert_eq!(Snoozes::decode(&raw), snoozes);
        assert!(Snoozes::decode("not json").is_empty());
        assert!(Snoozes::decode(r#"{"v":99,"items":{"a":{"until":1,"at":0}}}"#).is_empty());
        // 版（rev）の欄がない前のものは 0 として読む。
        let old = Snoozes::decode(&format!(
            r#"{{"v":1,"items":{{"a":{{"until":{},"at":{NOON_JST}}}}}}}"#,
            NOON_JST + HOUR
        ));
        assert!(old.is_snoozed(&id("a"), now));
        assert_eq!(old.items["a"].rev, 0);
    }

    #[test]
    fn decode_keeps_values_in_sane_ranges() {
        let raw = format!(
            r#"{{"v":1,"items":{{
                "far":{{"until":{far},"at":{NOON_JST},"rev":-5}},
                "backwards":{{"until":{NOON_JST},"at":{later}}},
                "negative":{{"until":10,"at":-1}},
                "huge":{{"until":{huge},"at":{NOON_JST}}}
            }}}}"#,
            far = NOON_JST + 30 * DAY,
            later = NOON_JST + HOUR,
            huge = i64::MAX,
        );
        let snoozes = Snoozes::decode(&raw);
        assert_eq!(snoozes.len(), 1);
        let far = snoozes.items["far"];
        assert_eq!(far.until, NOON_JST + MAX_AGE_SECS);
        assert_eq!(far.rev, 0);
    }

    #[test]
    fn prune_drops_woken_stale_far_and_closed_items() {
        let now = ts(NOON_JST);
        let open = vec![item("open", 0), item("old", 0), item("woken", 0)];
        let mut snoozes = Snoozes::default();
        snoozes.snooze(&id("open"), ts(NOON_JST + HOUR), now, REV);
        snoozes.snooze(&id("closed"), ts(NOON_JST + HOUR), now, REV);
        snoozes.snooze(&id("woken"), ts(NOON_JST + 60), now, REV);
        snoozes.items.insert(
            "old".into(),
            Snooze {
                until: NOON_JST + HOUR,
                at: NOON_JST - MAX_AGE_SECS - 1,
                rev: REV.0,
            },
        );

        // 前回保存した状態のあいだは、開いているかでは捨てない。
        let mut cached = snoozes.clone();
        assert!(cached.prune(None, ts(NOON_JST + 120)));
        assert_eq!(cached.len(), 2);
        assert!(cached.is_snoozed(&id("closed"), now));

        let newer = Rev(REV.0 + 1);
        assert!(snoozes.prune(Some((&open, newer)), ts(NOON_JST + 120)));
        assert_eq!(snoozes.len(), 1);
        assert!(snoozes.is_snoozed(&id("open"), now));
        assert!(!snoozes.prune(Some((&open, newer)), ts(NOON_JST + 120)));
    }

    #[test]
    fn prune_keeps_items_missing_only_from_an_older_or_same_state() {
        // ほかのタブが版 12 の状態でスヌーズしたものを、版 10 の状態のまま前面に戻ったタブは捨てない。
        let now = ts(NOON_JST);
        let mut snoozes = Snoozes::default();
        snoozes.snooze(&id("new"), ts(NOON_JST + HOUR), now, Rev(12));
        let open: Vec<AttentionItem> = Vec::new();
        assert!(!snoozes.prune(Some((&open, Rev(10))), now));
        assert!(!snoozes.prune(Some((&open, Rev(12))), now));
        assert!(snoozes.is_snoozed(&id("new"), now));
        // 状態が追いつき、それでも無ければ閉じたものとして捨てる。
        assert!(snoozes.prune(Some((&open, Rev(13))), now));
        assert!(snoozes.is_empty());
    }

    #[test]
    fn merges_unsaved_snoozes_and_finds_what_was_not_saved() {
        let now = ts(NOON_JST);
        let mut stored = Snoozes::default();
        stored.snooze(&id("a"), ts(NOON_JST + HOUR), now, REV);
        let mut unsaved = Snoozes::default();
        unsaved.snooze(&id("b"), ts(NOON_JST + HOUR), now, REV);
        // 同じ判断待ちは、スヌーズしたのが新しいほう。
        unsaved.snooze(&id("a"), ts(NOON_JST + 2 * HOUR), ts(NOON_JST + 1), REV);
        let merged = stored.merged(&unsaved);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged.until(&id("a"), now), Some(ts(NOON_JST + 2 * HOUR)));
        assert_eq!(merged.unsaved_against(&stored), unsaved);
        assert!(stored.unsaved_against(&stored).is_empty());
    }

    #[test]
    fn keeps_at_most_max_entries_dropping_the_oldest() {
        let mut snoozes = Snoozes::default();
        for n in 0..=MAX_ENTRIES as i64 {
            let now = ts(NOON_JST + n);
            assert!(snoozes.snooze(&id(&format!("a{n}")), ts(NOON_JST + DAY), now, REV));
        }
        assert_eq!(snoozes.len(), MAX_ENTRIES);
        assert!(!snoozes.is_snoozed(&id("a0"), ts(NOON_JST + 200)));
        assert!(snoozes.is_snoozed(&id(&format!("a{MAX_ENTRIES}")), ts(NOON_JST + 200)));
    }

    /// 一覧の期限の札は、残りの時間と近さを出す（#322）。
    #[test]
    fn the_deadline_badge_tells_the_time_left() {
        let mut ask = item("a", NOON_JST - 60);
        assert_eq!(deadline_badge(&ask, ts(NOON_JST), JST), None);
        ask.deadline = Some(ts(NOON_JST + 40 * 60));
        assert_eq!(
            deadline_badge(&ask, ts(NOON_JST), JST),
            Some(("あと 40分（今日 12:40 まで）".into(), Urgency::Soon))
        );
        ask.deadline = Some(ts(NOON_JST + 5 * HOUR));
        assert_eq!(
            deadline_badge(&ask, ts(NOON_JST), JST),
            Some(("あと 5時間（今日 17:00 まで）".into(), Urgency::Soon))
        );
        ask.deadline = Some(ts(NOON_JST + 2 * DAY));
        assert_eq!(
            deadline_badge(&ask, ts(NOON_JST), JST),
            Some(("2日後 12:00 まで".into(), Urgency::Later))
        );
        ask.deadline = Some(ts(NOON_JST - 10 * 60));
        assert_eq!(
            deadline_badge(&ask, ts(NOON_JST), JST),
            Some(("期限切れ（今日 11:50）".into(), Urgency::Overdue))
        );
    }

    #[test]
    fn deadlines_within_a_day_come_first_then_newest() {
        let now = ts(NOON_JST);
        let mut soon = item("soon", NOON_JST - 3000);
        soon.deadline = Some(ts(NOON_JST + 300));
        let mut later = item("later", NOON_JST - 4000);
        later.deadline = Some(ts(NOON_JST + 600));
        // 期限を過ぎて待っているものは、一番急ぐ。
        let mut overdue = item("overdue", NOON_JST - 5000);
        overdue.deadline = Some(ts(NOON_JST - 10));
        // 期限が1日より先のものは、普通に新しい順。
        let mut far = item("far", NOON_JST - 40);
        far.deadline = Some(ts(NOON_JST + 2 * DAY));
        let new = item("new", NOON_JST - 50);
        let old = item("old", NOON_JST - 6000);
        let items = vec![old, overdue, new, far, later, soon];
        assert_eq!(
            ids(shown(&items, &Snoozes::default(), now)),
            ["overdue", "soon", "later", "far", "new", "old"]
        );
    }

    #[test]
    fn session_permissions_are_cancelled_after_the_wait() {
        let mut ask = item("p", NOON_JST);
        ask.kind = AttentionKind::Permission;
        ask.session = Some(SessionId("s".into()));
        assert_eq!(
            timeout(&ask),
            Some((ts(NOON_JST + PERMISSION_WAIT_SECS), TimeoutDefault::Cancel))
        );
        ask.deadline = Some(ts(NOON_JST + 60));
        assert_eq!(
            timeout(&ask),
            Some((ts(NOON_JST + 60), TimeoutDefault::Cancel))
        );
        assert_eq!(timeout(&item("d", NOON_JST)), None);
    }

    /// 保留の確認（#841）には期限がなく、作業はほかの手順を進めている。
    #[test]
    fn a_held_permission_stops_nobody() {
        let mut held = item("held-permission:permission:s:1", NOON_JST);
        held.kind = AttentionKind::Permission;
        held.session = Some(SessionId("s".into()));
        assert_eq!(timeout(&held), None);
        assert!(!holds_agent(&held));
        assert_eq!(picker_note(&held, ts(NOON_JST), JST), None);
    }

    #[test]
    fn says_when_the_agent_stays_stopped() {
        let mut ask = item("a", 0);
        assert!(!holds_agent(&ask));
        ask.session = Some(SessionId("s".into()));
        assert!(holds_agent(&ask));
        let mut permission = item("p", 0);
        permission.kind = AttentionKind::Permission;
        assert!(holds_agent(&permission));
        let mut blocked = item("b", 0);
        blocked.kind = AttentionKind::Blocked;
        assert!(holds_agent(&blocked));
    }

    fn labels(now: i64) -> Vec<(String, String)> {
        choices(ts(now), JST)
            .into_iter()
            .map(|c| (c.label, when_label(c.until, ts(now), JST)))
            .collect()
    }

    #[test]
    fn offers_an_hour_the_evening_and_the_next_morning() {
        assert_eq!(
            labels(NOON_JST),
            [
                ("1時間".to_owned(), "今日 13:00".to_owned()),
                ("今日の夕方（18:00）".to_owned(), "今日 18:00".to_owned()),
                ("明日の朝（9:00）".to_owned(), "明日 9:00".to_owned()),
            ]
        );
        // 夕方まで1時間を切ったら、夕方は出さない。
        let late = labels(NOON_JST + 5 * HOUR + 30 * 60);
        assert_eq!(late.len(), 2);
        assert_eq!(late[1].1, "明日 9:00");
        // 夜中は、その日の朝。
        let night = labels(NOON_JST - 10 * HOUR);
        assert_eq!(
            night[1],
            ("今日の夕方（18:00）".to_owned(), "今日 18:00".to_owned())
        );
        assert_eq!(
            night[2],
            ("今日の朝（9:00）".to_owned(), "今日 9:00".to_owned())
        );
    }

    #[test]
    fn early_morning_offers_today_until_an_hour_before_nine() {
        // 7:59 はまだ今日の 9:00。
        let early = labels(NOON_JST - 4 * HOUR - 60);
        assert_eq!(
            early.last().unwrap(),
            &("今日の朝（9:00）".to_owned(), "今日 9:00".to_owned())
        );
        // 8:00 からは明日の朝（1時間あとと変わらないため）。
        let eight = labels(NOON_JST - 4 * HOUR);
        assert_eq!(
            eight.last().unwrap(),
            &("明日の朝（9:00）".to_owned(), "明日 9:00".to_owned())
        );
    }

    #[test]
    fn writes_days_ahead() {
        let now = ts(NOON_JST);
        assert_eq!(when_label(ts(NOON_JST + 3 * DAY), now, JST), "3日後 12:00");
        assert_eq!(when_label(ts(NOON_JST + 5 * 60), now, JST), "今日 12:05");
    }

    fn choice_labels(item: &AttentionItem, now: i64) -> Vec<String> {
        choices_for(item, ts(now), JST)
            .into_iter()
            .map(|c| c.label)
            .collect()
    }

    #[test]
    fn choices_stop_before_a_closing_deadline() {
        let mut decision = item("d", NOON_JST);
        decision.on_timeout = TimeoutDefault::Cancel;
        // 期限が 15:00 なら、1時間（13:00）と「期限の前（14:55）」。
        decision.deadline = Some(ts(NOON_JST + 3 * HOUR));
        assert_eq!(
            choice_labels(&decision, NOON_JST),
            ["1時間", "期限の前（今日 14:55）"]
        );
        // 期限が 12:10 なら「期限の前（12:05）」だけ。
        decision.deadline = Some(ts(NOON_JST + 600));
        assert_eq!(
            choice_labels(&decision, NOON_JST),
            ["期限の前（今日 12:05）"]
        );
        // 期限まで間がなければ、何も出さない。
        decision.deadline = Some(ts(NOON_JST + 5 * 60 + 30));
        assert!(choice_labels(&decision, NOON_JST).is_empty());
        // 期限で閉じない（待ち続ける）ものは、いつもの選び方。
        decision.on_timeout = TimeoutDefault::Hold;
        assert_eq!(choice_labels(&decision, NOON_JST).len(), 3);
        // 期限のないものも同じ。
        assert_eq!(choice_labels(&item("x", NOON_JST), NOON_JST).len(), 3);
        // 作業セッションの権限の確認は、期限がなくても10分で断るので「期限の前」だけ。
        let mut permission = item("p", NOON_JST);
        permission.kind = AttentionKind::Permission;
        permission.session = Some(SessionId("s".into()));
        assert_eq!(
            choice_labels(&permission, NOON_JST),
            ["期限の前（今日 12:05）"]
        );
    }

    #[test]
    fn picker_note_matches_what_the_deadline_does() {
        let now = ts(NOON_JST);
        // 作業セッションの権限の確認：10分で断る。
        let mut permission = item("p", NOON_JST);
        permission.kind = AttentionKind::Permission;
        permission.session = Some(SessionId("s".into()));
        assert_eq!(
            picker_note(&permission, now, JST).as_deref(),
            Some(
                "期限（今日 12:10）までは相手は止まったままです。期限を過ぎると、断ったことになります。"
            )
        );
        // セッションのない権限の確認で、期限で閉じないもの：待ち続ける。
        let mut held = item("h", NOON_JST);
        held.kind = AttentionKind::Permission;
        held.deadline = Some(ts(NOON_JST + 600));
        assert_eq!(
            picker_note(&held, now, JST).as_deref(),
            Some("あとで見るにしても、相手は止まったままです。答えるまで先へ進みません。")
        );
        // 期限で断る権限の確認。
        held.on_timeout = TimeoutDefault::Cancel;
        assert!(
            picker_note(&held, now, JST)
                .unwrap()
                .ends_with("期限を過ぎると、断ったことになります。")
        );
        // 相手を止めない判断待ちは、戻すより先に期限が来るときだけ。
        let mut decision = item("d", NOON_JST);
        decision.deadline = Some(ts(NOON_JST + 600));
        decision.on_timeout = TimeoutDefault::Cancel;
        assert_eq!(
            picker_note(&decision, now, JST).as_deref(),
            Some("答えの期限は今日 12:10 です。期限を過ぎると、答えないまま閉じます。")
        );
        decision.on_timeout = TimeoutDefault::Hold;
        assert!(
            picker_note(&decision, now, JST)
                .unwrap()
                .ends_with("期限を過ぎても待ち続けます。")
        );
        decision.deadline = Some(ts(NOON_JST + 2 * DAY));
        assert_eq!(picker_note(&decision, now, JST), None);
        assert_eq!(picker_note(&item("x", NOON_JST), now, JST), None);
    }
}
