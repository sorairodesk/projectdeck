//! 週ごとの振り返り（#230）の文と並べ方。画面は `view/weekly_review.rs`。
//!
//! サービスが集めた1週間分（`GET /v2/weekly-review`）を、見出しの数と、節ごとの行の文に直す。

use deck_api::{
    AttentionId, CALIBRATION_STATS_DEFAULT_WEEKS, CALIBRATION_STATS_MAX_WEEKS,
    CALIBRATION_STATS_PATH, CalibrationCounts, CalibrationStats, CalibrationTally, CostLedger,
    CostTally, DecisionTime, FollowUpTrackState, ProjectId, StateSnapshot, TIME_USE_PATH,
    TimeUseReport, Timestamp, TrackId, WeeklyEvidence, WeeklyFollowUp, WeeklyIncidentKind,
    WeeklyPicks, WeeklyPicksRequest, WeeklyReview, WeeklyTimeUse, percent_encode,
    weekly_review_paths,
};

use crate::cards::column_label;
use crate::claude_usage::{month_day, usd};
use crate::cost_ledger::share;
use crate::sort::SmallSort;

/// 問い合わせのパス。企画を省くと全部の企画。
pub fn api_path(project: Option<&ProjectId>, days: u32) -> String {
    let base = weekly_review_paths::WEEKLY_REVIEW;
    match project {
        Some(project) => format!("{base}?days={days}&project={}", percent_encode(&project.0)),
        None => format!("{base}?days={days}"),
    }
}

/// 見出しの下に並べる数の1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Count {
    pub label: &'static str,
    pub value: usize,
    /// 目を引かせたい数（止まった Track・失敗・判断待ち）で、1つ以上あるか。
    pub warn: bool,
}

/// 見出しの数。
pub fn counts(review: &WeeklyReview) -> Vec<Count> {
    let count = |label, value: usize, warn| Count {
        label,
        value,
        warn: warn && value > 0,
    };
    vec![
        count("決めた判断", review.decisions.len(), false),
        count("終わった Track", review.tracks_done.len(), false),
        count("止まった Track", review.tracks_stalled.len(), true),
        count("失敗", review.incidents.len(), true),
        count("答えていない判断待ち", review.pending.len(), true),
    ]
}

/// 失敗を種類ごとに数えた1行（「CI の失敗 3・レビューの差し戻し 1」）。失敗がなければ `None`。
pub fn incident_breakdown(review: &WeeklyReview) -> Option<String> {
    let kinds = [
        WeeklyIncidentKind::CiFailed,
        WeeklyIncidentKind::ReviewDeclined,
        WeeklyIncidentKind::QueueFailed,
        WeeklyIncidentKind::MergeConflict,
        WeeklyIncidentKind::Other,
    ];
    let parts: Vec<String> = kinds
        .iter()
        .filter_map(|kind| {
            let n = review.incidents.iter().filter(|i| i.kind == *kind).count();
            (n > 0).then(|| format!("{} {n}", kind.label()))
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join("・"))
}

/// 費用の節に並べる Track の数。
pub const COST_TRACKS_SHOWN: usize = 5;

/// 振り返りの費用の節（#229）。振り返りと同じ期間で読んだ費用の台帳から作る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeeklyLedger {
    /// 「$12.30・ターン 48・セッション 9」。この期間に Deck が動かした分がなければ `None`。
    pub total: Option<String>,
    /// 費用の多い Track（[`COST_TRACKS_SHOWN`] 件まで）。
    pub tracks: Vec<WeeklyTrackCost>,
    /// 出さなかった Track の数。
    pub more: usize,
}

/// 費用の節の Track 1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeeklyTrackCost {
    pub track: Option<TrackId>,
    pub project: Option<ProjectId>,
    pub label: String,
    /// 「$1.23・ターン 5（12.5%）」。割合は合計（企画で絞ったときはその企画の合計）に占めるもの。
    pub line: String,
}

/// 台帳から費用の節を作る。企画で絞ったときは、その企画の行と、その企画の Track だけを使う。
pub fn weekly_ledger(ledger: &CostLedger, project: Option<&ProjectId>) -> WeeklyLedger {
    let total = match project {
        None => ledger.total,
        Some(project) => ledger
            .by_project
            .iter()
            .find(|row| row.project.as_ref() == Some(project))
            .map(|row| row.tally)
            .unwrap_or_default(),
    };
    let mut tracks: Vec<_> = ledger
        .by_track
        .iter()
        .filter(|row| row.tally.turns > 0)
        .filter(|row| project.is_none_or(|p| row.project.as_ref() == Some(p)))
        .collect();
    tracks.small_sort_by_key(|row| std::cmp::Reverse(row.tally.cost_micro_usd));
    let more = tracks.len().saturating_sub(COST_TRACKS_SHOWN);
    let tracks = tracks
        .into_iter()
        .take(COST_TRACKS_SHOWN)
        .map(|row| {
            let share = share(&row.tally, &total);
            WeeklyTrackCost {
                track: row.track.clone(),
                project: row.project.clone(),
                label: row.label.clone(),
                line: format!(
                    "{}・ターン {}（{}.{}%）",
                    usd(row.tally.cost_micro_usd),
                    row.tally.turns,
                    share / 10,
                    share % 10
                ),
            }
        })
        .collect();
    WeeklyLedger {
        total: (total.turns > 0).then(|| tally_line(&total)),
        tracks,
        more,
    }
}

fn tally_line(tally: &CostTally) -> String {
    format!(
        "{}・ターン {}・セッション {}",
        usd(tally.cost_micro_usd),
        tally.turns,
        tally.sessions
    )
}

/// 時間の使い方の節（#254）で、畳まずに出す Track の数。
pub const TIME_USE_SHOWN: usize = 5;

/// AI が選んだ来週の材料の節の見出し。AI が選んだことを見出しで分かるようにする。
pub const PICKS_TITLE: &str = "AI が選んだ来週の材料";

/// 来週の材料の1つ（画面の形）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickLine {
    pub title: String,
    pub reason: String,
    /// 根拠の項目（名前とつなぎ先）。この版が知らない種類は除く。
    pub evidence: Vec<(String, FollowUpLink)>,
}

/// 材料の行。選べなかったときの理由は [`WeeklyPicks::error`] のまま出す。
pub fn pick_lines(picks: &WeeklyPicks) -> Vec<PickLine> {
    picks
        .picks
        .iter()
        .map(|pick| PickLine {
            title: pick.title.clone(),
            reason: pick.reason.clone(),
            evidence: pick.evidence.iter().filter_map(evidence_link).collect(),
        })
        .collect()
}

/// 根拠の項目の名前とつなぎ先。
pub fn evidence_link(evidence: &WeeklyEvidence) -> Option<(String, FollowUpLink)> {
    match evidence {
        WeeklyEvidence::Decision { id, title } => {
            Some((format!("判断：{title}"), FollowUpLink::Decision(id.clone())))
        }
        WeeklyEvidence::Track { project, title, .. } => Some((
            format!("Track：{title}"),
            FollowUpLink::Track(Some(project.clone())),
        )),
        WeeklyEvidence::Pr { repo, pr, title } => Some((
            format!("PR #{} {title}", pr.0),
            FollowUpLink::Pr(format!(
                "https://github.com/{}/{}/pull/{}",
                repo.owner, repo.name, pr.0
            )),
        )),
        WeeklyEvidence::Other => None,
    }
}

/// 材料を頼む本文。振り返りと同じ企画・同じ日数にする。
pub fn picks_request(review: &WeeklyReview, redo: bool) -> WeeklyPicksRequest {
    let days = (review.until.unix_secs() - review.since.unix_secs()) / 86_400;
    WeeklyPicksRequest {
        project: review.project.clone(),
        days: u32::try_from(days).ok().filter(|d| *d > 0),
        redo,
    }
}

/// 頼むボタンの文。もう選んだ材料があれば選び直し。
pub fn picks_button_label(picks: Option<&WeeklyPicks>) -> &'static str {
    match picks {
        Some(picks) if picks.error.is_none() => "選び直す",
        _ => "来週の材料を選ぶ",
    }
}

/// 「前の週から」の節（#230）。前の週に残っていたもの（答えていない判断待ち・止まった Track・失敗の
/// PR）が、今どうなったか。残っているものを並べ、片付いたものは畳む。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowUpSection {
    /// 「前の週の 5 件のうち、片付いた 3 件・残っている 2 件」。
    pub summary: String,
    /// 残っているもの（判断待ち・Track・PR の順）。
    pub remaining: Vec<FollowUpLine>,
    /// 片付いたもの（同じ順）。
    pub settled: Vec<FollowUpLine>,
}

/// 「前の週から」の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowUpLine {
    pub label: String,
    pub link: FollowUpLink,
    pub project: Option<ProjectId>,
    /// 「判断待ち · 答えた」「止まった Track · まだ止まっている（WIP）」など。
    pub state: String,
}

/// 「前の週から」の行のつなぎ先。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowUpLink {
    /// 判断待ちの画面。
    Decision(AttentionId),
    /// Track の企画の作業の画面。しまった Track はつながない。
    Track(Option<ProjectId>),
    /// GitHub の PR。
    Pr(String),
}

/// 前の週の写しから節を作る。写しがない（初めての週・前の版のサービス）か、前の週に残っていたものが
/// なければ `None`（節ごと出さない）。
pub fn follow_up_section(review: &WeeklyReview) -> Option<FollowUpSection> {
    let follow_up: &WeeklyFollowUp = review.follow_up.as_ref()?;
    let (settled_count, remaining_count) = follow_up.counts();
    if settled_count + remaining_count == 0 {
        return None;
    }
    let mut remaining = Vec::new();
    let mut settled = Vec::new();
    let mut put = |done: bool, line: FollowUpLine| {
        if done {
            settled.push(line);
        } else {
            remaining.push(line);
        }
    };
    for d in &follow_up.decisions {
        put(
            d.state.settled(),
            FollowUpLine {
                label: d.title.clone(),
                link: FollowUpLink::Decision(d.id.clone()),
                project: d.project.clone(),
                state: format!("判断待ち · {}", d.state.label()),
            },
        );
    }
    for t in &follow_up.tracks {
        let state = match (t.state, t.column) {
            (FollowUpTrackState::Done, _) | (_, None) => t.state.label().to_owned(),
            (_, Some(column)) => format!("{}（{}）", t.state.label(), column_label(column)),
        };
        let listed = t.state != FollowUpTrackState::Gone;
        put(
            t.state.settled(),
            FollowUpLine {
                label: t.title.clone(),
                link: FollowUpLink::Track(listed.then(|| t.project.clone())),
                project: Some(t.project.clone()),
                state: format!("止まった Track · {state}"),
            },
        );
    }
    for i in &follow_up.incidents {
        put(
            i.state.settled(),
            FollowUpLine {
                label: format!("#{} {}", i.pr.0, i.title),
                link: FollowUpLink::Pr(format!(
                    "https://github.com/{}/{}/pull/{}",
                    i.repo.owner, i.repo.name, i.pr.0
                )),
                project: Some(i.project.clone()),
                state: format!("失敗した PR · {}", i.state.label()),
            },
        );
    }
    let all = settled_count + remaining_count;
    Some(FollowUpSection {
        summary: format!(
            "前の週の {all} 件のうち、片付いた {settled_count} 件・残っている {remaining_count} 件"
        ),
        remaining,
        settled,
    })
}

/// 題のない（しまった）Track の行の名前。
pub const STORED_TRACK_LABEL: &str = "しまった Track";

/// 時間の使い方の節（#254）。Track ごとに、列にいた時間と判断待ちで待っていた時間を1行にする。
/// 仕組み（判断の流れ・任せる範囲・確認の待ち）を見直すための数字で、人の評価には使わない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeeklyTimeUseSection {
    /// 待っていた時間の長い順の、はじめの [`TIME_USE_SHOWN`] 件。
    pub shown: Vec<TimeUseLine>,
    /// 残り（畳んで出す）。同じ順。
    pub folded: Vec<TimeUseLine>,
}

/// 時間の使い方の節の Track 1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeUseLine {
    pub track: TrackId,
    pub project: ProjectId,
    /// Track の題。しまった Track は [`STORED_TRACK_LABEL`]。
    pub label: String,
    /// 今の一覧にある Track か（題があれば、作業の画面へつなぐ）。
    pub listed: bool,
    /// 「待っていた時間 1日2時間（判断待ち 3時間・止まり 23時間）・着手待ち 5時間・作業中 40分」。
    pub line: String,
}

/// 振り返りの時間の使い方から節を作る。前の版のサービスで行がなければ `None`（節ごと出さない）。
/// 並びは、判断待ちと止まりで待っていた時間の長い順。同じなら列にいた時間の長い順、その次は ID の順。
pub fn time_use_section(review: &WeeklyReview) -> Option<WeeklyTimeUseSection> {
    if review.time_use.is_empty() {
        return None;
    }
    let mut rows: Vec<&WeeklyTimeUse> = review.time_use.iter().collect();
    rows.small_sort_by(|a, b| {
        waited_secs(b)
            .cmp(&waited_secs(a))
            .then_with(|| column_secs(b).cmp(&column_secs(a)))
            .then_with(|| a.track.0.cmp(&b.track.0))
    });
    let mut lines: Vec<TimeUseLine> = rows.into_iter().map(time_use_line).collect();
    let folded = lines.split_off(lines.len().min(TIME_USE_SHOWN));
    Some(WeeklyTimeUseSection {
        shown: lines,
        folded,
    })
}

/// 判断待ちと止まりで待っていた時間（秒）。
pub fn waited_secs(row: &WeeklyTimeUse) -> i64 {
    row.waiting_secs.max(0) + row.blocked_secs.max(0)
}

/// 列（着手待ち・作業中・Preview）にいた時間（秒）。
fn column_secs(row: &WeeklyTimeUse) -> i64 {
    row.todo_secs.max(0) + row.in_progress_secs.max(0) + row.preview_secs.max(0)
}

fn time_use_line(row: &WeeklyTimeUse) -> TimeUseLine {
    let title = row
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let mut parts = Vec::new();
    let waited = waited_secs(row);
    if waited > 0 {
        let inner: Vec<String> = [("判断待ち", row.waiting_secs), ("止まり", row.blocked_secs)]
            .into_iter()
            .filter(|(_, secs)| *secs > 0)
            .map(|(label, secs)| format!("{label} {}", time_span(secs)))
            .collect();
        parts.push(format!(
            "待っていた時間 {}（{}）",
            time_span(waited),
            inner.join("・")
        ));
    }
    for (label, secs) in [
        ("着手待ち", row.todo_secs),
        ("作業中", row.in_progress_secs),
        ("Preview", row.preview_secs),
    ] {
        if secs > 0 {
            parts.push(format!("{label} {}", time_span(secs)));
        }
    }
    if row.attention_opened > 0 {
        parts.push(format!("開いた判断待ち {} 件", row.attention_opened));
    }
    if parts.is_empty() {
        parts.push("この期間に数えた時間はありません".to_owned());
    }
    TimeUseLine {
        track: row.track.clone(),
        project: row.project.clone(),
        label: title.map_or_else(|| STORED_TRACK_LABEL.to_owned(), str::to_owned),
        listed: title.is_some(),
        line: parts.join("・"),
    }
}

/// 件数がこれより少ないときは、割合や中央値を目安として扱う（割合には「件数が少ないので目安」を添え、
/// 中央値は出さずに1件ずつの行だけにする）。
pub const FEW: usize = 5;

/// 判断にかかった時間の節で、畳まずに出す判断の数。
pub const DECISION_TIMES_SHOWN: usize = 5;

/// 振り返りと同じ期間・同じ企画で、時間の使い方（判断ごとの人の時間、#254）を読むパス。
pub fn decision_times_path(
    since: Timestamp,
    until: Timestamp,
    project: Option<&ProjectId>,
) -> String {
    let mut path = format!(
        "{TIME_USE_PATH}?since={}&until={}",
        percent_encode(&since.to_string()),
        percent_encode(&until.to_string())
    );
    if let Some(project) = project {
        path.push_str(&format!("&project={}", percent_encode(&project.0)));
    }
    path
}

/// 判断にかかった時間の節（#254）。最初に見てから答えるまでの時間。仕組み（知らせ方・判断の流れ）を
/// 見直すための数字で、人の評価には使わない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionTimeSection {
    /// 時間の分かる件数と、分からない件数。分からない分は0分とせず、件数で書く。
    pub summary: String,
    /// 時間の長い順の、はじめの [`DECISION_TIMES_SHOWN`] 件。
    pub shown: Vec<DecisionTimeLine>,
    /// 残り（畳んで出す）。同じ順。
    pub folded: Vec<DecisionTimeLine>,
}

/// 判断にかかった時間の1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionTimeLine {
    pub attention: AttentionId,
    pub ask: String,
    pub project: Option<ProjectId>,
    /// 「1時間40分」。
    pub span: String,
    pub answered_at: Timestamp,
}

/// 時間の使い方の応答から節を作る。見た記録のない判断待ちは、時間の行には入れず件数だけを出す。
/// サービスは権限の確認や、答えずに取り下げたものも数えるので、「決めた判断」の数とは合わない。
pub fn decision_time_section(report: &TimeUseReport) -> DecisionTimeSection {
    let unknown = report.decisions_unknown;
    let mut rows: Vec<&DecisionTime> = report.decisions.iter().collect();
    rows.small_sort_by(|a, b| {
        b.human_secs
            .cmp(&a.human_secs)
            .then_with(|| b.answered_at.cmp(&a.answered_at))
            .then_with(|| a.attention.0.cmp(&b.attention.0))
    });
    let known = rows.len();
    let summary = match (known, unknown) {
        // 前の版のサービスはどちらも送らないので、「閉じた判断待ちがない」とは言い切らない。
        (0, 0) => "この期間に数えた判断待ちはありません。".to_owned(),
        (0, unknown) => {
            format!("閉じた判断待ち {unknown} 件は、どれも見た記録がないので、時間は分かりません。")
        }
        (known, unknown) => {
            let mut text = format!("時間の分かる判断待ち {known} 件");
            if known >= FEW {
                text.push_str(&format!("（中央値 {}）", time_span(median_secs(&rows))));
            }
            if unknown > 0 {
                text.push_str(&format!(
                    "・見た記録がなく、時間の分からない判断待ち {unknown} 件"
                ));
            }
            text
        }
    };
    let mut lines: Vec<DecisionTimeLine> = rows
        .into_iter()
        .map(|row| DecisionTimeLine {
            attention: row.attention.clone(),
            ask: row.ask.clone(),
            project: row.project.clone(),
            span: time_span(row.human_secs),
            answered_at: row.answered_at,
        })
        .collect();
    let folded = lines.split_off(lines.len().min(DECISION_TIMES_SHOWN));
    DecisionTimeSection {
        summary,
        shown: lines,
        folded,
    }
}

/// 長い順に並べた判断の時間の中央値（秒）。偶数なら真ん中の2つの平均。
fn median_secs(sorted: &[&DecisionTime]) -> i64 {
    let half = sorted.len() / 2;
    match sorted {
        [] => 0,
        rows if rows.len() % 2 == 1 => rows[half].human_secs,
        rows => (rows[half - 1].human_secs + rows[half].human_secs) / 2,
    }
}

/// 答え合わせを数える週の数。聞くのは週に1回なので、振り返りの期間が短くても直近4週は数え、長ければ
/// その期間が入る週の数にする。
pub fn calibration_weeks(since: Timestamp, until: Timestamp) -> u32 {
    let days = u32::try_from(since.secs_until(until).max(0) / 86_400).unwrap_or(u32::MAX);
    days.div_ceil(7)
        .clamp(CALIBRATION_STATS_DEFAULT_WEEKS, CALIBRATION_STATS_MAX_WEEKS)
}

/// 答え合わせの集計（#216）を読むパス。
pub fn calibration_path(weeks: u32, project: Option<&ProjectId>) -> String {
    let base = format!("{CALIBRATION_STATS_PATH}?weeks={weeks}");
    match project {
        Some(project) => format!("{base}&project={}", percent_encode(&project.0)),
        None => base,
    }
}

/// 答え合わせの節（#216）。採用と見送りの、合計と週ごと。判断の基準を見直すための数字で、人の評価には
/// 使わない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalibrationSection {
    /// 「直近 4 週（11/24〜12/22）」。
    pub period: String,
    /// 採用・見送りの合計。期間に聞いたものがなければ空。
    pub total: Vec<CalibrationLine>,
    /// 週ごと（新しい順）。期間に聞いたものがなければ空。
    pub weeks: Vec<CalibrationLine>,
}

/// 答え合わせの節の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalibrationLine {
    /// 「採用したもの」か、週の「12/15〜12/22」。
    pub label: String,
    pub line: String,
}

/// 聞いたものがないときの文。
const NOT_ASKED: &str = "聞いたものはありません";

/// 答え合わせの集計から節を作る。日付は時差 `offset_secs` の時間帯で書く。
pub fn calibration_section(stats: &CalibrationStats, offset_secs: i64) -> CalibrationSection {
    let range = |since: Timestamp, until: Timestamp| {
        format!(
            "{}〜{}",
            month_day(since, offset_secs),
            month_day(until, offset_secs)
        )
    };
    let period = format!(
        "直近 {} 週（{}）",
        stats.weeks,
        range(stats.since, stats.until)
    );
    if !any_asked(&stats.total) {
        return CalibrationSection {
            period,
            total: Vec::new(),
            weeks: Vec::new(),
        };
    }
    let total = [
        ("採用したもの", adopted_text(&stats.total)),
        ("見送ったもの", declined_text(&stats.total)),
    ]
    .into_iter()
    .map(|(label, text)| CalibrationLine {
        label: label.to_owned(),
        line: text.unwrap_or_else(|| NOT_ASKED.to_owned()),
    })
    .collect();
    let weeks = stats
        .by_week
        .iter()
        .rev()
        .map(|week| {
            let parts: Vec<String> = [
                ("採用", adopted_text(&week.tally)),
                ("見送り", declined_text(&week.tally)),
            ]
            .into_iter()
            .filter_map(|(label, text)| Some(format!("{label}：{}", text?)))
            .collect();
            CalibrationLine {
                label: range(week.since, week.until),
                line: if parts.is_empty() {
                    NOT_ASKED.to_owned()
                } else {
                    parts.join(" ／ ")
                },
            }
        })
        .collect();
    CalibrationSection {
        period,
        total,
        weeks,
    }
}

fn any_asked(tally: &CalibrationTally) -> bool {
    tally.adopted.asked + tally.declined.asked > 0
}

fn adopted_text(tally: &CalibrationTally) -> Option<String> {
    let counts = &tally.adopted;
    counts_text(
        counts,
        ("やってよかった", counts.hits),
        ("的中率", tally.adopted_hit_percent),
    )
}

fn declined_text(tally: &CalibrationTally) -> Option<String> {
    let counts = &tally.declined;
    counts_text(
        counts,
        ("取りこぼし", counts.misses),
        ("取りこぼし率", tally.declined_miss_percent),
    )
}

/// 「答えた 3 件のうち、やってよかった 2 件（的中率 66%、件数が少ないので目安）・未回答 1 件・
/// 答え待ち 1 件」。割合だけでは出さず、いつも件数を先に書く。答えたものがなければ割合は「まだ
/// 分からない」とし、0% にしない。聞いたものがなければ `None`。
fn counts_text(
    counts: &CalibrationCounts,
    (picked, picked_count): (&str, u32),
    (rate, percent): (&str, Option<u32>),
) -> Option<String> {
    if counts.asked == 0 {
        return None;
    }
    let answered = counts.answered();
    let mut text = match percent {
        Some(percent) if answered > 0 => {
            let few = if (answered as usize) < FEW {
                "、件数が少ないので目安"
            } else {
                ""
            };
            format!(
                "答えた {answered} 件のうち、{picked} {picked_count} 件（{rate} {percent}%{few}）"
            )
        }
        _ => format!("{rate}はまだ分からない（答えたものがない）"),
    };
    for (label, count) in [("未回答", counts.unanswered), ("答え待ち", counts.open)] {
        if count > 0 {
            text.push_str(&format!("・{label} {count} 件"));
        }
    }
    Some(text)
}

/// 秒を「45秒」「52分」「1時間40分」「2日3時間」にする（稼働状況の経過時間と同じ書き方）。
pub fn time_span(secs: i64) -> String {
    match secs.max(0) {
        s if s < 60 => format!("{s}秒"),
        s if s < 3600 => format!("{}分", s / 60),
        s if s < 86_400 => format!("{}時間{}分", s / 3600, s % 3600 / 60),
        s => format!("{}日{}時間", s / 86_400, s % 86_400 / 3600),
    }
}

/// 企画の名前。分からなければ ID のまま。
pub fn project_name(snapshot: Option<&StateSnapshot>, project: &ProjectId) -> String {
    snapshot
        .and_then(|s| s.projects.iter().find(|p| &p.id == project))
        .map_or_else(|| project.0.clone(), |p| p.name.clone())
}

/// 日数の札の文。
pub fn days_label(days: u32) -> String {
    format!("直近 {days} 日")
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{
        Column, CostLedgerRow, CostLedgerRowKind, FollowUpDecision, FollowUpDecisionState,
        FollowUpIncident, FollowUpIncidentState, FollowUpTrack, IssueNumber, RepoRef,
        WeeklyIncident, WeeklyTrack,
    };

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn incident(kind: WeeklyIncidentKind) -> WeeklyIncident {
        WeeklyIncident {
            at: at(0),
            kind,
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            pr: IssueNumber(1),
            title: "題".into(),
            reason: None,
            failed_checks: vec![],
            issues: vec![],
        }
    }

    fn review() -> WeeklyReview {
        WeeklyReview {
            since: at(0),
            until: at(7 * 86_400),
            project: None,
            decisions: vec![],
            pending: vec![],
            tracks_done: vec![],
            tracks_stalled: vec![WeeklyTrack {
                id: TrackId("t".into()),
                project: ProjectId("p".into()),
                title: "止まった".into(),
                column: Column::InProgress,
                updated_at: at(0),
            }],
            incidents: vec![
                incident(WeeklyIncidentKind::CiFailed),
                incident(WeeklyIncidentKind::ReviewDeclined),
                incident(WeeklyIncidentKind::CiFailed),
            ],
            incidents_error: None,
            cost: None,
            time_use: vec![],
            follow_up: None,
            picks: None,
        }
    }

    fn use_row(track: &str, title: Option<&str>, waiting: i64, blocked: i64) -> WeeklyTimeUse {
        WeeklyTimeUse {
            track: TrackId(track.into()),
            project: ProjectId("p".into()),
            title: title.map(str::to_owned),
            todo_secs: 0,
            in_progress_secs: 0,
            preview_secs: 0,
            blocked_secs: blocked,
            waiting_secs: waiting,
            attention_opened: 0,
        }
    }

    #[test]
    fn time_use_is_ordered_by_the_time_spent_waiting() {
        let mut review = review();
        let mut long_column = use_row("c", Some("列が長い"), 0, 600);
        long_column.in_progress_secs = 90_000;
        review.time_use = vec![
            use_row("a", Some("少し待った"), 300, 0),
            use_row("b", Some("よく待った"), 3_600, 7_200),
            use_row("d", Some("同じだけ待った"), 0, 600),
            long_column,
        ];
        let section = time_use_section(&review).unwrap();
        let order: Vec<&str> = section.shown.iter().map(|l| l.track.0.as_str()).collect();
        // 待っていた時間の長い順。同じなら列にいた時間の長い順
        assert_eq!(order, ["b", "c", "d", "a"]);
        assert_eq!(
            section.shown[0].line,
            "待っていた時間 3時間0分（判断待ち 1時間0分・止まり 2時間0分）"
        );
        assert_eq!(
            section.shown[1].line,
            "待っていた時間 10分（止まり 10分）・作業中 1日1時間"
        );
        assert!(section.folded.is_empty());
    }

    #[test]
    fn time_use_folds_after_the_first_few() {
        let mut review = review();
        review.time_use = (0..8)
            .map(|n| use_row(&format!("t{n}"), Some("題"), i64::from(n) * 60, 0))
            .collect();
        let section = time_use_section(&review).unwrap();
        assert_eq!(section.shown.len(), TIME_USE_SHOWN);
        assert_eq!(section.folded.len(), 8 - TIME_USE_SHOWN);
        assert_eq!(section.shown[0].track, TrackId("t7".into()));
        assert_eq!(section.folded.last().unwrap().track, TrackId("t0".into()));
    }

    #[test]
    fn time_use_is_left_out_when_the_service_sends_none() {
        // 前の版のサービスは time_use を送らない
        assert_eq!(time_use_section(&review()), None);
        let old: WeeklyReview = serde_json::from_value(serde_json::json!({
            "since": at(0),
            "until": at(86_400),
            "decisions": [],
            "pending": [],
            "tracks_done": [],
            "tracks_stalled": [],
            "incidents": [],
        }))
        .unwrap();
        assert_eq!(time_use_section(&old), None);
    }

    #[test]
    fn a_stored_track_is_named_only_as_stored() {
        let mut review = review();
        let mut stored = use_row("gone", None, 0, 0);
        stored.todo_secs = 45;
        stored.preview_secs = 3 * 86_400 + 7_200;
        stored.attention_opened = 2;
        let blank = use_row("blank", Some("  "), 0, 0);
        review.time_use = vec![stored, blank];
        let section = time_use_section(&review).unwrap();
        let gone = section.shown.iter().find(|l| l.track.0 == "gone").unwrap();
        assert_eq!(gone.label, STORED_TRACK_LABEL);
        assert!(!gone.listed);
        assert_eq!(
            gone.line,
            "着手待ち 45秒・Preview 3日2時間・開いた判断待ち 2 件"
        );
        let blank = section.shown.iter().find(|l| l.track.0 == "blank").unwrap();
        assert_eq!(blank.label, STORED_TRACK_LABEL);
        assert_eq!(blank.line, "この期間に数えた時間はありません");
    }

    #[test]
    fn spans_read_like_the_elapsed_time_elsewhere() {
        assert_eq!(time_span(-5), "0秒");
        assert_eq!(time_span(59), "59秒");
        assert_eq!(time_span(3_120), "52分");
        assert_eq!(time_span(6_000), "1時間40分");
        assert_eq!(time_span(2 * 86_400 + 3 * 3_600 + 59), "2日3時間");
    }

    #[test]
    fn paths_encode_the_project() {
        assert_eq!(api_path(None, 7), "/v2/weekly-review?days=7");
        assert_eq!(
            api_path(Some(&ProjectId("a b".into())), 3),
            "/v2/weekly-review?days=3&project=a%20b"
        );
    }

    #[test]
    fn counts_mark_only_the_worrying_ones_that_are_there() {
        let counts = counts(&review());
        let warned: Vec<&str> = counts.iter().filter(|c| c.warn).map(|c| c.label).collect();
        assert_eq!(warned, ["止まった Track", "失敗"]);
        assert_eq!(counts[3].value, 3);
    }

    #[test]
    fn incidents_are_counted_by_kind() {
        assert_eq!(
            incident_breakdown(&review()).as_deref(),
            Some("CI の失敗 2・レビューの差し戻し 1")
        );
        let mut empty = review();
        empty.incidents.clear();
        assert_eq!(incident_breakdown(&empty), None);
    }

    fn track_row(project: &str, track: &str, cost: i64, turns: u32) -> CostLedgerRow {
        CostLedgerRow {
            kind: CostLedgerRowKind::Track,
            label: format!("Track {track}"),
            project: Some(ProjectId(project.into())),
            track: Some(TrackId(track.into())),
            role: None,
            model: None,
            tally: tally(cost, turns),
        }
    }

    fn tally(cost: i64, turns: u32) -> CostTally {
        CostTally {
            cost_micro_usd: cost,
            turns,
            sessions: turns.min(2),
            ..CostTally::default()
        }
    }

    fn ledger() -> CostLedger {
        let mut by_track: Vec<CostLedgerRow> = (1..=6)
            .map(|n| track_row("a", &format!("a{n}"), i64::from(n) * 1_000_000, 2))
            .collect();
        by_track.push(track_row("b", "b1", 50_000_000, 4));
        by_track.push(track_row("a", "idle", 0, 0));
        CostLedger {
            generated_at: at(7 * 86_400),
            since: at(0),
            until: at(7 * 86_400),
            total: tally(100_000_000, 20),
            by_project: vec![CostLedgerRow {
                kind: CostLedgerRowKind::Project,
                label: "A".into(),
                project: Some(ProjectId("a".into())),
                track: None,
                role: None,
                model: None,
                tally: tally(40_000_000, 12),
            }],
            by_track,
            by_executor: vec![],
        }
    }

    #[test]
    fn the_cost_section_lists_the_costliest_tracks_of_the_scope() {
        let all = weekly_ledger(&ledger(), None);
        assert_eq!(
            all.total.as_deref(),
            Some("$100.00・ターン 20・セッション 2")
        );
        assert_eq!(all.tracks[0].label, "Track b1");
        assert_eq!(all.tracks[0].line, "$50.00・ターン 4（50.0%）");
        assert_eq!(all.tracks.len(), COST_TRACKS_SHOWN);
        assert_eq!(all.more, 2);

        let a = weekly_ledger(&ledger(), Some(&ProjectId("a".into())));
        assert_eq!(a.total.as_deref(), Some("$40.00・ターン 12・セッション 2"));
        assert!(
            a.tracks
                .iter()
                .all(|t| t.project == Some(ProjectId("a".into())))
        );
        assert_eq!(a.tracks[0].line, "$6.00・ターン 2（15.0%）");
        assert_eq!(a.more, 1);

        let none = weekly_ledger(&ledger(), Some(&ProjectId("z".into())));
        assert_eq!(none.total, None);
        assert!(none.tracks.is_empty());
    }

    fn follow_up() -> WeeklyFollowUp {
        let decision = |id: &str, state| FollowUpDecision {
            id: AttentionId(id.into()),
            project: None,
            title: id.into(),
            state,
        };
        let track = |id: &str, state, column| FollowUpTrack {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: id.into(),
            state,
            column,
        };
        WeeklyFollowUp {
            since: at(-7 * 86_400),
            until: at(0),
            decisions: vec![
                decision("答えた", FollowUpDecisionState::Answered),
                decision("開いた", FollowUpDecisionState::Open),
            ],
            tracks: vec![
                track("動いた", FollowUpTrackState::Moved, Some(Column::Preview)),
                track(
                    "止まった",
                    FollowUpTrackState::Stalled,
                    Some(Column::InProgress),
                ),
                track("しまった", FollowUpTrackState::Gone, None),
            ],
            incidents: vec![FollowUpIncident {
                project: ProjectId("p".into()),
                repo: RepoRef {
                    owner: "o".into(),
                    name: "r".into(),
                },
                pr: IssueNumber(7),
                title: "直す".into(),
                state: FollowUpIncidentState::Unknown,
            }],
        }
    }

    #[test]
    fn follow_up_lists_what_is_left_and_folds_what_was_settled() {
        let mut found = review();
        found.follow_up = Some(follow_up());
        let section = follow_up_section(&found).unwrap();
        assert_eq!(
            section.summary,
            "前の週の 6 件のうち、片付いた 3 件・残っている 3 件"
        );
        let left: Vec<(&str, &str)> = section
            .remaining
            .iter()
            .map(|l| (l.label.as_str(), l.state.as_str()))
            .collect();
        assert_eq!(
            left,
            [
                ("開いた", "判断待ち · まだ開いている"),
                ("止まった", "止まった Track · まだ止まっている（WIP）"),
                ("#7 直す", "失敗した PR · 分からない"),
            ]
        );
        assert_eq!(
            section.remaining[2].link,
            FollowUpLink::Pr("https://github.com/o/r/pull/7".into())
        );
        let done: Vec<&str> = section.settled.iter().map(|l| l.state.as_str()).collect();
        assert_eq!(
            done,
            [
                "判断待ち · 答えた",
                "止まった Track · 動いた（Preview）",
                "止まった Track · しまった",
            ]
        );
        assert_eq!(section.settled[2].link, FollowUpLink::Track(None));
        assert_eq!(
            section.remaining[0].link,
            FollowUpLink::Decision(AttentionId("開いた".into()))
        );
    }

    #[test]
    fn follow_up_is_left_out_without_last_week_or_when_nothing_was_left() {
        assert_eq!(follow_up_section(&review()), None);
        let mut empty = review();
        empty.follow_up = Some(WeeklyFollowUp {
            decisions: vec![],
            tracks: vec![],
            incidents: vec![],
            ..follow_up()
        });
        assert_eq!(follow_up_section(&empty), None);
    }

    #[test]
    fn picks_link_to_their_evidence_and_ask_for_the_same_week() {
        let picks = WeeklyPicks {
            at: at(0),
            picks: vec![deck_api::WeeklyPick {
                title: "材料".into(),
                reason: "理由".into(),
                evidence: vec![
                    WeeklyEvidence::Decision {
                        id: AttentionId("a".into()),
                        title: "問い".into(),
                    },
                    WeeklyEvidence::Pr {
                        repo: RepoRef {
                            owner: "o".into(),
                            name: "r".into(),
                        },
                        pr: IssueNumber(4),
                        title: "直す".into(),
                    },
                    WeeklyEvidence::Other,
                ],
            }],
            error: None,
        };
        let lines = pick_lines(&picks);
        assert_eq!(
            lines[0].evidence,
            [
                (
                    "判断：問い".to_string(),
                    FollowUpLink::Decision(AttentionId("a".into()))
                ),
                (
                    "PR #4 直す".to_string(),
                    FollowUpLink::Pr("https://github.com/o/r/pull/4".into())
                ),
            ]
        );
        assert_eq!(picks_button_label(Some(&picks)), "選び直す");
        assert_eq!(picks_button_label(None), "来週の材料を選ぶ");
        let failed = WeeklyPicks {
            error: Some("枠切れ".into()),
            ..picks
        };
        assert_eq!(picks_button_label(Some(&failed)), "来週の材料を選ぶ");
        let request = picks_request(&review(), true);
        assert_eq!(request.days, Some(7));
        assert!(request.redo);
    }

    fn time_report(secs: &[i64], unknown: u32) -> TimeUseReport {
        TimeUseReport {
            since: at(0),
            until: at(7 * 86_400),
            project: None,
            rows: vec![],
            decisions: secs
                .iter()
                .enumerate()
                .map(|(n, secs)| DecisionTime {
                    attention: AttentionId(format!("a{n}")),
                    project: Some(ProjectId("p".into())),
                    track: None,
                    ask: format!("問い {n}"),
                    first_seen_at: at(1_000),
                    answered_at: at(1_000 + secs),
                    human_secs: *secs,
                })
                .collect(),
            decisions_unknown: unknown,
        }
    }

    #[test]
    fn decision_times_without_any_data_say_so() {
        let section = decision_time_section(&time_report(&[], 0));
        assert_eq!(section.summary, "この期間に数えた判断待ちはありません。");
        assert!(section.shown.is_empty() && section.folded.is_empty());
        // 前の版のサービスは decisions も decisions_unknown も送らない
        let old: TimeUseReport = serde_json::from_value(serde_json::json!({
            "since": at(0), "until": at(86_400), "rows": [],
        }))
        .unwrap();
        assert_eq!(decision_time_section(&old), section);
    }

    #[test]
    fn unseen_decisions_are_unknown_and_never_zero() {
        // どれも見た記録がない
        let section = decision_time_section(&time_report(&[], 4));
        assert_eq!(
            section.summary,
            "閉じた判断待ち 4 件は、どれも見た記録がないので、時間は分かりません。"
        );
        assert!(section.shown.is_empty());
        // 一部だけ分かる。少ないので中央値は出さず、長い順に1件ずつ並べる
        let section = decision_time_section(&time_report(&[600, 6_000], 3));
        assert_eq!(
            section.summary,
            "時間の分かる判断待ち 2 件・見た記録がなく、時間の分からない判断待ち 3 件"
        );
        let shown: Vec<(&str, &str)> = section
            .shown
            .iter()
            .map(|l| (l.ask.as_str(), l.span.as_str()))
            .collect();
        assert_eq!(shown, [("問い 1", "1時間40分"), ("問い 0", "10分")]);
    }

    #[test]
    fn many_decision_times_get_a_median_and_fold() {
        let section = decision_time_section(&time_report(&[60, 120, 180, 240, 86_400], 0));
        assert_eq!(section.summary, "時間の分かる判断待ち 5 件（中央値 3分）");
        assert!(section.folded.is_empty());
        // 1件でも少なければ中央値は出さない
        let section = decision_time_section(&time_report(&[60, 120, 180, 240], 0));
        assert_eq!(section.summary, "時間の分かる判断待ち 4 件");
        // 偶数なら真ん中の2つの平均
        let section = decision_time_section(&time_report(&[60, 120, 180, 300, 600, 900], 1));
        assert_eq!(
            section.summary,
            "時間の分かる判断待ち 6 件（中央値 4分）・見た記録がなく、時間の分からない判断待ち 1 件"
        );
        assert_eq!(section.shown.len(), DECISION_TIMES_SHOWN);
        assert_eq!(section.folded.len(), 1);
        assert_eq!(section.folded[0].span, "1分");
    }

    #[test]
    fn decision_times_are_read_for_the_same_week_and_project() {
        assert_eq!(
            decision_times_path(at(0), at(86_400), None),
            format!(
                "/v2/time-use?since={}&until={}",
                percent_encode(&at(0).to_string()),
                percent_encode(&at(86_400).to_string())
            )
        );
        assert!(
            decision_times_path(at(0), at(86_400), Some(&ProjectId("a b".into())))
                .ends_with("&project=a%20b")
        );
    }

    fn asked(hits: u32, misses: u32, unanswered: u32, open: u32) -> CalibrationCounts {
        CalibrationCounts {
            asked: hits + misses + unanswered + open,
            hits,
            misses,
            unanswered,
            open,
        }
    }

    /// 2週分。先の週は聞いたものがなく、あとの週に `tally` を聞いた。
    fn calibration(adopted: CalibrationCounts, declined: CalibrationCounts) -> CalibrationStats {
        let tally = CalibrationTally {
            adopted,
            declined,
            ..CalibrationTally::default()
        }
        .with_percents();
        CalibrationStats {
            weeks: 2,
            since: at(0),
            until: at(14 * 86_400),
            project: None,
            total: tally.clone(),
            by_week: vec![
                deck_api::CalibrationWeek {
                    since: at(0),
                    until: at(7 * 86_400),
                    tally: CalibrationTally::default(),
                },
                deck_api::CalibrationWeek {
                    since: at(7 * 86_400),
                    until: at(14 * 86_400),
                    tally,
                },
            ],
            by_project: vec![],
        }
    }

    fn lines(list: &[CalibrationLine]) -> Vec<(&str, &str)> {
        list.iter()
            .map(|l| (l.label.as_str(), l.line.as_str()))
            .collect()
    }

    #[test]
    fn calibration_without_any_question_has_no_lines() {
        let none = CalibrationCounts::default();
        let section = calibration_section(&calibration(none.clone(), none), 9 * 3_600);
        assert_eq!(section.period, "直近 2 週（1/1〜1/15）");
        assert!(section.total.is_empty() && section.weeks.is_empty());
    }

    #[test]
    fn calibration_shows_counts_with_the_rates_in_total_and_by_week() {
        let section = calibration_section(&calibration(asked(4, 2, 1, 1), asked(1, 1, 0, 0)), 0);
        assert_eq!(
            lines(&section.total),
            [
                (
                    "採用したもの",
                    "答えた 6 件のうち、やってよかった 4 件（的中率 66%）・未回答 1 件・答え待ち 1 件"
                ),
                (
                    "見送ったもの",
                    "答えた 2 件のうち、取りこぼし 1 件（取りこぼし率 50%、件数が少ないので目安）"
                ),
            ]
        );
        // 新しい週が先
        assert_eq!(
            lines(&section.weeks),
            [
                (
                    "1/8〜1/15",
                    "採用：答えた 6 件のうち、やってよかった 4 件（的中率 66%）・未回答 1 件・答え待ち 1 件 ／ 見送り：答えた 2 件のうち、取りこぼし 1 件（取りこぼし率 50%、件数が少ないので目安）"
                ),
                ("1/1〜1/8", "聞いたものはありません"),
            ]
        );
    }

    #[test]
    fn calibration_does_not_turn_missing_answers_into_zero_percent() {
        // 採用だけ聞いて、まだ答えがない
        let section = calibration_section(
            &calibration(asked(0, 0, 2, 1), CalibrationCounts::default()),
            0,
        );
        assert_eq!(
            lines(&section.total),
            [
                (
                    "採用したもの",
                    "的中率はまだ分からない（答えたものがない）・未回答 2 件・答え待ち 1 件"
                ),
                ("見送ったもの", "聞いたものはありません"),
            ]
        );
        assert_eq!(
            section.weeks[0].line,
            "採用：的中率はまだ分からない（答えたものがない）・未回答 2 件・答え待ち 1 件"
        );
        // 4件までは目安と書く
        let section = calibration_section(
            &calibration(asked(3, 1, 0, 0), CalibrationCounts::default()),
            0,
        );
        assert_eq!(
            section.total[0].line,
            "答えた 4 件のうち、やってよかった 3 件（的中率 75%、件数が少ないので目安）"
        );
        // 答えた結果の 0% は、そのまま件数と一緒に出す
        let section = calibration_section(
            &calibration(CalibrationCounts::default(), asked(5, 0, 0, 0)),
            0,
        );
        assert_eq!(
            section.total[1].line,
            "答えた 5 件のうち、取りこぼし 0 件（取りこぼし率 0%）"
        );
    }

    #[test]
    fn calibration_counts_at_least_four_weeks() {
        for (days, weeks) in [(7, 4), (14, 4), (28, 4), (30, 5), (9_999, 104)] {
            assert_eq!(calibration_weeks(at(0), at(days * 86_400)), weeks, "{days}");
        }
        assert_eq!(calibration_path(4, None), "/v2/calibration-stats?weeks=4");
        assert_eq!(
            calibration_path(5, Some(&ProjectId("a b".into()))),
            "/v2/calibration-stats?weeks=5&project=a%20b"
        );
    }
}
