//! おやすみモード（#412）の画面のうち、ブラウザなしで試せる部分。
//!
//! 寝る前に上のバーの月のボタンから ON にし、終わる時刻（既定は次の朝の [`DEFAULT_CLOCK`]）を選ぶ。
//! ON の間は、どの画面でも本文の上に「おやすみモード中」の帯を出す。終わる時刻は端末の時間帯で計算し、
//! サービスへは時刻（UTC）で渡す（サービスは時間帯を持たない。`deck_api::OvernightMode`）。
//! サービスが受け付ける終わる時刻は、今から [`MAX_OVERNIGHT_HOURS`] 時間まで。
//!
//! 朝のまとめ（最後に終わった夜、`deck_api::OvernightSummary`）を、欄に出す区分と行に並べるのもここで行う
//! （[`summary_view`]）。

use deck_api::{
    AttentionItem, AttentionStatus, MAX_OVERNIGHT_HOURS, OvernightMode, OvernightSpan,
    OvernightSummary, Timestamp,
};

use crate::{answer, route};

/// 終わる時刻の既定（端末の時間帯の時刻）。
pub const DEFAULT_CLOCK: &str = "08:00";

/// 時刻の入力の値（`HH:MM`）を、時と分にする。読めなければ `None`。
pub fn parse_clock(value: &str) -> Option<(i64, i64)> {
    let (h, m) = value.trim().split_once(':')?;
    let (h, m): (i64, i64) = (h.parse().ok()?, m.get(..2)?.parse().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some((h, m))
}

/// `now` より後で、いちばん近い `h:m`（`offset` は時間帯の UTC からの差、秒）。いつも今から24時間以内。
pub fn next_at(now: Timestamp, offset: i64, h: i64, m: i64) -> Option<Timestamp> {
    let local = now.unix_secs() + offset;
    let midnight = local - local.rem_euclid(86_400);
    let mut at = midnight + h * 3600 + m * 60;
    if at <= local {
        at += 86_400;
    }
    Timestamp::from_unix_secs(at - offset)
}

/// 時刻の入力の値（`HH:MM`）を、`now` より後のいちばん近いその時刻にする。読めなければ `None`。
pub fn until_from_clock(value: &str, now: Timestamp, offset: i64) -> Option<Timestamp> {
    let (h, m) = parse_clock(value)?;
    next_at(now, offset, h, m)
}

/// その時刻の、時刻の入力の値（`HH:MM`）。
pub fn clock_value(at: Timestamp, offset: i64) -> String {
    let secs = (at.unix_secs() + offset).rem_euclid(86_400);
    format!("{:02}:{:02}", secs / 3600, secs % 3600 / 60)
}

/// 終わる時刻の言い方。今日なら「今日 8:00」、明日なら「明日 8:00」。
pub fn until_label(until: Timestamp, now: Timestamp, offset: i64) -> String {
    let local = until.unix_secs() + offset;
    let days = local.div_euclid(86_400) - (now.unix_secs() + offset).div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let time = format!("{}:{:02}", secs / 3600, secs % 3600 / 60);
    match days {
        0 => format!("今日 {time}"),
        1 => format!("明日 {time}"),
        _ => time,
    }
}

/// ON か（終わる時刻を過ぎたものは、サービスに聞き直す前でも OFF とみなす）。ON なら終わる時刻。
pub fn active_until(mode: &OvernightMode, now: Timestamp) -> Option<Timestamp> {
    mode.active
        .filter(|span| span.contains(now))
        .map(|span| span.until)
}

/// サービスが受け付ける終わる時刻か（今より後で、今から24時間まで）。
pub fn accepts(until: Timestamp, now: Timestamp) -> bool {
    let ahead = until.unix_secs() - now.unix_secs();
    ahead > 0 && ahead <= MAX_OVERNIGHT_HOURS * 3600
}

/// 朝のまとめを出せる、最後に終わった夜。終わる時刻を過ぎた夜は、サービスに聞き直す前でも終わったとみなす
/// （[`active_until`] と同じ）。
pub fn last_night(mode: &OvernightMode, now: Timestamp) -> Option<OvernightSpan> {
    mode.active.filter(|span| span.until <= now).or(mode.last)
}

/// まとめの行に出す問いの長さの上限（文字）。
const SUMMARY_ASK_CHARS: usize = 120;

/// 戻し方をサービスが書けなかった判断に出す文。決めた判断に、戻し方の行がないまま並べない。
const NO_UNDO: &str = "Deck では戻し方を書けません。中身を見て、戻すかどうかを決めてください。";

/// 夜が終わってからこの長さを過ぎても開いている決めた判断は、答えが届かなかったとみなす（秒）。サービスが
/// 「Deck が答えたから閉じた」とみなす長さ（`DECIDED_CLOSE_SECS`）と同じ。
const DELIVERY_SECS: i64 = 10 * 60;

/// 朝のまとめの欄に出すもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SummaryView {
    /// まだ一度も夜が終わっていない。
    NoNight,
    /// 終わった夜のまとめ。
    Night {
        night: OvernightSpan,
        sections: Vec<SummarySection>,
    },
}

/// まとめの区分1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummarySection {
    /// 区分の印（`data-ui-key`）。
    pub key: &'static str,
    pub title: &'static str,
    /// 0件のときに出す文。ない区分は、0件なら欄ごと出さない。
    pub empty: Option<&'static str>,
    pub rows: Vec<SummaryRow>,
}

/// まとめの判断待ち1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryRow {
    /// 種類の名前。前の版のサービスでは空のことがある。
    pub kind: String,
    /// 開いた時刻（待っているもの・知らせ）か、閉じた時刻（ほか）。
    pub at: Timestamp,
    /// 問い（1行に縮めたもの）。
    pub ask: String,
    /// まだ答えられる判断待ちへの行き先。
    pub href: Option<String>,
    /// 問いの下に並べる、名前つきの行（選んだ案、戻し方、状態など）。
    pub notes: Vec<(&'static str, String)>,
}

/// まとめを、`now` に見る欄の形にする。`None` は、まだ一度も夜が終わっていないとき。
///
/// 並びは `docs/overnight-mode.md` の「朝のまとめ」の順で、利用者が答えるものを先頭に置く。答えるものと
/// Deck が決めたものは0件でもそう書き（読み落としと見分けられるように）、ほかは0件なら出さない。
pub fn summary_view(summary: Option<&OvernightSummary>, now: Timestamp) -> SummaryView {
    let Some(summary) = summary else {
        return SummaryView::NoNight;
    };
    let plain = |items: &[AttentionItem]| items.iter().map(summary_row).collect::<Vec<_>>();
    let mut sections = vec![
        SummarySection {
            key: "waiting",
            title: "待っている判断",
            // サービスは、夜に開いたものと、期限が来ても進めずに待たせたものだけを載せる。前から開いている判断までないとは言わない。
            empty: Some("夜のあいだに出た判断で、待っているものはありません。"),
            rows: plain(&summary.waiting),
        },
        SummarySection {
            key: "decided",
            title: "Deck が決めた判断",
            empty: Some("Deck が決めた判断はありません。"),
            rows: summary
                .decided
                .iter()
                .map(|item| decided_row(item, summary, now))
                .collect(),
        },
        SummarySection {
            key: "declined",
            title: "期限が来て断った権限の確認",
            empty: None,
            rows: plain(&summary.declined),
        },
        SummarySection {
            key: "timed_out",
            title: "期限が来て閉じた判断",
            empty: None,
            rows: summary.timed_out.iter().map(timed_out_row).collect(),
        },
        SummarySection {
            key: "notices",
            title: "止まりとぶつかりの知らせ",
            empty: None,
            rows: summary.notices.iter().map(notice_row).collect(),
        },
    ];
    sections.retain(|section| section.empty.is_some() || !section.rows.is_empty());
    SummaryView::Night {
        night: summary.night,
        sections,
    }
}

fn is_open(item: &AttentionItem) -> bool {
    item.status == AttentionStatus::Open
}

fn summary_row(item: &AttentionItem) -> SummaryRow {
    SummaryRow {
        kind: item
            .display
            .as_ref()
            .map_or_else(String::new, |d| d.kind_label.clone()),
        at: item.resolved_at.unwrap_or(item.created_at),
        ask: answer::row_label(item, "", SUMMARY_ASK_CHARS),
        href: is_open(item).then(|| route::attention_href(&item.id)),
        notes: Vec::new(),
    }
}

fn timed_out_row(item: &AttentionItem) -> SummaryRow {
    SummaryRow {
        notes: answer_of(item)
            .map(|text| ("結果", text))
            .into_iter()
            .collect(),
        ..summary_row(item)
    }
}

/// 知らせは、出た時刻で並べる。もう閉じたものには、そう書く（今も止まっていると読まれないように）。
fn notice_row(item: &AttentionItem) -> SummaryRow {
    SummaryRow {
        at: item.created_at,
        notes: (!is_open(item))
            .then(|| ("状態", "もう閉じています".to_owned()))
            .into_iter()
            .collect(),
        ..summary_row(item)
    }
}

/// 閉じた判断待ちの答えの要約。正式パックの対象の行には出さない（[`answer::resolved_row_fields`]）。
fn answer_of(item: &AttentionItem) -> Option<String> {
    answer::resolved_row_fields(item)
        .answer
        .filter(|text| !text.trim().is_empty())
}

/// Deck が決めた判断。戻し方は必ず入れる。
///
/// 答えを送ってまだ閉じていないものからは、答える画面へ飛ばさない（二度答えないように）。夜が終わって
/// しばらくしても開いたままなら、答えが届かなかったので、答え直せるように飛ばす。
fn decided_row(item: &AttentionItem, summary: &OvernightSummary, now: Timestamp) -> SummaryRow {
    let row = summary_row(item);
    let undelivered = is_open(item) && summary.night.until.secs_until(now) > DELIVERY_SECS;
    let state = if undelivered {
        Some((
            "状態",
            "答えが届いていないようです。判断待ちを開いて確かめてください。".to_owned(),
        ))
    } else if is_open(item) {
        Some((
            "状態",
            "答えを送りました。届くのを待っています。".to_owned(),
        ))
    } else {
        answer_of(item).map(|text| ("選んだ案", text))
    };
    let undo = summary
        .undo
        .iter()
        .find(|undo| undo.attention == item.id)
        .map(|undo| undo.how.trim())
        .filter(|how| !how.is_empty())
        .unwrap_or(NO_UNDO);
    SummaryRow {
        href: row.href.filter(|_| undelivered),
        notes: state
            .into_iter()
            .chain([("戻し方", undo.to_owned())])
            .collect(),
        ..row
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{AttentionId, OvernightUndo};

    use super::*;

    /// 日本の時間帯。
    const JST: i64 = 9 * 3600;

    /// 2026-12-13 の日本時間 `h:m`。
    fn jst(h: i64, m: i64) -> Timestamp {
        // 2026-12-13 00:00 JST = 2026-12-12 15:00 UTC。
        let midnight = 1_797_087_600;
        Timestamp::from_unix_secs(midnight + h * 3600 + m * 60).unwrap()
    }

    #[test]
    fn clocks_read_only_real_times() {
        assert_eq!(parse_clock("08:00"), Some((8, 0)));
        assert_eq!(parse_clock("23:59"), Some((23, 59)));
        // 秒の付いた値（ブラウザによっては付く）。
        assert_eq!(parse_clock("07:30:00"), Some((7, 30)));
        assert_eq!(parse_clock("24:00"), None);
        assert_eq!(parse_clock("8"), None);
        assert_eq!(parse_clock(""), None);
    }

    #[test]
    fn the_next_morning_is_within_a_day() {
        // 夜の 23:30 に 8:00 を選ぶと、次の朝。
        let night = jst(23, 30);
        let until = until_from_clock(DEFAULT_CLOCK, night, JST).unwrap();
        assert_eq!(until.unix_secs() - night.unix_secs(), 8 * 3600 + 30 * 60);
        assert_eq!(until_label(until, night, JST), "明日 8:00");
        assert_eq!(clock_value(until, JST), "08:00");
        assert!(accepts(until, night));
        // 0 時を過ぎてから選ぶと、その日の朝。
        let late = jst(1, 0);
        let until = until_from_clock(DEFAULT_CLOCK, late, JST).unwrap();
        assert_eq!(until.unix_secs() - late.unix_secs(), 7 * 3600);
        assert_eq!(until_label(until, late, JST), "今日 8:00");
        // ちょうどその時刻なら、次の日（24時間後）。
        let now = jst(8, 0);
        let until = until_from_clock(DEFAULT_CLOCK, now, JST).unwrap();
        assert_eq!(until.unix_secs() - now.unix_secs(), 86_400);
        assert!(accepts(until, now));
        assert!(!accepts(now, now));
    }

    #[test]
    fn a_passed_night_reads_as_off() {
        let mode = OvernightMode {
            active: Some(OvernightSpan {
                since: jst(0, 0),
                until: jst(8, 0),
            }),
            last: None,
        };
        assert_eq!(active_until(&mode, jst(3, 0)), Some(jst(8, 0)));
        assert_eq!(active_until(&mode, jst(8, 0)), None);
        assert_eq!(active_until(&OvernightMode::default(), jst(3, 0)), None);
    }

    fn night() -> OvernightSpan {
        OvernightSpan {
            since: jst(23, 0),
            until: jst(32, 0),
        }
    }

    /// 夜の 1:00 に開いた判断待ち。`answer` があれば 1:05 に閉じたもの。
    fn item(id: &str, ask: &str, answer: Option<&str>) -> AttentionItem {
        let mut item: AttentionItem = serde_json::from_value(serde_json::json!({
            "id": id,
            "kind": "decision",
            "status": if answer.is_some() { "answered" } else { "open" },
            "ask": ask,
            "created_at": jst(25, 0),
            "display": {
                "kind_label": "決めてほしいこと",
                "title": ask,
                "answer_summary": answer,
                "can_remember": false,
            },
        }))
        .unwrap();
        item.resolved_at = answer.map(|_| jst(25, 5));
        item
    }

    fn summary() -> OvernightSummary {
        OvernightSummary {
            night: night(),
            waiting: Vec::new(),
            decided: Vec::new(),
            undo: Vec::new(),
            declined: Vec::new(),
            timed_out: Vec::new(),
            notices: Vec::new(),
        }
    }

    fn sections(summary: &OvernightSummary) -> Vec<SummarySection> {
        sections_at(summary, jst(32, 5))
    }

    fn sections_at(summary: &OvernightSummary, now: Timestamp) -> Vec<SummarySection> {
        match summary_view(Some(summary), now) {
            SummaryView::Night { night: n, sections } => {
                assert_eq!(n, night());
                sections
            }
            SummaryView::NoNight => panic!("夜がある"),
        }
    }

    fn keys(sections: &[SummarySection]) -> Vec<&'static str> {
        sections.iter().map(|s| s.key).collect()
    }

    #[test]
    fn the_last_night_is_the_one_that_just_passed() {
        let older = OvernightSpan {
            since: jst(0, 0),
            until: jst(8, 0),
        };
        let mode = OvernightMode {
            active: Some(night()),
            last: Some(older),
        };
        // ON の間は、その前に終わった夜。
        assert_eq!(last_night(&mode, jst(30, 0)), Some(older));
        // 終わる時刻を過ぎたら、聞き直す前でも今の夜。
        assert_eq!(last_night(&mode, jst(32, 0)), Some(night()));
        assert_eq!(last_night(&OvernightMode::default(), jst(32, 0)), None);
    }

    #[test]
    fn no_night_has_ended_yet() {
        assert_eq!(summary_view(None, jst(32, 5)), SummaryView::NoNight);
    }

    #[test]
    fn a_night_puts_waiting_first_and_every_decision_has_its_undo() {
        let mut stuck = item("stall:pr:deck:5", "PR が止まっています", None);
        stuck.created_at = jst(26, 0);
        let summary = OvernightSummary {
            waiting: vec![item("perm:s 1/2", "**設計**を選ぶ", None)],
            decided: vec![
                item("d-1", "PR を入れる？", Some("進める")),
                item("d-2", "Issue を閉じる？", Some("閉じる")),
                item("d-3", "再開する？", None),
            ],
            undo: vec![
                OvernightUndo {
                    attention: AttentionId("d-1".into()),
                    how: "PR を revert する".into(),
                },
                // 空の戻し方は、書けなかったのと同じに扱う。
                OvernightUndo {
                    attention: AttentionId("d-2".into()),
                    how: " ".into(),
                },
            ],
            declined: vec![item("x-1", "Bash を使う？", Some("拒否"))],
            timed_out: vec![item("t-1", "どちらにする？", Some("A（期限切れで既定）"))],
            notices: vec![stuck],
            ..summary()
        };
        let sections = sections(&summary);
        assert_eq!(
            keys(&sections),
            ["waiting", "decided", "declined", "timed_out", "notices"]
        );
        // 待っている判断は、その判断待ちへ飛べる。
        assert_eq!(
            sections[0].rows,
            [SummaryRow {
                kind: "決めてほしいこと".into(),
                at: jst(25, 0),
                ask: "設計を選ぶ".into(),
                href: Some("#/attention/perm%3As%201%2F2".into()),
                notes: Vec::new(),
            }]
        );
        // 決めた判断には、戻し方が書けないものも含めて、必ず戻し方が1つ並ぶ。
        let decided = &sections[1].rows;
        assert_eq!(
            decided[0].notes,
            [
                ("選んだ案", "進める".to_owned()),
                ("戻し方", "PR を revert する".to_owned())
            ]
        );
        assert_eq!(decided[0].at, jst(25, 5));
        for row in decided {
            let undo: Vec<_> = row.notes.iter().filter(|(k, _)| *k == "戻し方").collect();
            assert_eq!(undo.len(), 1, "{row:?}");
            assert!(!undo[0].1.trim().is_empty(), "{row:?}");
            assert_eq!(row.href, None, "{row:?}");
        }
        assert_eq!(decided[1].notes[1].1, NO_UNDO);
        assert_eq!(decided[2].notes[0].0, "状態");
        assert!(decided[2].notes[0].1.starts_with("答えを送りました"));
        assert!(sections[2].rows[0].notes.is_empty());
        assert_eq!(
            sections[3].rows[0].notes,
            [("結果", "A（期限切れで既定）".to_owned())]
        );
        // 今も開いている知らせにも飛べる。
        assert!(sections[4].rows[0].href.is_some());
        assert!(sections[4].rows[0].notes.is_empty());
    }

    #[test]
    fn an_answer_that_never_arrived_can_be_opened() {
        let summary = OvernightSummary {
            decided: vec![item("d-1", "再開する？", None)],
            ..summary()
        };
        // 夜の終わりの10分後までは、届くのを待つ。
        let row = &sections_at(&summary, jst(32, 10))[1].rows[0];
        assert_eq!(row.href, None);
        let row = &sections_at(&summary, jst(32, 11))[1].rows[0];
        assert_eq!(row.href.as_deref(), Some("#/attention/d-1"));
        assert!(row.notes[0].1.starts_with("答えが届いていないようです"));
        assert_eq!(row.notes[1].0, "戻し方");
    }

    #[test]
    fn a_closed_notice_says_so_and_keeps_the_time_it_appeared() {
        let mut closed = item("stall:pr:deck:5", "PR が止まっています", Some("取り下げ"));
        closed.resolved_at = Some(jst(34, 0));
        let summary = OvernightSummary {
            notices: vec![closed],
            ..summary()
        };
        let row = &sections(&summary)[2].rows[0];
        assert_eq!(row.at, jst(25, 0));
        assert_eq!(row.href, None);
        assert_eq!(row.notes, [("状態", "もう閉じています".to_owned())]);
    }

    #[test]
    fn a_night_without_decisions_says_so() {
        let summary = OvernightSummary {
            waiting: vec![item("w-1", "設計を選ぶ", None)],
            ..summary()
        };
        let sections = sections(&summary);
        assert_eq!(keys(&sections), ["waiting", "decided"]);
        assert_eq!(sections[0].rows.len(), 1);
        assert!(sections[1].rows.is_empty());
        assert_eq!(sections[1].empty, Some("Deck が決めた判断はありません。"));
    }

    #[test]
    fn a_quiet_night_still_shows_the_first_two_sections() {
        let sections = sections(&summary());
        assert_eq!(keys(&sections), ["waiting", "decided"]);
        assert!(sections.iter().all(|s| s.rows.is_empty()));
    }

    #[test]
    fn explained_items_do_not_show_the_live_question() {
        let mut enrolled = item("d-1", "見せない問い", Some("見せない答え"));
        enrolled.display.as_mut().unwrap().explained = Some(true);
        let summary = OvernightSummary {
            decided: vec![enrolled],
            ..summary()
        };
        let row = &sections(&summary)[1].rows[0];
        assert_eq!(row.ask, "決めてほしいこと");
        assert_eq!(row.notes, [("戻し方", NO_UNDO.to_owned())]);
    }
}
