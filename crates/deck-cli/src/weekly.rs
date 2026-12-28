//! 週ごとの振り返り（`weekly`、#230 の続き）。`GET /v2/weekly-review` を、画面と同じ節ごとに
//! ターミナルへ出す。決めた判断・答えていない判断待ち・終わった Track・止まっている Track・失敗・費用・
//! Track ごとの時間の使い方（#254）。

use deck_api::{
    Timestamp, WEEKLY_REVIEW_MAX_DAYS, WEEKLY_REVIEW_STALL_DAYS, WeeklyCost, WeeklyDecision,
    WeeklyIncidentKind, WeeklyReview, WeeklyTimeUse, percent_encode, weekly_review_paths,
};

use crate::board::column_name;
use crate::http::get_json;
use crate::{CliError, Endpoint, args};

pub const WEEKLY_USAGE: &str =
    "deck-cli weekly [--days <日数>] [--project <企画のID>] [--json] [--server <URL>]
    週ごとの振り返りを節ごとに出す（決めた判断・答えていない判断待ち・終わった Track・止まっている Track・
    失敗・費用・Track ごとの時間の使い方）。日数は既定 7、上限 31。時刻はこの機械の時間帯で出す。--json は API の型をそのまま出す。";

/// 1つの節に並べる行の上限。超えた分は数だけ出す（全部は `--json`）。
pub const WEEKLY_SECTION_MAX: usize = 20;

/// `weekly` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeeklyCommand {
    pub server: Endpoint,
    pub project: Option<String>,
    pub days: Option<u32>,
    pub json: bool,
}

pub fn parse_weekly(args: &[String], server: Option<String>) -> Result<WeeklyCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{WEEKLY_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "weekly" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, json) = args::take_flag(rest, "--json");
    let (mut server, mut project, mut days, mut bad) = (server, None, None, None);
    args::split(&rest, false, &usage, |name, value| {
        match name {
            "--project" => project = Some(value),
            "--days" => match value.parse::<u32>() {
                Ok(n) if (1..=WEEKLY_REVIEW_MAX_DAYS).contains(&n) => days = Some(n),
                _ => bad = Some(format!("日数は 1 から {WEEKLY_REVIEW_MAX_DAYS}: {value}")),
            },
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    Ok(WeeklyCommand {
        server: crate::board::endpoint(server),
        project,
        days,
        json,
    })
}

pub fn fetch_weekly(cmd: &WeeklyCommand) -> Result<WeeklyReview, CliError> {
    let mut query = Vec::new();
    if let Some(days) = cmd.days {
        query.push(format!("days={days}"));
    }
    if let Some(project) = &cmd.project {
        query.push(format!("project={}", percent_encode(project)));
    }
    let base = weekly_review_paths::WEEKLY_REVIEW;
    let path = match query.is_empty() {
        true => base.to_string(),
        false => format!("{base}?{}", query.join("&")),
    };
    get_json(&cmd.server, &path)
}

/// 時刻を、時差 `offset_secs` の時間帯の「12/14 09:15」にする。
pub(crate) fn short(at: Timestamp, offset_secs: i32) -> String {
    let local = Timestamp::from_unix_secs(at.unix_secs() + i64::from(offset_secs)).unwrap_or(at);
    let text = local.to_string();
    // 「2026-12-14T09:15:00Z」の月から分まで。
    match text.get(5..16) {
        Some(part) => part.replacen('-', "/", 1).replacen('T', " ", 1),
        None => text,
    }
}

/// 金額（100万分の1ドル）を「$1.23」にする。
pub(crate) fn usd(micro: i64) -> String {
    let micro = micro.max(0);
    if micro == 0 {
        return "$0".into();
    }
    let cents = (micro + 5_000) / 10_000;
    if cents == 0 {
        return "$0.01 未満".into();
    }
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// 費用の1行。数えた範囲が振り返りの期間より短ければ、そのことを書く（画面と同じ文）。
fn cost_line(cost: &WeeklyCost, since: Timestamp, until: Timestamp) -> String {
    let usage = &cost.usage;
    let mut line = format!(
        "金額の目安 {}（応答 {} 回）",
        usd(usage.cost_micro_usd),
        usage.requests
    );
    if cost.counted_since > since {
        let days = (until.unix_secs() - cost.counted_since.unix_secs()).max(0) / 86_400;
        line.push_str(&format!(
            "。数えたのは直近 {} 日分だけで、振り返りの期間より短い",
            days.max(1)
        ));
    }
    if usage.unpriced_requests > 0 {
        line.push_str(&format!(
            "。単価の分からない応答 {} 回は金額に入っていない",
            usage.unpriced_requests
        ));
    }
    line
}

pub(crate) fn project_tag(project: Option<&deck_api::ProjectId>, filtered: bool) -> String {
    match project {
        Some(project) if !filtered => format!("［{}］", project.0),
        _ => String::new(),
    }
}

/// 節の見出しと行。行が上限を超えたら残りの数だけ書く。
pub(crate) fn section(lines: &mut Vec<String>, title: &str, rows: Vec<String>) {
    lines.push(String::new());
    lines.push(format!("■ {title}（{}）", rows.len()));
    if rows.is_empty() {
        lines.push("  なし".into());
        return;
    }
    let total = rows.len();
    lines.extend(
        rows.into_iter()
            .take(WEEKLY_SECTION_MAX)
            .map(|r| format!("  {r}")),
    );
    if total > WEEKLY_SECTION_MAX {
        lines.push(format!(
            "  ほか {} 件（全部は --json）",
            total - WEEKLY_SECTION_MAX
        ));
    }
}

fn decision_row(d: &WeeklyDecision, offset: i32, filtered: bool) -> String {
    let at = short(d.resolved_at.unwrap_or(d.created_at), offset);
    let mut row = format!(
        "{at} {}[{}] {}",
        project_tag(d.project.as_ref(), filtered),
        d.kind_label,
        d.title
    );
    if let Some(answer) = &d.answer {
        row.push_str(&format!(" → {answer}"));
    }
    if d.by_deck {
        row.push_str("（Deck が閉じた）");
    }
    row.push_str(&format!("（{}）", d.id.0));
    row
}

/// 振り返りを、人が読む行にする。時刻は時差 `offset_secs` の時間帯で出す。
pub fn weekly_lines(review: &WeeklyReview, offset_secs: i32) -> Vec<String> {
    let filtered = review.project.is_some();
    let scope = match &review.project {
        Some(project) => format!("企画 {}", project.0),
        None => "すべての企画".to_string(),
    };
    let mut lines = vec![
        format!(
            "週の振り返り：{scope}・{}〜{}",
            short(review.since, offset_secs),
            short(review.until, offset_secs)
        ),
        format!(
            "決めた判断 {}・終わった Track {}・止まった Track {}・失敗 {}・答えていない判断待ち {}",
            review.decisions.len(),
            review.tracks_done.len(),
            review.tracks_stalled.len(),
            review.incidents.len(),
            review.pending.len()
        ),
    ];
    section(
        &mut lines,
        "決めた判断",
        review
            .decisions
            .iter()
            .map(|d| decision_row(d, offset_secs, filtered))
            .collect(),
    );
    section(
        &mut lines,
        "答えていない判断待ち",
        review
            .pending
            .iter()
            .map(|d| decision_row(d, offset_secs, filtered))
            .collect(),
    );
    let track_row = |t: &deck_api::WeeklyTrack, column: bool| {
        let col = if column {
            format!("{} ", column_name(t.column))
        } else {
            String::new()
        };
        format!(
            "{} {col}{}{}（{}）",
            short(t.updated_at, offset_secs),
            project_tag(Some(&t.project), filtered),
            t.title,
            t.id.0
        )
    };
    section(
        &mut lines,
        "終わった Track",
        review
            .tracks_done
            .iter()
            .map(|t| track_row(t, false))
            .collect(),
    );
    section(
        &mut lines,
        &format!("止まっている Track・{WEEKLY_REVIEW_STALL_DAYS} 日より長く動いていない"),
        review
            .tracks_stalled
            .iter()
            .map(|t| track_row(t, true))
            .collect(),
    );
    let incidents: Vec<String> = review
        .incidents
        .iter()
        .map(|i| {
            let mut row = format!(
                "{} {}{} {}/{}#{} {}",
                short(i.at, offset_secs),
                project_tag(Some(&i.project), filtered),
                i.kind.label(),
                i.repo.owner,
                i.repo.name,
                i.pr.0,
                i.title
            );
            if !i.failed_checks.is_empty() {
                row.push_str(&format!("：{}", i.failed_checks.join("、")));
            }
            if let Some(reason) = &i.reason {
                row.push_str(&format!("：{reason}"));
            }
            row
        })
        .collect();
    section(&mut lines, "失敗", incidents);
    if let Some(breakdown) = incident_breakdown(review) {
        lines.push(format!("  内訳：{breakdown}"));
    }
    if let Some(error) = &review.incidents_error {
        lines.push(format!("  失敗の記録を読めなかった：{error}"));
    }
    lines.push(String::new());
    lines.push("■ 費用".into());
    lines.push(match &review.cost {
        Some(cost) => format!("  {}", cost_line(cost, review.since, review.until)),
        None => "  数えられなかった".into(),
    });
    section(
        &mut lines,
        "Track ごとの時間の使い方",
        review
            .time_use
            .iter()
            .map(|row| time_use_row(row, filtered))
            .collect(),
    );
    lines
}

/// 秒を「3日4時間」「2時間5分」「15分」「1分未満」にする（大きい方から2つまで）。
pub(crate) fn span(secs: i64) -> String {
    let secs = secs.max(0);
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
    match (days, hours, minutes) {
        (0, 0, 0) => "1分未満".into(),
        (0, 0, m) => format!("{m}分"),
        (0, h, 0) => format!("{h}時間"),
        (0, h, m) => format!("{h}時間{m}分"),
        (d, 0, _) => format!("{d}日"),
        (d, h, _) => format!("{d}日{h}時間"),
    }
}

/// 時間の使い方の1行。0 の項目は書かない。
pub(crate) fn time_use_row(row: &WeeklyTimeUse, filtered: bool) -> String {
    let parts: Vec<String> = [
        ("着手待ち", row.todo_secs),
        ("作業中", row.in_progress_secs),
        ("Preview", row.preview_secs),
        ("止まり", row.blocked_secs),
        ("ほかの判断待ち", row.waiting_secs),
    ]
    .into_iter()
    .filter(|(_, secs)| *secs > 0)
    .map(|(label, secs)| format!("{label} {}", span(secs)))
    .chain((row.attention_opened > 0).then(|| format!("開いた判断待ち {}", row.attention_opened)))
    .collect();
    format!(
        "{}{}：{}（{}）",
        project_tag(Some(&row.project), filtered),
        row.title.as_deref().unwrap_or("しまった Track"),
        parts.join("・"),
        row.track.0
    )
}

/// 失敗を種類ごとに数えた文（「CI の失敗 3・レビューの差し戻し 1」）。
fn incident_breakdown(review: &WeeklyReview) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{
        AttentionId, Column, IssueNumber, ProjectId, RepoRef, TrackId, WeeklyIncident, WeeklyTrack,
    };

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    #[test]
    fn options_are_read() {
        let cmd = parse_weekly(
            &strings(&["weekly", "--days", "14", "--project", "deck", "--json"]),
            None,
        )
        .unwrap();
        assert_eq!(cmd.days, Some(14));
        assert_eq!(cmd.project.as_deref(), Some("deck"));
        assert!(cmd.json);
        assert!(parse_weekly(&strings(&["weekly", "--days", "0"]), None).is_err());
        assert!(parse_weekly(&strings(&["weekly", "--days", "32"]), None).is_err());
        assert!(parse_weekly(&strings(&["weekly", "--out", "a"]), None).is_err());
    }

    #[test]
    fn times_are_shown_in_the_local_zone() {
        // 2026-12-14T00:15:00Z は日本時間の 09:15。
        let t = Timestamp::parse_rfc3339("2026-12-14T00:15:00Z").unwrap();
        assert_eq!(short(t, 9 * 3600), "12/14 09:15");
        assert_eq!(short(t, 0), "12/14 00:15");
    }

    fn decision(id: &str, answer: Option<&str>) -> WeeklyDecision {
        WeeklyDecision {
            id: AttentionId(id.into()),
            project: Some(ProjectId("deck".into())),
            kind_label: "判断".into(),
            title: "どちらにする".into(),
            answer: answer.map(Into::into),
            by_deck: false,
            created_at: at(0),
            resolved_at: answer.map(|_| at(60)),
            session: None,
        }
    }

    #[test]
    fn every_section_is_shown_even_when_empty() {
        let review = WeeklyReview {
            since: at(0),
            until: at(7 * 86_400),
            project: None,
            decisions: vec![decision("a1", Some("1 番"))],
            pending: vec![],
            tracks_done: vec![],
            tracks_stalled: vec![WeeklyTrack {
                id: TrackId("t1".into()),
                project: ProjectId("deck".into()),
                title: "止まった".into(),
                column: Column::InProgress,
                updated_at: at(0),
            }],
            incidents: vec![WeeklyIncident {
                at: at(0),
                kind: WeeklyIncidentKind::CiFailed,
                project: ProjectId("deck".into()),
                repo: RepoRef {
                    owner: "o".into(),
                    name: "r".into(),
                },
                pr: IssueNumber(12),
                title: "題".into(),
                reason: None,
                failed_checks: vec!["test".into()],
                issues: vec![],
            }],
            incidents_error: None,
            cost: None,
            time_use: vec![WeeklyTimeUse {
                track: TrackId("t1".into()),
                project: ProjectId("deck".into()),
                title: Some("止まった".into()),
                todo_secs: 0,
                in_progress_secs: 2 * 86_400 + 3 * 3_600 + 59,
                preview_secs: 3_600 + 5 * 60,
                blocked_secs: 30,
                waiting_secs: 0,
                attention_opened: 2,
            }],
            follow_up: None,
            picks: None,
        };
        let lines = weekly_lines(&review, 0);
        let text = lines.join("\n");
        assert!(text.contains(
            "決めた判断 1・終わった Track 0・止まった Track 1・失敗 1・答えていない判断待ち 0"
        ));
        assert!(
            text.contains(
                "■ 決めた判断（1）\n  01/01 00:01 ［deck］[判断] どちらにする → 1 番（a1）"
            )
        );
        assert!(text.contains("■ 答えていない判断待ち（0）\n  なし"));
        assert!(text.contains("■ 終わった Track（0）\n  なし"));
        assert!(text.contains("in_progress ［deck］止まった（t1）"));
        assert!(text.contains("CI の失敗 o/r#12 題：test"));
        assert!(text.contains("  内訳：CI の失敗 1"));
        assert!(text.contains("■ 費用\n  数えられなかった"));
        assert!(text.ends_with(
            "■ Track ごとの時間の使い方（1）\n  ［deck］止まった：作業中 2日3時間・Preview 1時間5分・止まり 1分未満・開いた判断待ち 2（t1）"
        ));
    }

    #[test]
    fn spans_keep_the_two_largest_units() {
        assert_eq!(span(0), "1分未満");
        assert_eq!(span(59), "1分未満");
        assert_eq!(span(15 * 60), "15分");
        assert_eq!(span(2 * 3_600), "2時間");
        assert_eq!(span(2 * 3_600 + 5 * 60), "2時間5分");
        assert_eq!(span(3 * 86_400 + 59 * 60), "3日");
        assert_eq!(span(3 * 86_400 + 4 * 3_600), "3日4時間");
        assert_eq!(span(-5), "1分未満");
    }

    #[test]
    fn a_long_section_is_cut_with_its_count() {
        let mut lines = Vec::new();
        section(
            &mut lines,
            "決めた判断",
            (0..WEEKLY_SECTION_MAX + 3).map(|n| n.to_string()).collect(),
        );
        assert_eq!(lines.last().unwrap(), "  ほか 3 件（全部は --json）");
    }

    #[test]
    fn money_is_rounded_to_cents() {
        assert_eq!(usd(0), "$0");
        assert_eq!(usd(4_000), "$0.01 未満");
        assert_eq!(usd(1_234_567), "$1.23");
    }
}
